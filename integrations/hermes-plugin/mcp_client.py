"""A stdio client of ``aether mcp serve`` (stdlib only).

The send tools use the same MCP server as every other agent that sends Aether
tasks, so contacts, hub names, the outbox and offline delivery work the same
way.

One process serves all the requests for one command. Hermes calls the tools
from more than one thread, so a lock lets one request at a time use the
process. When the process stops, the next request starts a new one.
"""

from __future__ import annotations

import atexit
import json
import os
import queue
import select
import subprocess
import threading
import time
from pathlib import Path
from typing import Any, Optional

_PROTOCOL_VERSION = "2025-06-18"
_PLUGIN = Path(__file__).resolve().parent
_MAX_REPLY_BYTES = 8 * 1024 * 1024
_QUEUED_LINES = 4


class McpError(Exception):
    """The MCP server could not run the call."""


class _Stale(Exception):
    """A kept process stopped before the request was written."""


class _Server:
    """One ``aether mcp serve`` process, started on the first call."""

    def __init__(self, command: list[str]) -> None:
        self._command = command
        self.lock = threading.Lock()
        self._process: Optional[subprocess.Popen] = None
        self._closed: Optional[threading.Event] = None
        self._lines: "queue.Queue[Optional[bytes]]" = queue.Queue(maxsize=_QUEUED_LINES)
        self._next_id = 0

    def request(self, method: str, params: dict[str, Any], deadline: float) -> dict:
        """Sends one request and returns its reply. The caller holds
        ``lock``."""
        if self._process is not None:
            try:
                return self._call(method, params, deadline)
            except _Stale:
                self.close()
        self._start(deadline)
        try:
            return self._call(method, params, deadline)
        except _Stale as error:
            self.close()
            raise McpError("the Aether MCP server stopped") from error

    def _start(self, deadline: float) -> None:
        try:
            process = subprocess.Popen(
                self._command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
            )
        except OSError as error:
            raise McpError(f"cannot start {self._command[0]}: {error}") from error
        lines: "queue.Queue[Optional[bytes]]" = queue.Queue(maxsize=_QUEUED_LINES)
        closed = threading.Event()

        def enqueue(line: Optional[bytes]) -> None:
            while not closed.is_set():
                try:
                    lines.put(line, timeout=0.1)
                    return
                except queue.Full:
                    continue

        def read() -> None:
            assert process.stdout is not None
            buffer = bytearray()
            try:
                with process.stdout as stdout:
                    fd = stdout.fileno()
                    poller = select.poll()
                    poller.register(fd, select.POLLIN)
                    while not closed.is_set():
                        if not poller.poll(100):
                            continue
                        chunk = os.read(fd, 65536)
                        if not chunk:
                            return
                        parts = chunk.split(b"\n")
                        buffer.extend(parts[0])
                        if len(buffer) >= _MAX_REPLY_BYTES:
                            return
                        if len(parts) > 1:
                            enqueue(bytes(buffer))
                            for line in parts[1:-1]:
                                enqueue(line)
                            buffer = bytearray(parts[-1])
            except OSError:
                pass
            finally:
                enqueue(None)

        threading.Thread(target=read, name="aether-mcp", daemon=True).start()
        self._process = process
        self._closed = closed
        self._lines = lines
        try:
            request_id = self._request("initialize", {
                "protocolVersion": _PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "hermes-aether", "version": _plugin_version()},
            })
            if "error" in self._response(request_id, deadline):
                raise McpError("the Aether MCP server refused the session")
            self._write({"jsonrpc": "2.0", "method": "notifications/initialized"})
        except OSError as error:
            self.close()
            raise McpError(f"the Aether MCP server failed: {error}") from error
        except BaseException:
            self.close()
            raise

    def _call(self, method: str, params: dict[str, Any], deadline: float) -> dict:
        assert self._process is not None
        if self._process.poll() is not None:
            raise _Stale()
        try:
            request_id = self._request(method, params)
        except OSError as error:
            # A write can fail after part of the call was sent. Do not retry.
            self.close()
            raise McpError("could not write to the Aether MCP server") from error
        try:
            return self._response(request_id, deadline)
        except BaseException:
            # The request was written: it is not sent again.
            self.close()
            raise

    def _request(self, method: str, params: dict) -> int:
        self._next_id += 1
        self._write({"jsonrpc": "2.0", "id": self._next_id, "method": method, "params": params})
        return self._next_id

    def _write(self, message: dict) -> None:
        assert self._process is not None and self._process.stdin is not None
        self._process.stdin.write(json.dumps(message).encode("utf-8") + b"\n")
        self._process.stdin.flush()

    def _response(self, request_id: int, deadline: float) -> dict:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise McpError("the Aether MCP server did not answer in time")
            try:
                line = self._lines.get(timeout=remaining)
            except queue.Empty as error:
                raise McpError("the Aether MCP server did not answer in time") from error
            if line is None:
                raise McpError("the Aether MCP server stopped")
            try:
                message = json.loads(line)
            except ValueError:
                continue
            if isinstance(message, dict) and message.get("id") == request_id:
                if "error" in message:
                    if "result" in message or not isinstance(message["error"], dict):
                        raise McpError("invalid error from the Aether MCP server")
                elif not isinstance(message.get("result"), dict):
                    raise McpError("invalid result from the Aether MCP server")
                return message

    def close(self, wait: float = 0) -> None:
        """Stops the process. It waits ``wait`` seconds for a clean exit,
        then kills it."""
        process, self._process = self._process, None
        closed, self._closed = self._closed, None
        if closed is not None:
            closed.set()
            self._lines = queue.Queue(maxsize=_QUEUED_LINES)
        if process is None:
            return
        try:
            if process.stdin is not None:
                process.stdin.close()
        except OSError:
            pass
        try:
            if wait > 0:
                process.wait(timeout=wait)
        except subprocess.TimeoutExpired:
            pass
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass


