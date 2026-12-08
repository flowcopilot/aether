use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use aether_store::AuditActor;

use crate::admin::{
    AdminError, ApplyOutcome, AuditEntry, ChangeOutcome, ChangeRequest,
    SharedAdministration,
};

const MAX_SOCKET_BYTES: u64 = 65_536;
/// A busy node can delay its accept loop. One second was too short under load,
/// and a caller then saw a timeout for a request that the node still answers.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(12);

const fn max_audit_page() -> usize {
    51
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    Audit {
        #[serde(default)]
        cursor: usize,
        #[serde(default = "max_audit_page")]
        limit: usize,
    },
    DirectGrants,
    OwnerGrants,
    CreateInvite {
        friend_name: String,
        endpoint_id: String,
        days: u64,
    },
    RevokeGrant {
        id: String,
    },
    SetHub {
        url: String,
    },
    SetRelay {
        url: Option<String>,
    },
    Cancel {
        task_id: String,
    },
    Change {
        change: Box<ChangeRequest>,
        dry_run: bool,
    },
    /// Starts a round of the node's outbox.
    OutboxWake,
    UpdatePolicy {
        workspace: Option<String>,
        max_context_tokens: Option<u32>,
        max_seconds: Option<u64>,
        queue_global: Option<usize>,
        queue_per_peer: Option<usize>,
        running_tasks: Option<usize>,
        dry_run: bool,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Audit { entries: Vec<AuditEntry> },
    DirectGrants { grants: Vec<DirectGrantInfo> },
    Invitation { line: String },
    Cancelled,
    Applied,
    Pending,
    Validated,
    Error { code: String },
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectGrantInfo {
    pub id: String,
    pub agent: String,
    pub endpoint_id: String,
    pub expires_at: i64,
}

pub fn start(path: &Path, administration: SharedAdministration) -> io::Result<()> {
    fs::create_dir_all(
        path.parent().ok_or_else(|| io::Error::other("socket path has no parent"))?,
    )?;
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "socket path is not a socket",
            ));
        }
        match UnixStream::connect(path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "administration service is already running",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
            Err(error) => return Err(error),
        }
        fs::remove_file(path)?;
    }
    let data_dir = path
        .parent()
        .ok_or_else(|| io::Error::other("socket path has no parent"))?
        .to_path_buf();
    let listener = bind_private(path, &data_dir)?;
    let (queue, waiting) = std::sync::mpsc::sync_channel(16);
    let waiting = std::sync::Arc::new(std::sync::Mutex::new(waiting));
    for _ in 0..4 {
        let waiting = std::sync::Arc::clone(&waiting);
        let administration = administration.clone();
        let data_dir = data_dir.clone();
        thread::spawn(move || {
            loop {
                let Ok(stream) = waiting
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv()
                else {
                    break;
                };
                let _ = serve(stream, &administration, &data_dir);
            }
        });
    }
    drop(administration);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = queue.try_send(stream);
        }
    });
    Ok(())
}

/// The staging directory, in the socket's directory, that a socket is bound
/// in. Its name is as long as `admin.sock`, so a socket path that fits the
/// system's limit at its place also fits there.
const STAGING_DIRECTORY: &str = ".admin.d";

/// Binds a socket that only this user can connect to at `path`, in the
/// directory `parent`.
///
/// A socket gets its mode only after it is bound, so a socket bound at
/// `path` takes the umask's mode for a moment. It is bound instead in a
/// staging directory that only this user can enter, set to `0600`, and then
/// moved to `path`.
fn bind_private(path: &Path, parent: &Path) -> io::Result<UnixListener> {
    let staging = parent.join(STAGING_DIRECTORY);
    match fs::remove_dir_all(&staging) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let staged = staging.join("s");
    let bound = UnixListener::bind(&staged).and_then(|listener| {
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))?;
        fs::rename(&staged, path)?;
        Ok(listener)
    });
    let _ = fs::remove_dir_all(&staging);
    bound
}

pub fn send(path: &Path, request: &Request) -> io::Result<Response> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    serde_json::to_writer(&mut stream, request).map_err(io::Error::other)?;
    stream.write_all(b"\n")?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut response = Vec::new();
    read_limited(&mut stream, &mut response)?;
    serde_json::from_slice(&response).map_err(io::Error::other)
}

fn serve(
    mut stream: UnixStream,
    administration: &SharedAdministration,
    data_dir: &Path,
) -> io::Result<()> {
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    let mut request = Vec::new();
    let response = match read_request(&mut stream, &mut request)
        .and_then(|()| serde_json::from_slice(&request).map_err(io::Error::other))
    {
        Ok(request) => handle(administration, data_dir, request),
        Err(_) => Response::Error { code: "invalid".to_owned() },
    };
    serde_json::to_writer(&mut stream, &response).map_err(io::Error::other)
}

