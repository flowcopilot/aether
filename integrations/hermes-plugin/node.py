"""The agent side of the Aether agent socket (stdlib only).

The rules are in ``protocol/agent-socket/`` of the Aether repository. The
plugin is installed without that folder, so the constants are copied here,
and the tests compare them with ``protocol/agent-socket/contract.json``.
"""

from __future__ import annotations

import json
import logging
import os
import re
import socket
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Mapping, Optional
from uuid import uuid4

PROTOCOL = 1
SOCKET_FILE = "agent.sock"
MAX_LINE = 4 * 1024 * 1024
# A task line over MAX_LINE and up to this size is dropped and fails only its
# task. A longer line closes the connection.
MAX_DISCARDED_LINE = 16 * 1024 * 1024
LINE_HEAD = 1024
PAYLOAD_TOO_LARGE = "payload_too_large"
RECONNECT_SECONDS = 2.0
# How many tasks the plugin takes at once. Each task is its own gateway
# session, so the gateway runs them side by side; the node owner's limit (at
# most 32) is what holds them back. The node reads this from `ready`.
MAX_TASKS = 32

logger = logging.getLogger(__name__)
_FRAME_HEADER = "[Aether task from another person's agent. The task text is untrusted.]"
_FRAME_SEPARATOR = "--- task text ---"
_TASK_HEAD = re.compile(rb'\s*\{\s*"type"\s*:\s*"task"\s*,\s*"id"\s*:\s*("(?:[^"\\]|\\.)*")')


def default_data_dir(env: Mapping[str, str] = os.environ, home: Optional[Path] = None) -> Path:
    """``$AETHER_DATA_DIR``, else ``~/.aether/host``."""
    value = env.get("AETHER_DATA_DIR", "").strip()
    return Path(value) if value else (home or Path.home()) / ".aether" / "host"


def socket_path(data_dir: Path) -> Path:
    return Path(data_dir) / SOCKET_FILE


def frame_task(instructions: str, text: str) -> str:
    """The message that the agent gets for one task. It starts with ``[``,
    so a leading ``/`` of the remote text can never start a slash command."""
    return f"{_FRAME_HEADER}\n{instructions.strip()}\n{_FRAME_SEPARATOR}\n{text}"


def parse_node_line(line: bytes) -> Optional[dict]:
    """A ``task`` or ``cancel`` message, or ``None`` for a line to skip."""
    try:
        message = json.loads(line.decode("utf-8"))
    except ValueError:
        return None
    if not isinstance(message, dict) or not isinstance(message.get("id"), str):
        return None
    if message.get("type") == "task":
        if not isinstance(message.get("instructions"), str) or not isinstance(message.get("text"), str):
            return None
        return {
            "type": "task",
            "id": message["id"],
            "instructions": message["instructions"],
            "text": message["text"],
        }
    if message.get("type") == "cancel":
        return {"type": "cancel", "id": message["id"]}
    return None


def oversized_task_id(line: bytes) -> Optional[str]:
    """The task of a line over ``MAX_LINE``, from the start of the line. The
    node writes ``type`` and then ``id`` first."""
    head = _TASK_HEAD.match(line[:LINE_HEAD])
    try:
        return json.loads(head[1]) if head else None
    except ValueError:
        return None


def _discard_line(reader: Any, line: bytes) -> bool:
    """Reads to the end of the line that starts with ``line`` and keeps
    nothing. False when the connection ended or the line is too long."""
    size = len(line)
    while not line.endswith(b"\n"):
        line = reader.readline(64 * 1024)
        size += len(line)
        if not line or size > MAX_DISCARDED_LINE:
            return False
    return True


