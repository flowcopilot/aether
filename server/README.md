# Aether hub

The hub matches people by name and lists service agents. A node claims a
name such as `ana#0042`, invites another name, and the two nodes swap the
signed invite line through the hub. A service agent can put a public listing
on the hub; people find it by search and ask it for access. The hub carries
no task traffic, no task text, no messages and no mailbox: after the match,
the nodes talk over Iroh.

New nodes do not use a hub or relay. For invites by name, set this hub's
URL on both node pages with **Set a hub**, or start the nodes with
`--hub-url <url>`. Without a hub, use a connect code. For callers on other
networks, set a separate Iroh relay URL on the host with **Set a relay**
or `--relay-url <url>`.

The wire protocol is in [PROTOCOL.md](PROTOCOL.md). The server is a small
Elixir app: Plug and Bandit for HTTP, Ecto with SQLite for storage. It runs its
database migrations when it starts.

## Run locally

Erlang and Elixir come from the repository's `mise.toml`.

```sh
cd server
mix deps.get
mix run --no-halt
curl http://localhost:4000/healthz
```

Open <http://localhost:4000/> for the landing page. It shows the listed
service agents, whether they are online and their owners, and only a count
of people. The page is `priv/static/index.html`; the router reads it when
it compiles.

## Environment

| Variable | Default | Meaning |
| --- | --- | --- |
| `PORT` | `4000` | HTTP port |
| `DATABASE_PATH` | `aether_hub.db` in dev; required in prod (`/data/aether_hub.db` in the image) | SQLite file |
| `TRUSTED_PROXIES` | empty | CIDR ranges of the proxies in front of the hub, comma-separated. Required behind a proxy. A bad value stops the boot. |
| `NEW_ACCOUNTS_PER_IP_HOUR` | `20` | New accounts from one client address in one hour; `0` turns this limit off |

The other limits are fixed; [PROTOCOL.md](PROTOCOL.md) lists them.

## Search and SQLite

The search on listings uses the SQLite FTS5 module. `exqlite` (pinned in
`mix.lock`) builds its own SQLite with FTS5. Do not set
`EXQLITE_USE_SYSTEM`: a system SQLite can be without FTS5, and then the
listings migration fails at boot. A test checks the compile option.

## Database connections

The hub opens its SQLite file (WAL mode) through two pools:

- `AetherHub.Repo` is the writer: one connection, `BEGIN IMMEDIATE`. Every
  write, and every read that a write depends on, runs here, so a read that
  decides a write sees no other write between the two. The migrations run
  here.
- `AetherHub.ReadRepo` is a pool of 4 read-only connections with deferred
  transactions. It serves the reads that decide nothing about a write: the
  invite list (`Invites.list`, one consistent snapshot) and the version that
  a long poll compares (`Versions.current`). It takes no write lock, so
  reads and the writer do not wait for each other. It starts after the
  migrations, because a read-only connection cannot create the file.

A read that starts after a commit returned sees that commit, so a long poll
that a write woke reads the new state. A long poll holds no connection while
it waits.

The sweeper removes expired invites in transactions of at most 500 rows, so
a large backlog stays under the limit of SQLite on the variables of one
statement and does not hold the writer for long.

## Behind a proxy

A hub behind a proxy must have `TRUSTED_PROXIES` before the deploy. Without
it, every client has the address of the proxy. Then the `search_ip` and
`new_account_ip` limits count all clients as one address, and they limit
the whole hub. `NEW_ACCOUNTS_PER_IP_HOUR=0` does not make this safe: it
turns off only the new-account limit.

Set `TRUSTED_PROXIES` to the IP addresses or CIDR ranges of the proxies
that forward requests to the hub. Use the smallest ranges that cover those
proxies. Do not include client addresses or other hosts that can bypass
the proxies.

Configure each proxy to append the connecting IP to `X-Forwarded-For`.
Do not let clients supply trusted forwarding headers. If you have more
than one proxy, include a proxy in `TRUSTED_PROXIES` only if you control it
or trust it to set the header correctly. The hub reads that header from
right to left and uses the first address that is not a trusted proxy.

## Before an upgrade

Back up the database before an upgrade. The hub runs its migrations at boot
(`lib/aether_hub/application.ex`), and the database uses WAL mode
(`config/runtime.exs`), so committed data can stay in `aether_hub.db-wal`.
The runtime image has no `sqlite3` tool. Make a backup of the files:

1. Stop the hub container.
2. Copy `/data/aether_hub.db` and, when they exist,
   `/data/aether_hub.db-wal` and `/data/aether_hub.db-shm` to a backup
   folder. Do not copy the files while the hub runs.
3. Deploy the new image.

To roll back:

1. Stop the new hub.
2. Restore the copied files. Delete a `-wal` or `-shm` file that the new hub
   made when the copy had none.
3. Deploy the previous hub image tag. Do not start the new image on the
   restored database. It applies the migrations again at boot.

## Tests

```sh
mise run server-test   # or: cd server && mix test
```

`mise run server-precommit` (or `mix precommit`) also checks the lockfile,
security advisories, formatting, and compiler warnings. The pre-push hook runs
it when a push changes the hub. It needs network access.

The tests use a temporary database file, which they delete at the end.

## Docker

```sh
docker build -t aether-hub:local server/
docker run -p 4000:4000 -v aether-hub-data:/data aether-hub:local
```

The image runs as a non-root user and keeps the database at
`/data/aether_hub.db`. Mount a volume on `/data` to keep it.