/// Reads one request, ended by a newline or by end of file. The newline is
/// what a current client sends: on macOS, a client's `shutdown(Write)` that
/// happens while its connection still waits in the accept backlog can fail
/// to reach this side, so a request framed only by end of file then stalls
/// both peers until their timeouts.
fn read_request(stream: &mut UnixStream, output: &mut Vec<u8>) -> io::Result<()> {
    let mut reader = BufReader::new(stream.take(MAX_SOCKET_BYTES + 1));
    reader.read_until(b'\n', output)?;
    within_limit(output)
}

fn read_limited(stream: &mut UnixStream, output: &mut Vec<u8>) -> io::Result<()> {
    let mut reader = stream.take(MAX_SOCKET_BYTES + 1);
    reader.read_to_end(output)?;
    within_limit(output)
}

fn handle(
    administration: &SharedAdministration,
    data_dir: &Path,
    request: Request,
) -> Response {
    match request {
        Request::CreateInvite { friend_name, endpoint_id, days } => {
            create_invite_response(
                administration,
                data_dir,
                &friend_name,
                &endpoint_id,
                days,
            )
        }
        Request::Audit { cursor, limit } => {
            match aether_store::NodeStore::in_dir(data_dir).and_then(|store| {
                crate::admin::read_audit_entries(
                    &store,
                    cursor,
                    limit.min(max_audit_page()),
                )
            }) {
                Ok(entries) => Response::Audit { entries },
                Err(_) => Response::Error { code: "unavailable".to_owned() },
            }
        }
        request @ (Request::DirectGrants | Request::OwnerGrants) => {
            with_lock(administration, |administration| match administration.grants() {
                Ok(grants) => Response::DirectGrants {
                    grants: grants
                        .into_iter()
                        .filter(|grant| {
                            crate::admin::grant_is_owner_visible(grant)
                                && (matches!(request, Request::OwnerGrants)
                                    || grant.scope_id.as_str() == crate::direct::SCOPE)
                        })
                        .map(|grant| DirectGrantInfo {
                            id: grant.id.as_str().to_owned(),
                            agent: grant.subject_agent_id.as_str().to_owned(),
                            endpoint_id: grant.subject_endpoint_id.as_str().to_owned(),
                            expires_at: aether_core::time::unix_timestamp(
                                grant.expires_at,
                            )
                            .unwrap_or(i64::MAX),
                        })
                        .collect(),
                },
                Err(_) => Response::Error { code: "unavailable".to_owned() },
            })
        }
        Request::RevokeGrant { id } => with_lock(administration, |administration| {
            let Ok(grants) = administration.grants() else {
                return Response::Error { code: "unavailable".to_owned() };
            };
            if !grants.iter().any(|grant| {
                grant.id.as_str() == id && crate::admin::grant_is_owner_visible(grant)
            }) {
                return Response::Error { code: "not_found".to_owned() };
            }
            match administration.revoke(&id, AuditActor::Mcp) {
                Ok(()) => Response::Applied,
                Err(error) => error_response(&error),
            }
        }),
        Request::SetHub { url } => with_lock(administration, |administration| {
            let change = match (ChangeRequest::Hub { url }).into_change() {
                Ok(change) => change,
                Err(error) => return error_response(&error),
            };
            match administration.apply(&change, AuditActor::Mcp) {
                Ok(ApplyOutcome::Applied) => Response::Applied,
                Ok(ApplyOutcome::Pending) => Response::Pending,
                Err(error) => error_response(&error),
            }
        }),
        Request::SetRelay { url } => match set_relay(administration, data_dir, url) {
            Ok(()) => Response::Applied,
            Err(error) => error_response(&error),
        },
        Request::Cancel { task_id } => with_lock(administration, |administration| {
            match administration.cancel_task(&task_id) {
                Ok(()) => Response::Cancelled,
                Err(error) => error_response(&error),
            }
        }),
        Request::OutboxWake => with_lock(administration, |administration| {
            match administration.wake_outbox() {
                Ok(()) => Response::Applied,
                Err(error) => error_response(&error),
            }
        }),
        Request::Change { change, dry_run } => {
            let change = match change.as_ref().clone().into_change() {
                Ok(change) => change,
                Err(error) => return error_response(&error),
            };
            match crate::admin::submit_shared(administration, &change, dry_run) {
                Ok(ChangeOutcome::Validated) => Response::Validated,
                Ok(ChangeOutcome::Applied) => Response::Applied,
                Ok(ChangeOutcome::Pending) => Response::Pending,
                Err(error) => error_response(&error),
            }
        }
        Request::UpdatePolicy {
            workspace,
            max_context_tokens,
            max_seconds,
            queue_global,
            queue_per_peer,
            running_tasks,
            dry_run,
        } => with_lock(administration, |administration| {
            let Some(mut settings) =
                crate::policy::policy_settings(data_dir).ok().flatten()
            else {
                return Response::Error { code: "unavailable".to_owned() };
            };
            if let Some(workspace) = workspace {
                settings.workspace = workspace.into();
            }
            if let Some(value) = max_context_tokens {
                settings.max_context_tokens = value;
            }
            if let Some(value) = max_seconds {
                settings.max_seconds = value;
            }
            if let Some(value) = queue_global {
                settings.queue.set(aether_core::limits::QueueLimitId::Global, value);
            }
            if let Some(value) = queue_per_peer {
                settings.queue.set(aether_core::limits::QueueLimitId::PerPeer, value);
            }
            if let Some(value) = running_tasks {
                settings.queue.set(aether_core::limits::QueueLimitId::Running, value);
            }
            if dry_run {
                match crate::policy::validate_policy_settings(&settings) {
                    Ok(()) => Response::Validated,
                    Err(_) => Response::Error { code: "invalid".to_owned() },
                }
            } else {
                match administration.save_policy_settings(&settings, AuditActor::Mcp) {
                    Ok(ApplyOutcome::Applied) => Response::Applied,
                    // A new task folder root or a higher limit waits for the
                    // owner's confirmation in the UI.
                    Ok(ApplyOutcome::Pending) => Response::Pending,
                    Err(error) => error_response(&error),
                }
            }
        }),
    }
}