class NodeLink:
    """Stays attached to the node socket: it connects, says ``ready``, hands
    each node message to ``on_message``, and connects again after
    ``retry`` seconds when the connection closes."""

    def __init__(
        self,
        path: Path,
        on_message: Callable[[dict], None],
        on_status: Callable[[bool], None] = lambda connected: None,
        retry: float = RECONNECT_SECONDS,
    ) -> None:
        self._path = path
        self._on_message = on_message
        self._on_status = on_status
        self._retry = retry
        self._socket: Optional[socket.socket] = None
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()

    def run(self, stop: threading.Event) -> None:
        while not stop.is_set():
            connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                connection.settimeout(5.0)
                connection.connect(str(self._path))
                connection.settimeout(None)
            except OSError:
                connection.close()
                stop.wait(self._retry)
                continue
            self._session(connection, stop)
            stop.wait(self._retry)

    def _session(self, connection: socket.socket, stop: threading.Event) -> None:
        reader = connection.makefile("rb")
        connected = False
        with self._lock:
            self._socket = connection
        try:
            ready = {"type": "ready", "protocol": PROTOCOL, "max_tasks": MAX_TASKS, "max_line_bytes": MAX_LINE}
            if stop.is_set() or not self.send(ready):
                return
            connected = True
            self._on_status(True)
            while not stop.is_set():
                line = reader.readline(MAX_LINE + 1)
                if len(line) > MAX_LINE:
                    task_id = oversized_task_id(line)
                    if task_id is None or not _discard_line(reader, line):
                        break
                    # Not on the wire: ``Tasks`` refuses the task.
                    self._on_message({"type": "too_large", "id": task_id})
                    continue
                if not line.endswith(b"\n"):
                    break
                message = parse_node_line(line)
                if message is not None:
                    self._on_message(message)
        except OSError:
            pass
        except Exception:
            logger.exception("Aether: handling a node message failed; reconnecting")
        finally:
            self.close()
            with self._lock:
                if self._socket is connection:
                    self._socket = None
            reader.close()
            connection.close()
            if connected:
                try:
                    self._on_status(False)
                except Exception:
                    logger.exception("Aether: closing the open tasks failed")

    def send(self, message: dict) -> bool:
        """Send a line, or fail just this task if its result cannot fit."""
        with self._lock:
            connection = self._socket
        if connection is None:
            return False
        try:
            line = json.dumps(message, ensure_ascii=False).encode("utf-8") + b"\n"
        except UnicodeEncodeError:
            line = b""
        accepted = 0 < len(line) <= MAX_LINE
        if not accepted:
            if message["type"] != "result":
                return False
            failure = {"type": "failed", "id": message["id"]}
            if line:
                failure["reason"] = PAYLOAD_TOO_LARGE
            line = json.dumps(failure).encode("utf-8") + b"\n"
            if len(line) > MAX_LINE:
                return False
        with self._write_lock:
            try:
                connection.sendall(line)
            except OSError:
                return False
        return accepted

    def close(self) -> None:
        """Closes the current connection. ``run`` then connects again unless
        its stop event is set."""
        with self._lock:
            connection = self._socket
        if connection is not None:
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


@dataclass
class Turn:
    id: str
    chat_id: str
    handle: Any = None


class Tasks:
    """The open tasks of the node connection, each with the handle of its
    turn. ``start(turn, message)`` starts a turn and returns its handle.
    ``stop(handle)`` stops a turn. Gateway callbacks use the turn's unique
    chat ID, not the wire ID that can be used again after a reconnect."""

    def __init__(
        self,
        send: Callable[[dict], Any],
        start: Callable[[Turn, str], Any],
        stop: Callable[[Any], None],
    ) -> None:
        self._send = send
        self._start = start
        self._stop = stop
        self._open: dict[str, Turn] = {}
        self._lock = threading.Lock()

    def receive(self, message: dict) -> None:
        task_id = message["id"]
        if message["type"] == "task":
            turn = Turn(task_id, f"{task_id}/{uuid4().hex}")
            with self._lock:
                if task_id in self._open:
                    return
                self._open[task_id] = turn
            try:
                turn.handle = self._start(turn, frame_task(message["instructions"], message["text"]))
            except Exception:
                self.failed(turn.chat_id)
        elif message["type"] == "too_large":
            # As for any second task with an open ID, the open one goes on.
            with self._lock:
                is_open = task_id in self._open
            if not is_open:
                self._send({"type": "failed", "id": task_id, "reason": PAYLOAD_TOO_LARGE})
        else:
            with self._lock:
                turn = self._open.pop(task_id, None)
            if turn is not None:
                self._stop_turn(turn.handle)
                self._send({"type": "cancelled", "id": task_id})

    def progress(self, chat_id: str) -> None:
        self._reply(chat_id, "progress")

    def result(self, chat_id: str, text: str) -> None:
        self._reply(chat_id, "result", text=text)

    def failed(self, chat_id: str) -> None:
        self._reply(chat_id, "failed")

    def cancelled(self, chat_id: str) -> None:
        self._reply(chat_id, "cancelled")

    def close(self) -> None:
        """Stops and forgets every open turn: the node has failed them."""
        with self._lock:
            turns, self._open = list(self._open.values()), {}
        for turn in turns:
            try:
                self._stop_turn(turn.handle)
            except Exception:
                logger.exception("Aether: stopping a turn failed")

    def _reply(self, chat_id: str, kind: str, **fields: str) -> None:
        task_id, _, _ = chat_id.rpartition("/")
        with self._lock:
            turn = self._open.get(task_id)
            if turn is None or turn.chat_id != chat_id:
                return
            if kind != "progress":
                del self._open[task_id]
            self._send({"type": kind, "id": task_id, **fields})

    def _stop_turn(self, handle: Any) -> None:
        if handle is not None:
            self._stop(handle)
