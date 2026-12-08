"""The ``aether`` gateway platform: each task that the Aether node admits
arrives as a message in its own gateway session, and the reply goes back to
the node as the task result.

The node has already checked the caller's grant, so the platform waives the
gateway allowlist (``trusted_inbound``). The adapter never sends the Hermes
setup (model, tools, MCP servers) to the node: only the reply text.
"""

from __future__ import annotations

import asyncio
import logging
import threading
from concurrent.futures import CancelledError
from pathlib import Path
from typing import Any, Optional

from gateway.config import Platform
from gateway.platforms.base import BasePlatformAdapter, SendResult
try:
    from gateway.platforms.event import MessageEvent, MessageType, ProcessingOutcome
except ImportError:
    from gateway.platforms.base import MessageEvent, MessageType, ProcessingOutcome

from .node import NodeLink, Tasks, Turn, socket_path
from .tools import inbound_aether

logger = logging.getLogger(__name__)

# The sender name of every task: the node does not tell the agent who sent it.
_CALLER = "aether-caller"


class AetherAdapter(BasePlatformAdapter):
    """Inbound Aether tasks over the node's agent socket. A task is its own
    chat, with a different chat ID for each attempt."""

    def __init__(self, config, data_dir: Path, **_kwargs) -> None:
        super().__init__(config=config, platform=Platform("aether"))
        self._socket_path = socket_path(data_dir)
        self._loop: Optional[asyncio.AbstractEventLoop] = None
        self._stop = threading.Event()
        self._runner: Optional[threading.Thread] = None
        self._lifecycle = asyncio.Lock()
        self._tasks = Tasks(send=self._send_to_node, start=self._start_turn, stop=self._stop_turn)
        self._link = NodeLink(self._socket_path, on_message=self._tasks.receive, on_status=self._on_status)

    @property
    def name(self) -> str:
        return "Aether"

    @property
    def authorization_is_upstream(self) -> bool:
        """The node checks each caller's grant before a task gets here."""
        return True

    async def connect(self, **_kwargs) -> bool:
        async with self._lifecycle:
            if self._runner is not None:
                if not self._stop.is_set():
                    return True
                await asyncio.to_thread(self._runner.join)
            self._loop = asyncio.get_running_loop()
            self._stop = threading.Event()
            self._runner = threading.Thread(target=self._link.run, args=(self._stop,), name="aether-node", daemon=True)
            self._runner.start()
            self._mark_connected()
        logger.info("Aether: answering tasks from %s", self._socket_path)
        return True

    async def disconnect(self) -> None:
        async with self._lifecycle:
            self._mark_disconnected()
            self._stop.set()
            self._link.close()
            if self._runner is not None:
                await asyncio.to_thread(self._runner.join)
                self._runner = None
            self._loop = None

    def _on_status(self, connected: bool) -> None:
        if not connected:
            self._tasks.close()

    def _send_to_node(self, message: dict) -> None:
        if not self._link.send(message):
            logger.debug("Aether: the node socket did not accept the reply")

    def _start_turn(self, turn: Turn, text: str) -> MessageEvent:
        if self._loop is None or self._message_handler is None:
            raise RuntimeError("the gateway is not running")
        event = MessageEvent(
            text=text,
            message_type=MessageType.TEXT,
            message_id=turn.id,
            source=self.build_source(
                chat_id=turn.chat_id,
                chat_name="aether",
                chat_type="dm",
                user_id=_CALLER,
                user_name=_CALLER,
            ),
        )
        self._schedule(self._handle_turn(event))
        return event

    async def _handle_turn(self, event: MessageEvent) -> None:
        token = inbound_aether.set(True)
        try:
            await self.handle_message(event)
        except Exception:
            logger.exception("Aether: the gateway could not handle a task")
            await asyncio.to_thread(self._tasks.failed, event.source.chat_id)
        finally:
            inbound_aether.reset(token)

    def _stop_turn(self, event: MessageEvent) -> None:
        if self._loop is not None:
            session_key = self._event_session_key(event)
            self._schedule(self.cancel_session_processing(session_key))

    def _schedule(self, coro) -> None:
        try:
            loop = self._loop
            if loop is None:
                raise RuntimeError("the gateway is not running")
            future = asyncio.run_coroutine_threadsafe(coro, loop)
        except RuntimeError:
            coro.close()
            raise

        def observe(future) -> None:
            try:
                future.result()
            except CancelledError:
                pass
            except Exception:
                logger.exception("Aether: a gateway operation failed")

        future.add_done_callback(observe)

    async def send(
        self,
        chat_id: str,
        content: str,
        reply_to: Optional[str] = None,
        metadata: Optional[dict[str, Any]] = None,
    ) -> SendResult:
        """The final reply (``metadata['notify']``) is the task result; any
        other send is progress."""
        if (metadata or {}).get("notify"):
            await asyncio.to_thread(self._tasks.result, chat_id, content or "")
        else:
            await asyncio.to_thread(self._tasks.progress, chat_id)
        return SendResult(success=True, message_id=chat_id)

    async def send_typing(self, chat_id: str, metadata=None) -> None:
        return None

    async def get_chat_info(self, chat_id: str) -> dict[str, Any]:
        return {"name": "aether", "type": "dm"}

    async def on_processing_complete(self, event: MessageEvent, outcome: ProcessingOutcome) -> None:
        """Answer the node when a turn ends without a final send: a failure, a
        cancel, or a reply that the gateway streamed."""
        chat_id = event.source.chat_id
        if outcome == ProcessingOutcome.FAILURE:
            await asyncio.to_thread(self._tasks.failed, chat_id)
        elif outcome == ProcessingOutcome.CANCELLED:
            await asyncio.to_thread(self._tasks.cancelled, chat_id)
        else:
            streamed = getattr(event, "_streamed_final_response", "")
            await asyncio.to_thread(self._tasks.result, chat_id, streamed if isinstance(streamed, str) else "")