_servers: dict[tuple[str, ...], _Server] = {}
_servers_lock = threading.Lock()


def _server(command: list[str]) -> _Server:
    with _servers_lock:
        server = _servers.get(tuple(command))
        if server is None:
            server = _servers[tuple(command)] = _Server(command)
        return server


@atexit.register
def close_all() -> None:
    """Stops all the processes. It does not wait for a call that runs."""
    with _servers_lock:
        servers = list(_servers.values())
    for server in servers:
        if server.lock.acquire(timeout=1):
            try:
                server.close(wait=1)
            finally:
                server.lock.release()


def _request(command: list[str], method: str, params: dict[str, Any], timeout: float) -> dict:
    deadline = time.monotonic() + timeout
    server = _server(command)
    if not server.lock.acquire(timeout=max(timeout, 0)):
        raise McpError("the Aether MCP server did not answer in time")
    try:
        return server.request(method, params, deadline)
    finally:
        server.lock.release()


def list_tools(command: list[str], timeout: float = 30.0) -> list[dict]:
    """The tools that the server lists, with their names, descriptions and
    input schemas."""
    reply = _request(command, "tools/list", {}, timeout)
    if "error" in reply:
        raise McpError("the Aether MCP server did not list its tools")
    tools = reply["result"].get("tools")
    if not isinstance(tools, list):
        raise McpError("invalid tool list from the Aether MCP server")
    return [tool for tool in tools if isinstance(tool, dict) and isinstance(tool.get("name"), str)]


def call_tool(
    command: list[str],
    tool: str,
    arguments: dict[str, Any],
    timeout: float = 60.0,
) -> tuple[bool, str]:
    """Runs ``tool`` and returns ``(is_error, text)``."""
    reply = _request(command, "tools/call", {"name": tool, "arguments": arguments}, timeout)
    if "error" in reply:
        message = reply["error"].get("message") or "unknown error"
        return True, str(message)
    result = reply["result"]
    content = result.get("content", [])
    if not isinstance(content, list):
        raise McpError("invalid tool reply from the Aether MCP server")
    text = "\n".join(
        str(part.get("text", ""))
        for part in content
        if isinstance(part, dict) and part.get("type") == "text"
    )
    return bool(result.get("isError")), text


def _plugin_version() -> str:
    for line in (_PLUGIN / "plugin.yaml").read_text(encoding="utf-8").splitlines():
        if line.startswith("version:"):
            return line.partition(":")[2].strip()
    return "unknown"