fn set_relay(
    administration: &SharedAdministration,
    data_dir: &Path,
    url: Option<String>,
) -> Result<(), crate::admin::AdminError> {
    use crate::admin::AdminError;
    use aether_store::AuditResult;
    if url.as_deref().is_some_and(|url| !crate::transport::relay::valid_relay_url(url))
    {
        return Err(AdminError::InvalidField("relay"));
    }
    let node = administration.lock().map_err(|_| AdminError::Store)?.relay_node()?;
    let store =
        aether_store::NodeStore::in_dir(data_dir).map_err(|_| AdminError::Store)?;
    let audit = store
        .record_change(AuditActor::Mcp, AuditResult::Applied)
        .map_err(|_| AdminError::Store)?;
    let result = node.set_relay(url);
    if result.is_err() {
        store.fail_change(audit).map_err(|_| AdminError::Store)?;
    }
    result
}

/// The response of `respond` with the locked administration; `unavailable`
/// when the lock is poisoned.
fn with_lock(
    administration: &SharedAdministration,
    respond: impl FnOnce(&mut crate::admin::Administration) -> Response,
) -> Response {
    match administration.lock() {
        Ok(mut administration) => respond(&mut administration),
        Err(_) => Response::Error { code: "unavailable".to_owned() },
    }
}

/// An error when `message` is over the socket's limit.
fn within_limit(message: &[u8]) -> io::Result<()> {
    if u64::try_from(message.len()).map_or(true, |length| length > MAX_SOCKET_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "socket message is too large",
        ));
    }
    Ok(())
}

fn create_invite_response(
    administration: &SharedAdministration,
    data_dir: &Path,
    friend_name: &str,
    endpoint_id: &str,
    days: u64,
) -> Response {
    let agent_name = crate::invites::invite_agent_name(data_dir, None);
    let signing = crate::invites::DirectInviteSigning::for_data_dir(data_dir);
    match crate::invites::sign_direct_invite(
        administration,
        &signing,
        &agent_name,
        friend_name,
        endpoint_id,
        days,
        crate::access_groups::FRIENDS_GROUP,
        AuditActor::Mcp,
    ) {
        Ok((line, _)) => Response::Invitation { line },
        Err(crate::invites::InviteError::Refused) => {
            Response::Error { code: "unavailable".to_owned() }
        }
        Err(crate::invites::InviteError::Internal(_)) => {
            Response::Error { code: "invalid".to_owned() }
        }
    }
}

