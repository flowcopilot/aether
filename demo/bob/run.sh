#!/bin/sh
# Bob: the Aether node with the connected adapter, and the OpenClaw gateway
# with the aether plugin. The admin page stays on loopback.
#
# By default the model is the mock at $MOCK_MODEL_URL. With
# OPENROUTER_API_KEY and DEMO_MODEL set, an OpenRouter model answers.
set -eu
. /opt/demo/node.sh

data_dir=/home/node/.aether/host
logs=/home/node/.openclaw/logs/demo
mkdir -p "$logs"

if [ -n "${OPENROUTER_API_KEY:-}" ] && [ -n "${DEMO_MODEL:-}" ]; then
  openclaw config set models.mode merge >"$logs/config.log" 2>&1
  openclaw config set agents.defaults.model.primary "openrouter/$DEMO_MODEL" \
    >>"$logs/config.log" 2>&1
else
  openclaw config set models.providers.mock.baseUrl "$MOCK_MODEL_URL" >"$logs/config.log" 2>&1
fi

# The node page stays on the container loopback.
start_node "$data_dir" 8442 bob "$logs/node.log"

# The OpenClaw Control UI, served by the gateway on 127.0.0.1:18789.
# `openclaw dashboard --no-open` prints the URL with a sign-in token.

# The plugin connects to agent.sock and tries again every 2 seconds, so the
# gateway may start before the node has made the socket.
exec openclaw gateway run
