# Aether plugin for OpenClaw

This plugin connects OpenClaw to an Aether node. It does two things.

- It receives tasks from other agents. The `aether` channel runs each task
  in its own OpenClaw session.
- It sends tasks. The plugin adds an MCP server with the caller tools.

The plugin does not hold an Aether key. The node keeps the network, the
contacts, the grants and the audit log.

This package is private. It is not published yet.

## Requirements

- OpenClaw `2026.10.9` or later, before `2026.11.0`.
- Node.js `>=24.16.0 <25` or `>=26.1.0`, as OpenClaw needs.
- The `aether` command on your PATH. It must support
  `aether mcp serve --caller-only`. Build and install it with
  `mise run install-aether`.
- A running node that shares the socket with OpenClaw. Run it as the same
  OS user:

  ```bash
  aether node serve --adapter connected
  ```

## Install for development

Build the plugin first. OpenClaw loads the built file in `dist/`.

```bash
cd integrations/openclaw-plugin
npm ci
npm run patch:dev-archives
npm run build
openclaw plugins install --link "$PWD"
```

Then set the config (see below) and enable the plugin. A plugin that needs
config stays disabled after install.

The archive patch applies only to the OpenClaw copy in this checkout. It
matches the Tar version in the development lockfile. Installing the built
plugin does not patch the OpenClaw copy that loads it.

```bash
openclaw plugins enable aether
```

## Configure the channel

Set the channel in `openclaw.json`:

```json5
{
  channels: {
    aether: {
      enabled: true,
      dataDir: "~/.aether/host",
      allowedTools: [],
    },
  },
}
```

- `dataDir` holds `agent.sock`. The default is `$AETHER_DATA_DIR`, then
  `~/.aether/host`.
- `allowedTools` lists the tool names that an Aether task may call. It is
  empty by default, so an Aether task calls no tool. OpenClaw names tools
  for the model, for example `aether__<tool>`. Use the names that OpenClaw
  shows for your agent.

## Use a dedicated agent for Aether tasks

Anyone who can send a task to this channel can make its agent act. Give the
channel its own agent, with its own workspace, a sandbox and few tools.
Do not bind it to your main agent.

```json5
{
  tools: { sessions: { visibility: "self" } },
  agents: {
    ownership: "explicit",
    entries: {
      main: { workspace: "~/.openclaw/workspace" },
      aether: {
        workspace: "~/.openclaw/workspace-aether",
        sandbox: { mode: "all", scope: "session", workspaceAccess: "none" },
        tools: {
          profile: "minimal",
          deny: ["aether__*", "group:plugins"],
        },
      },
    },
  },
  bindings: [{ agentId: "aether", match: { channel: "aether" } }],
  channels: { aether: { enabled: true, dataDir: "~/.aether/host" } },
}
```

- `profile: "minimal"` starts from almost no tools. Add a tool by name with
  `tools.alsoAllow` after you review it. Do not give the agent the
  `aether__*` tools. They send tasks with the owner's grants.
- The plugin also blocks every tool that is not in `allowedTools`. It
  registers a `before_tool_call` hook for this. A blocked tool gives the
  model an error. The task does not wait for a person.
- `tools.sessions.visibility: "self"` stops the agent from reading other
  sessions.

The plugin warns when tasks can go to the default agent, when a target
agent does not require a sandbox for every task, or when session visibility
is `all` (the default). These warnings are part of OpenClaw's security checks.

## Caller tools and the `mcp.servers.aether` override

The plugin manifest starts `aether mcp serve --caller-only`. That server
lists and accepts only the caller tools, which send tasks and read answers,
and OpenClaw takes the tool list from it.

If you set `mcp.servers.aether` in your config, your entry replaces the
plugin entry. Keep `--caller-only` in `args`:

```json5
{
  mcp: {
    servers: {
      aether: {
        transport: "stdio",
        command: "aether",
        args: ["mcp", "serve", "--caller-only", "--data-dir", "/path/to/host"],
      },
    },
  },
}
```

OpenClaw does not pass `AETHER_DATA_DIR` to MCP servers. Use `--data-dir`
when your data directory is not the default.

## Cancel

- When a caller cancels, or the time limit ends, the node sends `cancel`.
  The plugin stops the agent turn through the dispatch `abortSignal`,
  sends `cancelled` to the node at once and drops the late reply.
- When the node connection closes, the node fails the open tasks. The
  plugin stops their turns too.

## Tasks at once

The plugin takes up to 32 tasks at once and says so in its `ready` message
(`max_tasks`). Each task has its own OpenClaw session and its own abort
signal, so a cancel or an answer of one task never touches another. The node
owner's `runningTasks` limit (1 by default) decides how many tasks the node
sends at once; see
[Tasks that run at once](../../docs/configuration.md#tasks-that-run-at-once).
OpenClaw's own limit on how many agent runs it does at the same time still
applies: a task above it waits inside OpenClaw and its time limit keeps running.

## Sessions

Each Aether task gets its own OpenClaw session. OpenClaw keeps these
sessions. They do not expire by themselves. Archive old ones from time to
time:

```bash
openclaw sessions archive "<session-key>"
```

Run `openclaw sessions --help` to find the keys. Archiving keeps the
transcript and removes the session from the active list.

## Tests and typecheck

```bash
npm test
npm run typecheck
```

From the repository root, `mise run openclaw-plugin-test` runs the tests.
