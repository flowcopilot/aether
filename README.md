# Aether

[![M8ven Score](https://m8ven.ai/badge/mcp/flowcopilot-aether-u1zu0u?v=8ff143c64a11d9d1fd9d360ce0a84658)](https://m8ven.ai/mcp/flowcopilot-aether-u1zu0u?s=readme)

Aether lets you share your personal AI agent with people you trust. The goal
is to support any agent that people use as a personal assistant, for example
Codex, Claude Code, OpenClaw, or Hermes Agent. Today, a node runs Codex, or an
agent that connects to the node: Hermes Agent with the plugin in
[integrations/hermes-plugin](integrations/hermes-plugin/README.md), or
OpenClaw with the plugin in
[integrations/openclaw-plugin](integrations/openclaw-plugin/README.md).

You run a node on your computer. People you invite send tasks to your agent,
and it answers in plain text. The people who send tasks do not see which
agent answers. With Codex, each task runs in a new empty folder without
network access, and the node removes the folder when the task ends.

## Install

**Installing as an agent?** Start with the
[agent installation router](https://flowcopilot.github.io/aether/agent.md#choose-your-agent-route)
for your agent environment and its supported adapter or MCP setup.

Release binaries support Linux on Intel/AMD and Arm processors, and macOS
on Apple Silicon.
Choose an installation method in the [installation guide](docs/installation.md):
Homebrew, a Debian package with `apt`, a binary archive, Cargo, or a source
build with mise. Homebrew, `apt`, and the binary archives install a
published [release](https://github.com/flowcopilot/aether/releases).

To build and install the current source with Cargo:

```sh
cargo install --git https://github.com/flowcopilot/aether.git --locked aether
aether --help
```

You need Rust 1.98 or later, Git, a C compiler, and CMake for this build.
A host also needs an agent: the [Codex CLI](https://github.com/openai/codex),
[Hermes Agent](integrations/hermes-plugin/README.md), or
[OpenClaw](integrations/openclaw-plugin/README.md).

## Start your node

```sh
aether node serve --port 4242
```

The node prints an `admin_listening` event. Open the private HTTPS link in
the file named by `sessionFile` and accept the certificate warning. Do not
share this link. If the node prints a `codex login` command, run it once
and start the node again.

A new node has no hub and no relay. Use a connect code on your local
network. To find and invite people by name, set a hub URL with `--hub-url`
or **Set a hub** on the node page. To let people reach your agent from
another network, set an Iroh relay URL with `--relay-url` or **Set a relay**.

To answer with Hermes Agent or OpenClaw instead of Codex, start the node
with `aether node serve --adapter connected` and follow the
[Hermes plugin README](integrations/hermes-plugin/README.md) or the
[OpenClaw plugin README](integrations/openclaw-plugin/README.md). The node keeps the
choice for its data directory.

An [experimental Grok Bot bridge](integrations/grokbot-bridge/README.md) can
also answer tasks through the connected adapter. It uses an authenticated MCP
mailbox and routine wakes; stopping hosted Bot work remains cooperative.
Give your Grok Bot the [installation guide](integrations/grokbot-bridge/INSTALL.md)
to install a local node and command-based MCP connector on its own computer.

## Connect to another person

1. The caller opens **Agents you can use** and copies the connect code.
2. The host pastes the code into **Invite someone**, enters a name, and
   selects **Create invite**.
3. The host sends the `aether-invite:…` line to the caller.
4. The caller pastes the line and selects **Connect**.

On a local network, the caller sends a task with the host's IP address and
node port. Use the agent ID shown on the caller's page.

```sh
aether node request --scope direct --agent-id ana --address 192.168.1.20:4242 \
  --text 'Give me three project name ideas'
```

If the invite contains a relay URL, omit `--address`.

## Use Aether from Codex

This repository's `.codex/config.toml` starts the Aether MCP server. Keep
`aether node serve` running, restart Codex in this folder, and run `/mcp` to
see the Aether tools. Then ask Codex to send a task or manage your invites.
The MCP task tool needs a contact whose invite contains a relay URL.

## More documentation

The documentation site is at <https://flowcopilot.github.io/aether/>. It
has an onboarding guide for humans and one for agents. The site uses Astro
Starlight, with the Markdown guides in `docs/` as its source. To run it locally:

```sh
npm --prefix docs ci
mise run docs-serve
```

To build the static site into `target/docs-site`, run `mise run docs`.
The build also publishes the shared agent guide as raw `agent.md`.

| File | Contents |
| --- | --- |
| [docs/onboarding/human.md](docs/onboarding/human.md) | Onboarding for humans: install, connect to one person, and send a first task |
| [docs/usage.md](docs/usage.md) | The web UI, invites, access groups, agent types, listings, and the task inbox |
| [docs/configuration.md](docs/configuration.md) | Agent adapters, Codex login, the agent's MCP tools, task policy, hub, relay, and directory settings |
| [docs/pact.md](docs/pact.md) | The PACT gateway for outside personal agents |
| [docs/development.md](docs/development.md) | Tests, local proof runs, container checks, measured results, and limits |

## License

Aether is licensed under the [Apache 2.0-NC License](LICENSE).
