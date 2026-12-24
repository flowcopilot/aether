//! The connected-agent adapter: an agent that runs on its own answers the
//! tasks that the node sends to its agent socket.
//!
//! The Hermes and `OpenClaw` plugins are such agents. The rules, the constants
//! and the transcript that the tests replay are in `protocol/agent-socket/`.

use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use serde::{
    Deserialize, Deserializer as _, Serialize,
    de::{IgnoredAny, MapAccess, Visitor},
};

use super::{EarlyCancels, json_line, write_json_line, write_json_line_to};
use crate::execution::{
    Agent, ExecutionError, ExecutionEvent, TurnContext, agent_instructions,
};

const PROTOCOL: u64 = 1;

const MAX_LINE: u64 = 4 * 1024 * 1024;

/// The node reads and drops a line over `MAX_LINE` up to this size, so that
/// it can fail one task and keep the connection. A longer line closes it.
const MAX_DISCARDED_LINE: u64 = 16 * 1024 * 1024;

/// How much of a line over `MAX_LINE` is kept to find its task. It is also
/// the smallest line limit that an agent can declare.
const LINE_HEAD: usize = 1024;

const PAYLOAD_TOO_LARGE: &str = "payload_too_large";

const ACCEPT_BACKOFF: Duration = Duration::from_millis(25);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 8;

#[derive(Clone)]
pub struct ConnectedAgent {
    shared: Arc<Shared>,
    _listener: Arc<ListenerLease>,
}

struct ListenerLease {
    shared: Arc<Shared>,
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Drop for ListenerLease {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        if let Ok(connection) = self.shared.connection.lock()
            && let Some(connection) = connection.as_ref()
        {
            let _ = connection.stream.shutdown(Shutdown::Both);
        }
        if std::fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.dev() == self.device && metadata.ino() == self.inode
        }) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct Shared {
    stopped: AtomicBool,
    connection: Mutex<Option<Connection>>,
    generation: AtomicU64,
    cancels: Mutex<EarlyCancels>,
}

type Writer = Arc<Mutex<UnixStream>>;

type Pending = Arc<Mutex<Turns>>;

/// The turns that are open on one connection.
///
/// The writer serializes task and cancel messages. The reader can reach
/// this map even while the writer is waiting on the socket.
#[derive(Default)]
struct Turns {
    open: BTreeMap<String, mpsc::Sender<Reply>>,
    /// The connection was replaced or ended. No turn starts on it.
    closed: bool,
}

impl Turns {
    /// Closes the connection for turns and returns the open ones.
    fn close(&mut self) -> BTreeMap<String, mpsc::Sender<Reply>> {
        self.closed = true;
        std::mem::take(&mut self.open)
    }
}

/// How many tasks an agent takes at once when its `ready` does not say: one,
/// as every agent did before the node ran tasks side by side.
const DEFAULT_MAX_TASKS: usize = 1;

struct Connection {
    generation: u64,
    /// The most open tasks that the agent said it takes at once.
    max_tasks: usize,
    /// The longest line that the node sends to the agent.
    max_line: u64,
    stream: UnixStream,
    writer: Writer,
    pending: Pending,
}

#[derive(Debug)]
enum Reply {
    Progress,
    Result(String),
    Failed,
    TooLarge,
    Cancelled,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum NodeMessage<'a> {
    Task { id: &'a str, instructions: String, text: &'a str },
    Cancel { id: &'a str },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AgentMessage {
    Ready {
        protocol: u64,
        /// Any JSON value, so that a `ready` with a `max_tasks` that is not
        /// a whole number still attaches the agent, which then takes one
        /// task at a time. As a `u64` such a line would not parse, and the
        /// node would skip it and wait for a `ready` that never comes.
        #[serde(default)]
        max_tasks: Option<serde_json::Value>,
        /// The longest line that the agent reads. Any JSON value, as for
        /// `max_tasks`.
        #[serde(default)]
        max_line_bytes: Option<serde_json::Value>,
    },
    Progress {
        id: String,
    },
    Result {
        id: String,
        text: String,
    },
    Failed {
        id: String,
        /// Any JSON value: an unknown reason is a failure without one.
        #[serde(default)]
        reason: Option<serde_json::Value>,
    },
    Cancelled {
        id: String,
    },
}

impl ConnectedAgent {
    pub fn listen(path: &Path) -> io::Result<Self> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                match UnixStream::connect(path) {
                    Ok(_) => return Err(io::Error::from(io::ErrorKind::AddrInUse)),
                    Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                    Err(error) => return Err(error),
                }
                std::fs::remove_file(path)?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the agent socket path is not a socket",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing socket directory"))?;
        let stage =
            tempfile::Builder::new().prefix(".a").rand_bytes(4).tempdir_in(parent)?;
        let staged = stage.path().join("s");
        let listener = UnixListener::bind(&staged)?;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let socket = std::fs::symlink_metadata(&staged)?;
        std::fs::hard_link(&staged, path)?;
        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            connection: Mutex::new(None),
            generation: AtomicU64::new(0),
            cancels: Mutex::new(EarlyCancels::default()),
        });
        let agent = Self {
            shared: Arc::clone(&shared),
            _listener: Arc::new(ListenerLease {
                shared: Arc::clone(&shared),
                path: path.to_path_buf(),
                device: socket.dev(),
                inode: socket.ino(),
            }),
        };
        thread::spawn(move || {
            let connections = Arc::new(AtomicUsize::new(0));
            while !shared.stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if connections.load(Ordering::Acquire) >= MAX_CONNECTIONS
                            || stream.set_nonblocking(false).is_err()
                            || !same_user(&stream)
                        {
                            continue;
                        }
                        connections.fetch_add(1, Ordering::AcqRel);
                        let shared = Arc::clone(&shared);
                        let active = Arc::clone(&connections);
                        if thread::Builder::new()
                            .spawn(move || {
                                shared.serve(stream);
                                active.fetch_sub(1, Ordering::AcqRel);
                            })
                            .is_err()
                        {
                            connections.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    Err(error) => {
                        if error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        if error.kind() == io::ErrorKind::WouldBlock {
                            thread::sleep(ACCEPT_BACKOFF);
                            continue;
                        }
                        eprintln!("aether: agent socket accept failed: {error}");
                        break;
                    }
                }
            }
        });
        Ok(agent)
    }

    fn connection(&self) -> Result<(Writer, Pending, u64), ExecutionError> {
        self.shared
            .connection
            .lock()
            .map_err(|_| ExecutionError::Unavailable)?
            .as_ref()
            .map(|connection| {
                (
                    Arc::clone(&connection.writer),
                    Arc::clone(&connection.pending),
                    connection.max_line,
                )
            })
            .ok_or(ExecutionError::Unavailable)
    }

    #[cfg(test)]
    fn generation(&self) -> Option<u64> {
        self.shared
            .connection
            .lock()
            .ok()?
            .as_ref()
            .map(|connection| connection.generation)
    }
}

