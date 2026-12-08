"""The ``aether`` toolset: one Hermes tool for each tool that
``aether mcp serve --caller-only`` lists."""

from __future__ import annotations

import json
import logging
import os
import re
import shutil
from contextvars import ContextVar
from functools import partial
from pathlib import Path
from typing import Any, Optional

from .mcp_client import McpError, call_tool, list_tools

logger = logging.getLogger(__name__)

_MCP_NAME = re.compile(r"\baether\.([a-z_]+)\.([a-z_]+)\b")
inbound_aether: ContextVar[bool] = ContextVar("aether_inbound_task", default=False)


def _is_inbound() -> bool:
    if inbound_aether.get():
        return True
    try:
        from gateway.session_context import get_session_env
    except ImportError:
        # Older gateways bind the platform in the environment. The adapter's
        # context marker above also identifies turns on those versions.
        return os.environ.get("HERMES_SESSION_PLATFORM") == "aether"
    return get_session_env("HERMES_SESSION_PLATFORM") == "aether"


def hermes_name(mcp_name: str) -> str:
    """``aether.task.send`` is ``aether_task_send``: Hermes tool names have no
    dots."""
    return mcp_name.replace(".", "_")


def _hermes_text(text: str) -> str:
    return _MCP_NAME.sub(lambda match: hermes_name(match.group(0)), text)


def _parameters(schema: Any) -> Any:
    """The MCP input schema as Hermes tool parameters: the tool names in the
    descriptions are the Hermes names, and an optional field has its plain
    type instead of ``[type, "null"]``."""
    if isinstance(schema, str):
        return _hermes_text(schema)
    if isinstance(schema, list):
        return [_parameters(item) for item in schema]
    if not isinstance(schema, dict):
        return schema
    result = {}
    for key, value in schema.items():
        if key in ("$schema", "format"):
            continue
        if key == "type" and isinstance(value, list):
            types = [kind for kind in value if kind != "null"]
            value = types[0] if len(types) == 1 else types
        result[key] = _parameters(value)
    return result


def _handler(settings, mcp_tool: str, args: dict, **_: Any) -> str:
    if _is_inbound():
        return json.dumps({"error": "Caller tools are not allowed in Aether tasks."})
    try:
        is_error, text = call_tool(settings.command(), mcp_tool, args or {})
    except McpError as error:
        return json.dumps({"error": str(error)})
    return json.dumps({"error": text}) if is_error else text


def register_tools(ctx, settings) -> None:
    try:
        tools = list_tools(settings.command())
    except McpError as error:
        logger.warning("Aether: no send tools, because %s", error)
        return
    for tool in tools:
        name = hermes_name(tool["name"])
        description = _hermes_text(str(tool.get("description") or ""))
        parameters = _parameters(tool.get("inputSchema") or {"type": "object", "properties": {}})
        ctx.register_tool(
            name=name,
            toolset="aether",
            schema={"name": name, "description": description, "parameters": parameters},
            handler=partial(_handler, settings, tool["name"]),
            description=description,
            check_fn=lambda: not _is_inbound() and settings.tools_available(),
        )


class Settings:
    """The plugin settings: the node data directory and the ``aether`` command."""

    def __init__(self, data_dir: Path, aether_bin: str) -> None:
        self.data_dir = Path(data_dir).expanduser()
        self.aether_bin = aether_bin
        self._found: Optional[str] = None

    def command(self) -> list[str]:
        """The MCP server that lists and accepts only the caller tools."""
        return [self.aether_bin, "mcp", "serve", "--caller-only", "--data-dir", str(self.data_dir)]

    def tools_available(self) -> bool:
        if self._found is None or not os.access(self._found, os.X_OK):
            self._found = shutil.which(self.aether_bin)
        return self._found is not None and self.data_dir.is_dir()