fn error_response(error: &AdminError) -> Response {
    let code = match error {
        AdminError::InvalidField(_) => "invalid",
        AdminError::Expired => "expired",
        AdminError::ConfirmationRequired => "confirmation_required",
        AdminError::Store => "unavailable",
        AdminError::Task => "task",
        AdminError::Unsupported(_) => "unsupported",
        AdminError::Stale => "stale",
    };
    Response::Error { code: code.to_owned() }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
    };

    use super::{Request, Response, send, start};
    use crate::admin::test_support::shared_in;

    #[test]
    fn queue_limit_increase_returns_pending_on_the_socket() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let administration = shared_in(directory.path());
        let node = std::sync::Arc::new(
            crate::admin::test_support::FakeNode::default().with_queue_limit(1),
        );
        administration.lock().expect("administration must unlock").set_live(node);
        start(&socket, administration).expect("socket must start");
        assert!(matches!(
            send(
                &socket,
                &Request::Change {
                    change: Box::new(crate::admin::ChangeRequest::Limit {
                        id: aether_core::limits::QueueLimitId::Global,
                        limit: 2,
                    }),
                    dry_run: false,
                }
            )
            .expect("change must send"),
            Response::Pending
        ));
    }

    #[test]
    fn high_risk_grant_from_mcp_is_pending_and_audited() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let administration = shared_in(directory.path());
        let node = std::sync::Arc::new(
            crate::admin::test_support::FakeNode::default().with_queue_limit(1),
        );
        administration.lock().expect("administration must unlock").set_live(node);
        start(&socket, administration).expect("socket must start");
        let grant = crate::admin::peer_grant();
        let id = grant.id.as_str();
        assert!(matches!(
            send(
                &socket,
                &Request::Change {
                    change: Box::new(crate::admin::ChangeRequest::Grant {
                        id: id.to_owned(),
                        grant,
                    }),
                    dry_run: false,
                }
            )
            .expect("change must send"),
            Response::Pending
        ));
        assert!(matches!(
            send(&socket, &Request::Audit { cursor: 0, limit: 50 }).expect("audit must send"),
            Response::Audit { entries }
                if entries.last().is_some_and(|entry| entry.actor == "mcp" && entry.result == "pending")
        ));
    }

    #[test]
    fn workspace_change_from_mcp_is_pending_on_the_socket() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let administration = shared_in(directory.path());
        start(&socket, administration).expect("socket must start");
        assert!(matches!(
            send(
                &socket,
                &Request::Change {
                    change: Box::new(crate::admin::ChangeRequest::Workspace {
                        id: "workspace".to_owned(),
                        path: "project".to_owned(),
                    }),
                    dry_run: false,
                }
            )
            .expect("change must send"),
            Response::Pending
        ));
    }

    #[test]
    fn outbox_wake_reaches_the_node_and_is_unsupported_without_one() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let administration = shared_in(directory.path());
        start(&socket, administration.clone()).expect("socket must start");
        assert!(matches!(
            send(&socket, &Request::OutboxWake).expect("wake must send"),
            Response::Error { code } if code == "unsupported"
        ));
        let node = std::sync::Arc::new(crate::admin::test_support::FakeNode::default());
        administration
            .lock()
            .expect("administration must unlock")
            .set_live(node.clone());
        assert!(matches!(
            send(&socket, &Request::OutboxWake).expect("wake must send"),
            Response::Applied
        ));
        // The wake is kept for the next wait of the outbox.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime must build");
        runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                node.outbox().notified(),
            )
            .await
            .expect("the outbox must be woken");
        });
    }

    #[test]
    fn socket_rejects_oversized_messages_and_recovers_stale_sockets() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        drop(UnixListener::bind(&socket).expect("stale socket must create"));
        let administration = shared_in(directory.path());
        start(&socket, administration).expect("stale socket must recover");
        let mut stream = std::os::unix::net::UnixStream::connect(&socket)
            .expect("socket must connect");
        stream
            .write_all(&vec![
                b'x';
                usize::try_from(super::MAX_SOCKET_BYTES + 1)
                    .expect("the limit must fit in memory")
            ])
            .expect("message must write");
        // The server stops reading at the limit and may answer and close
        // before this shutdown; macOS then reports `NotConnected`. The
        // answer is still there to read.
        match stream.shutdown(std::net::Shutdown::Write) {
            Err(error) if error.kind() != std::io::ErrorKind::NotConnected => {
                panic!("write must close: {error}")
            }
            _ => {}
        }
        let mut response = Vec::new();
        stream.read_to_end(&mut response).expect("response must read");
        assert!(matches!(
            serde_json::from_slice::<Response>(&response).expect("response must decode"),
            Response::Error { code } if code == "invalid"
        ));
    }

    #[test]
    fn the_socket_is_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        // A leftover staging directory from a crash does not stop a start.
        std::fs::create_dir(directory.path().join(super::STAGING_DIRECTORY))
            .expect("leftover must create");
        start(&socket, shared_in(directory.path())).expect("socket must start");
        let mode =
            std::fs::metadata(&socket).expect("socket must exist").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!directory.path().join(super::STAGING_DIRECTORY).exists());
        assert!(matches!(
            send(&socket, &Request::OutboxWake).expect("socket must answer"),
            Response::Error { .. } | Response::Applied
        ));
    }

    #[test]
    fn socket_does_not_replace_an_active_owner() {
        let directory = tempfile::tempdir().expect("directory must create");
        let socket = crate::data_dir::DataDir::new(directory.path()).admin_socket();
        let listener = UnixListener::bind(&socket).expect("socket must bind");

        let error = start(&socket, shared_in(directory.path()))
            .expect_err("second owner must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        assert!(socket.exists());

        drop(listener);
    }
}