#[cfg(target_os = "linux")]
fn same_user(stream: &UnixStream) -> bool {
    use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
    getsockopt(stream, PeerCredentials)
        .is_ok_and(|credentials| credentials.uid() == nix::unistd::geteuid().as_raw())
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn same_user(stream: &UnixStream) -> bool {
    nix::unistd::getpeereid(stream).is_ok_and(|(uid, _)| uid == nix::unistd::geteuid())
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
const fn same_user(_stream: &UnixStream) -> bool {
    // The owner-only socket mode still applies.
    true
}

impl Shared {
    fn serve(&self, stream: UnixStream) {
        let (Ok(writer), Ok(control)) = (stream.try_clone(), stream.try_clone()) else {
            return;
        };
        if stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).is_err()
            || writer.set_write_timeout(Some(WRITE_TIMEOUT)).is_err()
        {
            return;
        }
        let mut reader = BufReader::new(stream);
        let Some(AgentMessage::Ready { protocol: PROTOCOL, max_tasks, max_line_bytes }) =
            read_ready(&mut reader)
        else {
            return;
        };
        let max_tasks = max_tasks
            .as_ref()
            .and_then(serde_json::Value::as_u64)
            .and_then(|tasks| usize::try_from(tasks).ok())
            .map_or(DEFAULT_MAX_TASKS, |tasks| tasks.max(1));
        let max_line = declared_line_limit(max_line_bytes.as_ref());
        if reader.get_ref().set_read_timeout(None).is_err() {
            return;
        }
        let generation =
            self.generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let pending = Arc::new(Mutex::new(Turns::default()));
        let Ok(mut connection) = self.connection.lock() else { return };
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        // The replaced connection is closed for turns before the new one
        // takes its place. A turn that took it writes no task to it after
        // this, and no answer of its agent is read into a turn.
        let cancelled = connection
            .as_ref()
            .and_then(|replaced| {
                replaced.pending.lock().ok().map(|mut turns| turns.close())
            })
            .unwrap_or_default();
        let replaced = connection.replace(Connection {
            generation,
            max_tasks,
            max_line,
            stream: control,
            writer: Arc::new(Mutex::new(writer)),
            pending: Arc::clone(&pending),
        });
        drop(connection);
        if let Some(replaced) = replaced {
            // The old agent may not read. Send courtesy cancels without
            // delaying the new agent and close even if a write cannot proceed.
            let mut writer = replaced
                .writer
                .try_lock()
                .ok()
                .filter(|writer| writer.set_nonblocking(true).is_ok());
            for (task_id, sender) in cancelled {
                if let Some(stream) = writer.as_mut()
                    && write_json_line_to(
                        &mut **stream,
                        &NodeMessage::Cancel { id: &task_id },
                    )
                    .is_err()
                {
                    writer = None;
                }
                let _ = sender.send(Reply::Cancelled);
            }
            drop(writer);
            let _ = replaced.stream.shutdown(Shutdown::Both);
        }
        while let Some(incoming) = read_message(&mut reader) {
            let (id, reply) = match incoming {
                Incoming::TooLarge { id } => (id, Reply::TooLarge),
                Incoming::Message(message) => match message {
                    AgentMessage::Ready { .. } => continue,
                    AgentMessage::Progress { id } => (id, Reply::Progress),
                    AgentMessage::Result { id, text } => (id, Reply::Result(text)),
                    AgentMessage::Failed { id, reason: Some(reason) }
                        if reason == PAYLOAD_TOO_LARGE =>
                    {
                        (id, Reply::TooLarge)
                    }
                    AgentMessage::Failed { id, .. } => (id, Reply::Failed),
                    AgentMessage::Cancelled { id } => (id, Reply::Cancelled),
                },
            };
            if let Ok(turns) = pending.lock()
                && let Some(sender) = turns.open.get(&id)
            {
                let _ = sender.send(reply);
            }
        }
        // Under the `connection` mutex, as in the replace path: a turn
        // that took this connection but is not open yet does not start.
        // Each sender is dropped, so a turn that waits fails.
        let connection = self.connection.lock();
        if let Ok(mut turns) = pending.lock() {
            drop(turns.close());
        }
        if let Ok(mut connection) = connection
            && connection
                .as_ref()
                .is_some_and(|current| current.generation == generation)
        {
            *connection = None;
        }
    }
}

/// The longest line that the node sends to an agent whose `ready` declares
/// `declared`. A value that is not a whole number declares nothing.
fn declared_line_limit(declared: Option<&serde_json::Value>) -> u64 {
    declared.and_then(serde_json::Value::as_u64).map_or(MAX_LINE, |bytes| {
        bytes.clamp(u64::try_from(LINE_HEAD).unwrap_or(MAX_LINE), MAX_LINE)
    })
}

fn write_task_line(
    stream: &mut UnixStream,
    message: &NodeMessage<'_>,
    max_line: u64,
) -> Result<(), ExecutionError> {
    let line = json_line(message)?;
    if !u64::try_from(line.len()).is_ok_and(|len| len <= max_line) {
        return Err(ExecutionError::PayloadTooLarge);
    }
    let started = Instant::now();
    let mut remaining = line.as_slice();
    while !remaining.is_empty() {
        let timeout = WRITE_TIMEOUT
            .checked_sub(started.elapsed())
            .filter(|timeout| !timeout.is_zero())
            .ok_or(ExecutionError::Timeout)?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|_| ExecutionError::Unavailable)?;
        match stream.write(remaining) {
            Ok(0) => return Err(ExecutionError::Unavailable),
            Ok(count) => {
                remaining = remaining.get(count..).ok_or(ExecutionError::Protocol)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(ExecutionError::Timeout);
            }
            Err(_) => return Err(ExecutionError::Unavailable),
        }
    }
    stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .map_err(|_| ExecutionError::Unavailable)
}

