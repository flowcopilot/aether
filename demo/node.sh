# The Aether node of a demo container. run.sh sources it.

# start_node <data dir> <admin port> <invite name> <log file>: the node with
# the connected adapter, in the background. The admin page stays on loopback.
start_node() {
  aether node serve --adapter connected --data-dir "$1" --port 4242 \
    --admin-port "$2" --hub-url "${AETHER_HUB_URL:-off}" --invite-name "$3" \
    >"$4" 2>&1 &
}