/// What one line of the agent says after `ready`.
enum Incoming {
    Message(AgentMessage),
    /// The line of this task's answer was over `MAX_LINE` and is dropped.
    TooLarge {
        id: String,
    },
}

/// The first fields of an object, as far as its text goes.
#[derive(Default)]
struct LineHead {
    kind: Option<String>,
    id: Option<String>,
}

impl<'de> Visitor<'de> for &mut LineHead {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a message")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "type" => self.kind = Some(map.next_value()?),
                "id" => self.id = Some(map.next_value()?),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// The task of a `result` line, from the start of the line. An agent that
/// sorts its keys writes `type` after the text, so a missing type passes:
/// only a `result` has a text.
fn result_id(line: &[u8]) -> Option<String> {
    let mut head = LineHead::default();
    // The text is cut, so this ends in an error after the fields it read.
    let _ = serde_json::Deserializer::from_slice(line.get(..LINE_HEAD).unwrap_or(line))
        .deserialize_map(&mut head);
    head.id.filter(|_| head.kind.as_deref().is_none_or(|kind| kind == "result"))
}

/// Reads up to the end of a line of which `read` bytes are read, and keeps
/// nothing. `None`: the connection ended or the line is too long to drop.
fn discard_line(reader: &mut impl BufRead, mut read: u64) -> Option<()> {
    loop {
        let buffer = match reader.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if buffer.is_empty() {
            return None;
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let length = newline.map_or(buffer.len(), |index| index.saturating_add(1));
        reader.consume(length);
        read = read.saturating_add(u64::try_from(length).ok()?);
        if read > MAX_DISCARDED_LINE {
            return None;
        }
        if newline.is_some() {
            return Some(());
        }
    }
}

fn read_ready(reader: &mut BufReader<UnixStream>) -> Option<AgentMessage> {
    let started = Instant::now();
    for _ in 0..16 {
        let mut line = Vec::new();
        loop {
            let remaining = HANDSHAKE_TIMEOUT.checked_sub(started.elapsed())?;
            reader.get_ref().set_read_timeout(Some(remaining)).ok()?;
            let buffer = reader.fill_buf().ok()?;
            if buffer.is_empty() {
                return None;
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let length = newline.map_or(buffer.len(), |index| index.saturating_add(1));
            if u64::try_from(line.len().saturating_add(length)).ok()? > MAX_LINE {
                return None;
            }
            line.extend_from_slice(buffer.get(..length)?);
            reader.consume(length);
            if newline.is_some() {
                break;
            }
        }
        if let Ok(message) = serde_json::from_slice(&line) {
            return Some(message);
        }
    }
    None
}

fn read_message(reader: &mut impl BufRead) -> Option<Incoming> {
    loop {
        let mut line = Vec::new();
        let read = reader.by_ref().take(MAX_LINE).read_until(b'\n', &mut line).ok()?;
        if line.last() == Some(&b'\n') {
            if let Ok(message) = serde_json::from_slice(&line) {
                return Some(Incoming::Message(message));
            }
            continue;
        }
        let read = u64::try_from(read).ok()?;
        if read < MAX_LINE {
            return None;
        }
        let id = result_id(&line)?;
        drop(line);
        discard_line(reader, read)?;
        return Some(Incoming::TooLarge { id });
    }
}

impl ConnectedAgent {
    fn run_turn(
        &self,
        ctx: &TurnContext,
        events: &mut dyn FnMut(ExecutionEvent),
    ) -> Result<String, ExecutionError> {
        let (writer, pending, receiver, sent) = {
            // Held until the turn is open, so that a cancel either finds
            // it open or is kept for this check.
            let mut cancels =
                self.shared.cancels.lock().map_err(|_| ExecutionError::Unavailable)?;
            if cancels.take(&ctx.task_id) {
                return Err(ExecutionError::Cancelled);
            }
            let (writer, pending, max_line) = self.connection()?;
            let (sender, receiver) = mpsc::channel();
            let sent = {
                // Reserve the writer before exposing the turn, so a cancel
                // cannot overtake the task. The read path needs neither lock.
                let mut stream =
                    writer.lock().map_err(|_| ExecutionError::Unavailable)?;
                let mut turns =
                    pending.lock().map_err(|_| ExecutionError::Unavailable)?;
                if turns.closed {
                    return Err(ExecutionError::Unavailable);
                }
                if turns.open.contains_key(&ctx.task_id) {
                    return Err(ExecutionError::Protocol);
                }
                turns.open.insert(ctx.task_id.clone(), sender);
                drop(turns);
                drop(cancels);
                let sent = write_task_line(
                    &mut stream,
                    &NodeMessage::Task {
                        id: &ctx.task_id,
                        instructions: agent_instructions(&ctx.skill),
                        text: &ctx.text,
                    },
                    max_line,
                );
                if sent.is_err() && sent != Err(ExecutionError::PayloadTooLarge) {
                    let _ = stream.shutdown(Shutdown::Both);
                }
                sent
            };
            (writer, pending, receiver, sent)
        };
        let result = (|| {
            sent?;
            loop {
                let remaining = ctx
                    .deadline
                    .checked_duration_since(Instant::now())
                    .ok_or(ExecutionError::Timeout)?;
                match receiver.recv_timeout(remaining) {
                    Ok(Reply::Progress) => events(ExecutionEvent::Progress),
                    Ok(Reply::Result(text)) => {
                        events(ExecutionEvent::Completed);
                        return Ok(text);
                    }
                    Ok(Reply::Failed) => return Err(ExecutionError::Unavailable),
                    Ok(Reply::TooLarge) => return Err(ExecutionError::PayloadTooLarge),
                    Ok(Reply::Cancelled) => return Err(ExecutionError::Cancelled),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        return Err(ExecutionError::Timeout);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(ExecutionError::Unavailable);
                    }
                }
            }
        })();
        if let Ok(mut turns) = pending.lock() {
            turns.open.remove(&ctx.task_id);
        }
        if result == Err(ExecutionError::PayloadTooLarge) {
            eprintln!(
                "aether: task {} failed: {PAYLOAD_TOO_LARGE} on the agent socket",
                ctx.task_id
            );
        }
        if result == Err(ExecutionError::Timeout) {
            write_json_line(&writer, &NodeMessage::Cancel { id: &ctx.task_id })?;
        }
        result
    }
}

impl Agent for ConnectedAgent {
    fn start_turn_with_events(
        &mut self,
        ctx: &TurnContext,
        events: &mut dyn FnMut(ExecutionEvent),
    ) -> Result<String, ExecutionError> {
        let result = self.run_turn(ctx, events);
        if let Ok(mut cancels) = self.shared.cancels.lock() {
            cancels.end(&ctx.task_id);
        }
        result
    }

    fn cancel(&self, task_id: &str) {
        let Ok(mut cancels) = self.shared.cancels.lock() else { return };
        if let Ok((writer, pending, _)) = self.connection()
            && pending.lock().is_ok_and(|turns| turns.open.contains_key(task_id))
        {
            drop(cancels);
            let _ = write_json_line(&writer, &NodeMessage::Cancel { id: task_id });
            return;
        }
        cancels.cancel(task_id);
    }

    fn forget(&self, task_id: &str) {
        if let Ok(mut cancels) = self.shared.cancels.lock() {
            cancels.forget(task_id);
        }
    }

    /// What the attached agent said in its `ready`; one when it said
    /// nothing, or when no agent is attached.
    fn capacity(&self) -> usize {
        self.shared
            .connection
            .lock()
            .ok()
            .and_then(|connection| connection.as_ref().map(|current| current.max_tasks))
            .unwrap_or(DEFAULT_MAX_TASKS)
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentMessage, ConnectedAgent, MAX_LINE, NodeMessage, PROTOCOL};
    use crate::execution::{
        Agent, ExecutionError, GENERAL_SKILL, TurnContext, agent_instructions,
    };
    use serde_json::{Value, json};
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixStream,
        path::Path,
        thread::JoinHandle,
        time::{Duration, Instant},
    };

    const CONTRACT: &str =
        include_str!("../../../../protocol/agent-socket/contract.json");
    const TRANSCRIPT: &str =
        include_str!("../../../../protocol/agent-socket/transcript.json");

    fn json_file(text: &str) -> Value {
        serde_json::from_str(text).expect("the protocol file is JSON")
    }

    struct Peer {
        stream: UnixStream,
        lines: BufReader<UnixStream>,
    }

    impl Peer {
        fn attach(agent: &ConnectedAgent, path: &Path, ready: &Value) -> Self {
            let before = agent.generation();
            let mut peer = Self::connect(path);
            peer.write(ready);
            let deadline = Instant::now()
                .checked_add(Duration::from_secs(5))
                .expect("deadline must fit");
            while agent.generation().is_none() || agent.generation() == before {
                assert!(Instant::now() < deadline, "the agent must attach");
                std::thread::sleep(Duration::from_millis(1));
            }
            peer
        }

        fn connect(path: &Path) -> Self {
            let stream = UnixStream::connect(path).expect("the agent must connect");
            let lines = BufReader::new(stream.try_clone().expect("stream must clone"));
            Self { stream, lines }
        }

        fn write(&mut self, message: &Value) {
            self.write_json_line(
                &serde_json::to_string(message).expect("message encodes"),
            );
        }

        fn write_json_line(&mut self, line: &str) {
            self.stream
                .write_all(format!("{line}\n").as_bytes())
                .expect("the line must send");
        }

        fn read(&mut self) -> Value {
            let mut line = String::new();
            self.lines.read_line(&mut line).expect("the node must send a line");
            serde_json::from_str(&line).expect("the node sends JSON")
        }

        fn closed(&mut self) -> bool {
            let mut rest = Vec::new();
            match self.lines.read_to_end(&mut rest) {
                Ok(_) => rest.is_empty(),
                Err(_) => true,
            }
        }
    }

    fn turn_ctx(id: &str, text: &str, deadline: Instant) -> TurnContext {
        TurnContext {
            task_id: id.to_owned(),
            skill: GENERAL_SKILL.to_owned(),
            text: text.to_owned(),
            workspace: std::env::temp_dir(),
            deadline,
        }
    }

    fn noise(bytes: u64) -> Vec<u8> {
        let mut line = br#"{"type":"noise","pad":""#.to_vec();
        let filler = usize::try_from(bytes)
            .expect("size fits")
            .saturating_sub(line.len())
            .saturating_sub(3);
        line.resize(line.len().saturating_add(filler), b'x');
        line.extend_from_slice(b"\"}\n");
        line
    }

    /// `message` with its `text` padded to a line of `bytes` bytes.
    fn padded(message: &Value, bytes: u64) -> Vec<u8> {
        let mut message = message.clone();
        message["text"] = json!("");
        let empty = message.to_string().len().saturating_add(1);
        let filler = usize::try_from(bytes)
            .expect("size fits")
            .checked_sub(empty)
            .expect("fits");
        message["text"] = json!("x".repeat(filler));
        format!("{message}\n").into_bytes()
    }

    fn text_of<'a>(message: &'a Value, field: &str) -> &'a str {
        message[field].as_str().expect("the field is a string")
    }

    fn replay(case: &Value) {
        let name = case["name"].as_str().unwrap_or_default();
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer: Option<Peer> = None;
        let mut turns = BTreeMap::<String, JoinHandle<_>>::new();
        let mut answers = BTreeMap::<String, String>::new();
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        for step in case["steps"].as_array().expect("steps") {
            let ignored = step["ignored"] == true;
            if let Some(message) = step.get("agent") {
                if message["type"] == "ready" {
                    peer = Some(Peer::attach(&agent, &path, message));
                    continue;
                }
                if message["type"] == "result" && !ignored {
                    answers.insert(
                        text_of(message, "id").to_owned(),
                        text_of(message, "text").to_owned(),
                    );
                }
                peer.as_mut().expect("a connection").write(message);
            } else if let Some(message) = step.get("node") {
                let id = text_of(message, "id").to_owned();
                let mut expected = message.clone();
                if message["type"] == "task" {
                    let text = text_of(message, "text").to_owned();
                    if ignored {
                        assert_eq!(
                            agent.clone().start_turn(&turn_ctx(&id, &text, deadline)),
                            Err(ExecutionError::Protocol),
                            "{name}"
                        );
                        continue;
                    }
                    expected["instructions"] = json!(agent_instructions(GENERAL_SKILL));
                    let mut runner = agent.clone();
                    let ctx = turn_ctx(&id, &text, deadline);
                    turns.insert(
                        id.clone(),
                        std::thread::spawn(move || runner.start_turn(&ctx)),
                    );
                } else {
                    agent.cancel(&id);
                }
                assert_eq!(
                    peer.as_mut().expect("a connection").read(),
                    expected,
                    "{name}"
                );
            } else if let Some(line) = step.get("agent_line") {
                peer.as_mut()
                    .expect("a connection")
                    .write_json_line(line.as_str().expect("a line"));
            } else if let Some(bytes) = step.get("agent_line_bytes") {
                let bytes = bytes.as_u64().expect("a size");
                let line = step
                    .get("message")
                    .map_or_else(|| noise(bytes), |message| padded(message, bytes));
                let _ = peer.as_mut().expect("a connection").stream.write_all(&line);
            } else if step["closes"] == "node" {
                assert!(peer.take().expect("a connection").closed(), "{name}");
            } else if step["closes"] == "agent" {
                peer = None;
                // The node sees the close before the next step: an agent
                // that attached earlier would replace the connection and
                // cancel its turns.
                while agent.generation().is_some() {
                    assert!(Instant::now() < deadline, "{name}: the node must detach");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        for (id, outcome) in case["outcomes"].as_object().expect("outcomes") {
            let expected = match outcome.as_str() {
                Some("answered") => Ok(answers.get(id).cloned().expect("an answer")),
                Some("cancelled") => Err(ExecutionError::Cancelled),
                Some("failed" | "lost") => Err(ExecutionError::Unavailable),
                Some("too_large") => Err(ExecutionError::PayloadTooLarge),
                other => panic!("unknown outcome {other:?}"),
            };
            let turn = turns.remove(id).expect("a turn");
            assert_eq!(turn.join().expect("turn joins"), expected, "{name}: {id}");
        }
    }

    #[test]
    fn the_node_replays_the_protocol_transcript() {
        for case in json_file(TRANSCRIPT)["cases"].as_array().expect("cases") {
            if case["side"] != "agent" {
                replay(case);
            }
        }
    }

    #[test]
    fn the_constants_and_messages_match_the_contract() {
        let contract = json_file(CONTRACT);
        assert_eq!(contract["protocol"], PROTOCOL);
        assert_eq!(contract["socket_file"], crate::data_dir::AGENT_SOCKET);
        assert_eq!(contract["max_line_bytes"], MAX_LINE);
        assert_eq!(contract["max_discarded_line_bytes"], super::MAX_DISCARDED_LINE);
        assert_eq!(contract["line_head_bytes"], super::LINE_HEAD);
        assert_eq!(contract["failed_reasons"], json!([super::PAYLOAD_TOO_LARGE]));

        let fields = |message: Value| -> Vec<String> {
            let mut keys: Vec<String> = message
                .as_object()
                .expect("an object")
                .keys()
                .filter(|key| *key != "type")
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        let sorted = |names: &Value| -> Vec<String> {
            let mut names: Vec<String> = names
                .as_array()
                .expect("field names")
                .iter()
                .map(|name| name.as_str().expect("a name").to_owned())
                .collect();
            names.sort();
            names
        };
        let task = NodeMessage::Task { id: "t", instructions: String::new(), text: "" };
        let cancel = NodeMessage::Cancel { id: "t" };
        let node = &contract["messages"]["node_to_agent"];
        assert_eq!(fields(json!(task)), sorted(&node["task"]));
        assert_eq!(fields(json!(cancel)), sorted(&node["cancel"]));

        for (kind, names) in
            contract["messages"]["agent_to_node"].as_object().expect("messages")
        {
            let mut message = json!({ "type": kind });
            for name in names.as_array().expect("field names") {
                let name = name.as_str().expect("a name");
                message[name] =
                    if name == "protocol" { json!(PROTOCOL) } else { json!("x") };
            }
            assert!(
                serde_json::from_value::<AgentMessage>(message).is_ok(),
                "the node reads {kind}"
            );
        }
    }

    #[test]
    fn the_optional_fields_and_the_default_match_the_contract() {
        let contract = json_file(CONTRACT);
        assert_eq!(contract["default_max_tasks"], super::DEFAULT_MAX_TASKS);
        assert_eq!(
            contract["messages"]["optional_fields"]["ready"],
            json!(["max_tasks", "max_line_bytes"])
        );
        assert_eq!(
            contract["messages"]["optional_fields"]["failed"],
            json!(["reason"])
        );
        let ready = json!({"type": "ready", "protocol": PROTOCOL, "max_tasks": 3});
        assert!(matches!(
            serde_json::from_value::<AgentMessage>(ready),
            Ok(AgentMessage::Ready { protocol: PROTOCOL, max_tasks: Some(tasks), .. })
                if tasks == json!(3)
        ));
    }

    #[test]
    fn the_agent_says_how_many_tasks_it_takes_at_once() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        // No agent: the capacity is the default.
        assert_eq!(agent.capacity(), 1);
        for (ready, capacity) in [
            (json!({"type": "ready", "protocol": 1}), 1),
            (json!({"type": "ready", "protocol": 1, "max_tasks": 3}), 3),
            (json!({"type": "ready", "protocol": 1, "max_tasks": 0}), 1),
            // Not a whole number: the agent still attaches, with one task.
            (json!({"type": "ready", "protocol": 1, "max_tasks": 2.5}), 1),
            (json!({"type": "ready", "protocol": 1, "max_tasks": -1}), 1),
            (json!({"type": "ready", "protocol": 1, "max_tasks": "2"}), 1),
            (json!({"type": "ready", "protocol": 1, "max_tasks": null}), 1),
        ] {
            let _peer = Peer::attach(&agent, &path, &ready);
            assert_eq!(agent.capacity(), capacity, "{ready}");
        }
    }

    #[test]
    fn a_task_over_the_declared_line_limit_fails_alone() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let mut agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer = Peer::attach(
            &agent,
            &path,
            &json!({"type": "ready", "protocol": 1, "max_line_bytes": 2048}),
        );
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        assert_eq!(
            agent.start_turn(&turn_ctx("task-1", &"x".repeat(2048), deadline)),
            Err(ExecutionError::PayloadTooLarge)
        );
        let turn = std::thread::spawn(move || {
            agent.start_turn(&turn_ctx("task-2", "hello", deadline))
        });
        // The large task was never sent, and the connection is still open.
        assert_eq!(peer.read()["id"], "task-2");
        peer.write(&json!({"type": "result", "id": "task-2", "text": "answer"}));
        assert_eq!(turn.join().expect("turn joins"), Ok("answer".to_owned()));
    }

    #[test]
    fn a_declared_line_limit_stays_between_the_floor_and_the_node_limit() {
        for (declared, limit) in [
            (json!(2048), 2048),
            (json!(0), 1024),
            (json!(u64::MAX), MAX_LINE),
            (json!(-1), MAX_LINE),
            (json!("2048"), MAX_LINE),
        ] {
            assert_eq!(
                super::declared_line_limit(Some(&declared)),
                limit,
                "{declared}"
            );
        }
        assert_eq!(super::declared_line_limit(None), MAX_LINE);
    }

    #[test]
    fn a_large_line_names_its_task_only_in_its_head() {
        let pad = "x".repeat(super::LINE_HEAD);
        let id = |line: String| super::result_id(line.as_bytes());
        assert_eq!(
            id(format!(r#"{{"id":"a\"b","type":"result","text":"{pad}"#)),
            Some("a\"b".to_owned())
        );
        assert_eq!(id(format!(r#"{{"id":"t","text":"{pad}"#)), Some("t".to_owned()));
        assert_eq!(id(format!(r#"{{"type":"result","text":"{pad}","id":"t"}}"#)), None);
        assert_eq!(id(format!(r#"{{"type":"result","id":"{pad}"#)), None);
        assert_eq!(id(format!(r#"{{"type":"progress","id":"t","text":"{pad}"#)), None);
    }

    #[test]
    fn two_turns_are_open_on_one_connection_and_end_separately() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer = Peer::attach(
            &agent,
            &path,
            &json!({"type": "ready", "protocol": 1, "max_tasks": 2}),
        );
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        let start = |id: &'static str| {
            let mut runner = agent.clone();
            std::thread::spawn(move || runner.start_turn(&turn_ctx(id, id, deadline)))
        };
        let first = start("task-1");
        assert_eq!(peer.read()["id"], "task-1");
        let second = start("task-2");
        assert_eq!(peer.read()["id"], "task-2");
        // An answer of the second task ends only the second turn.
        peer.write(&json!({"type": "result", "id": "task-2", "text": "two"}));
        assert_eq!(second.join().expect("turn joins"), Ok("two".to_owned()));
        // A cancel reaches only the task that it names.
        agent.cancel("task-1");
        assert_eq!(peer.read(), json!({"type": "cancel", "id": "task-1"}));
        peer.write(&json!({"type": "cancelled", "id": "task-1"}));
        assert_eq!(first.join().expect("turn joins"), Err(ExecutionError::Cancelled));
    }

    #[test]
    fn no_attached_agent_is_unavailable() {
        let directory = tempfile::tempdir().expect("directory must create");
        let mut agent = ConnectedAgent::listen(
            &crate::data_dir::DataDir::new(directory.path()).agent_socket(),
        )
        .expect("listen");
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        assert_eq!(
            agent.start_turn(&turn_ctx("task-1", "hello", deadline)),
            Err(ExecutionError::Unavailable)
        );
    }

    #[test]
    fn a_turn_past_its_time_limit_times_out_and_is_cancelled() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let mut agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer =
            Peer::attach(&agent, &path, &json!({"type": "ready", "protocol": 1}));
        let deadline =
            Instant::now().checked_add(Duration::from_millis(50)).expect("deadline");
        assert_eq!(
            agent.start_turn(&turn_ctx("task-1", "wait", deadline)),
            Err(ExecutionError::Timeout)
        );
        assert_eq!(peer.read()["type"], "task");
        assert_eq!(peer.read(), json!({"type": "cancel", "id": "task-1"}));
    }

    #[test]
    fn a_replaced_agent_is_closed_and_its_turns_fail() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let ready = json!({"type": "ready", "protocol": 1});
        let mut first = Peer::attach(&agent, &path, &ready);
        let mut runner = agent.clone();
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        let turn = std::thread::spawn(move || {
            runner.start_turn(&turn_ctx("task-1", "hello", deadline))
        });
        assert_eq!(first.read()["id"], "task-1");

        let mut second = Peer::attach(&agent, &path, &ready);
        assert_eq!(first.read(), json!({"type": "cancel", "id": "task-1"}));
        assert!(first.closed());
        assert_eq!(turn.join().expect("turn joins"), Err(ExecutionError::Cancelled));

        let mut runner = agent;
        let turn = std::thread::spawn(move || {
            runner.start_turn(&turn_ctx("task-2", "hello", deadline))
        });
        assert_eq!(second.read()["id"], "task-2");
        second.write(&json!({"type": "result", "id": "task-2", "text": "answer"}));
        assert_eq!(turn.join().expect("turn joins"), Ok("answer".to_owned()));
    }

    #[test]
    fn cancel_before_turn_registration_is_honored() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let mut agent = ConnectedAgent::listen(&path).expect("listen");
        let _peer =
            Peer::attach(&agent, &path, &json!({"type": "ready", "protocol": 1}));
        agent.cancel("task-early");
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        assert_eq!(
            agent.start_turn(&turn_ctx("task-early", "hello", deadline)),
            Err(ExecutionError::Cancelled)
        );
    }

    #[test]
    fn a_cancel_for_a_run_that_started_no_turn_does_not_stop_the_next_run() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer =
            Peer::attach(&agent, &path, &json!({"type": "ready", "protocol": 1}));
        peer.stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout must set");
        // The lease renewal of a run failed before its turn started, and
        // the run ended.
        agent.cancel("task-1");
        agent.forget("task-1");
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        let mut runner = agent;
        let turn = std::thread::spawn(move || {
            runner.start_turn(&turn_ctx("task-1", "hello", deadline))
        });
        assert_eq!(peer.read()["type"], "task");
        peer.write(&json!({"type": "result", "id": "task-1", "text": "answer"}));
        assert_eq!(turn.join().expect("turn joins"), Ok("answer".to_owned()));
    }

    #[test]
    fn a_cancel_after_the_turn_ended_is_not_kept_for_a_later_start() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer =
            Peer::attach(&agent, &path, &json!({"type": "ready", "protocol": 1}));
        peer.stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout must set");
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        let answer = |peer: &mut Peer| {
            let mut runner = agent.clone();
            let turn = std::thread::spawn(move || {
                runner.start_turn(&turn_ctx("task-1", "hello", deadline))
            });
            assert_eq!(peer.read()["type"], "task");
            peer.write(&json!({"type": "result", "id": "task-1", "text": "answer"}));
            turn.join().expect("turn joins")
        };
        assert_eq!(answer(&mut peer), Ok("answer".to_owned()));
        // The node may cancel a task that already ended; that cancel is
        // not an early one for a turn that starts later.
        agent.cancel("task-1");
        assert_eq!(answer(&mut peer), Ok("answer".to_owned()));
    }

    #[test]
    fn a_cancel_never_reaches_the_agent_before_its_task() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let mut peer =
            Peer::attach(&agent, &path, &json!({"type": "ready", "protocol": 1}));
        peer.stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout must set");
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        for round in 0..100 {
            let id = format!("task-{round}");
            let mut runner = agent.clone();
            let ctx = turn_ctx(&id, "hello", deadline);
            let turn = std::thread::spawn(move || runner.start_turn(&ctx));
            // The cancels race with the start of the turn. One that comes
            // before the start is kept and no task is sent.
            let canceller = agent.clone();
            let task = id.clone();
            let cancels = std::thread::spawn(move || {
                for _ in 0..20 {
                    canceller.cancel(&task);
                }
            });
            cancels.join().expect("cancels join");
            // A marker turn ends the lines of this round.
            let mut marker = agent.clone();
            let mark = std::thread::spawn(move || {
                marker.start_turn(&turn_ctx("marker", "hello", deadline))
            });
            let mut first = None;
            loop {
                let line = peer.read();
                if line["id"] == "marker" {
                    break;
                }
                first.get_or_insert(line);
            }
            if let Some(first) = first {
                assert_eq!(first["type"], "task", "round {round}");
                peer.write(&json!({"type": "cancelled", "id": id}));
            }
            peer.write(&json!({"type": "result", "id": "marker", "text": "m"}));
            assert_eq!(mark.join().expect("marker joins"), Ok("m".to_owned()));
            assert_eq!(
                turn.join().expect("turn joins"),
                Err(ExecutionError::Cancelled)
            );
        }
    }

    #[test]
    fn a_connection_that_ended_takes_no_turn() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let peer =
            Peer::attach(&agent, &path, &json!({"type": "ready", "protocol": 1}));
        // What a turn holds between `connection()` and its insert.
        let (_, taken, _) = agent.connection().expect("a connection");
        // The agent closes only its sending side: it still reads.
        peer.stream.shutdown(std::net::Shutdown::Write).expect("half close");
        let deadline =
            Instant::now().checked_add(Duration::from_secs(5)).expect("deadline");
        while !taken.lock().expect("turns lock").closed {
            assert!(Instant::now() < deadline, "the connection must close");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_replaced_connection_takes_no_turn() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        let agent = ConnectedAgent::listen(&path).expect("listen");
        let ready = json!({"type": "ready", "protocol": 1});
        let _first = Peer::attach(&agent, &path, &ready);
        let (_, taken, _) = agent.connection().expect("a connection");
        let _second = Peer::attach(&agent, &path, &ready);
        // `attach` returns when the new connection is in place; the old
        // one was closed for turns before that.
        assert!(taken.lock().expect("turns lock").closed);
    }

    #[test]
    fn a_file_that_is_not_a_socket_is_kept() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = crate::data_dir::DataDir::new(directory.path()).agent_socket();
        std::fs::write(&path, "owner data").expect("file must write");
        assert!(ConnectedAgent::listen(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), Some("owner data"));
    }
}
