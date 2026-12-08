import net from 'node:net';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { chmodSync, lstatSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';
import { contract } from './node-link.mjs';
import { MAX_REQUEST_BYTES, OPERATIONS, forwardOperations, publicError } from './server.mjs';

// One bridge owns the local node: it holds `runtime.lock`, runs the node and
// its mailbox, and serves the executor tools on `bridge.sock`. A client can
// open more than one command connector; every later bridge forwards its tool
// calls to the owner instead of starting a second node.

export const UNAVAILABLE = 'Bridge is not connected to its node runtime yet; retry shortly';
const LEGACY_OWNER = 'owner.json';
const OWNER_FILE = /^owner-[0-9a-f-]{36}\.json$/;
// Older versions made an empty lock directory before writing the owner. Allow
// a short time for that record to appear before removing an empty directory.
const OWNERLESS_MS = 2000;
const MAX_REPLY_BYTES = contract.max_line_bytes + 4096;

export function alive(pid) {
  try { process.kill(pid, 0); return true; }
  catch (error) { return error.code === 'EPERM'; }
}

function readOwner(lock) {
  try {
    const name = readdirSync(lock).find(file => OWNER_FILE.test(file) || file === LEGACY_OWNER);
    if (!name) return undefined;
    const file = path.join(lock, name);
    const owner = JSON.parse(readFileSync(file, 'utf8'));
    if (!Number.isInteger(owner?.pid) || owner.pid <= 0) throw new Error('Invalid runtime lock owner');
    return { pid: owner.pid, node: owner.node, file };
  } catch (error) {
    if (error.code === 'ENOENT') return undefined;
    throw error;
  }
}

function writeOwner(file, owner) {
  // Rename so a reader never sees a half-written file.
  const temp = `${file}.tmp`;
  try {
    writeFileSync(temp, JSON.stringify(owner), { mode: 0o600 });
    renameSync(temp, file);
  } finally { rmSync(temp, { force: true }); }
}

// Whether `pid` is still the node a stopped bridge started. On Linux its
// command line must name `serve` and this data directory, so a reused pid is
// never signalled. Elsewhere a live pid is reported as unknown.
function orphanNode(pid, dataDir) {
  if (!Number.isInteger(pid) || pid <= 0 || !alive(pid)) return false;
  try {
    const args = readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0');
    return args.includes('serve') && args.includes(dataDir) ? true : false;
  } catch { return undefined; }
}

function abandoned(lock) {
  try { return Date.now() - statSync(lock).mtimeMs > OWNERLESS_MS; }
  catch { return false; }
}

async function stopOrphanNode(pid, dataDir) {
  const orphan = orphanNode(pid, dataDir);
  if (orphan === false) return;
  if (orphan === undefined) {
    throw new Error(`Aether node process ${pid} from a stopped bridge may still be running; stop it, then restart the connector`);
  }
  const kill = name => { try { process.kill(pid, name); } catch {} };
  kill('SIGTERM');
  for (let waited = 0; alive(pid); waited += 100) {
    if (waited === 5000) kill('SIGKILL');
    if (waited > 10_000) throw new Error(`Aether node process ${pid} from a stopped bridge did not stop; stop it, then restart the connector`);
    await sleep(100);
  }
}

async function takeOver(lock, stale, dataDir) {
  if (stale) {
    await stopOrphanNode(stale.node, dataDir);
    // Only the observed record can be removed. A new owner's record has a
    // different name, so a delayed contender cannot remove its directory.
    rmSync(stale.file, { force: true });
  }
  try { rmdirSync(lock); return true; }
  catch (error) {
    if (!['ENOENT', 'ENOTEMPTY', 'EEXIST'].includes(error.code)) throw error;
    return error.code === 'ENOENT';
  }
}

function privateDirectory(directory) {
  const stat = lstatSync(directory);
  if (!stat.isDirectory() || stat.uid !== process.geteuid() || (stat.mode & 0o077) !== 0) {
    throw new Error('The bridge state directory must be owned by this user with mode 0700');
  }
}

function publishOwner(lock) {
  const stage = mkdtempSync(`${lock}.`);
  const name = `owner-${randomUUID()}.json`;
  try {
    writeOwner(path.join(stage, name), { pid: process.pid });
    // POSIX rename can replace an empty directory, never a live nonempty one.
    renameSync(stage, lock);
    return path.join(lock, name);
  } catch (error) {
    if (!['EEXIST', 'ENOTEMPTY'].includes(error.code)) throw error;
    return undefined;
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

/**
 * Becomes the node owner or a proxy to the bridge that already is.
 * Owner: `{ role: 'owner', serve, stopServing, recordNode, release }`.
 * Proxy: `{ role: 'proxy', executor }`; `executor.closed` settles when the owner goes away.
 */
export async function acquireRuntime({ stateDir, dataDir, waitMs = 10_000, signal }) {
  privateDirectory(stateDir);
  const lock = path.join(stateDir, 'runtime.lock');
  const socketPath = path.join(stateDir, 'bridge.sock');
  const deadline = Date.now() + waitMs;
  for (;;) {
    signal?.throwIfAborted();
    const owner = readOwner(lock);
    const stale = owner ? !alive(owner.pid) : abandoned(lock);
    if (stale && await takeOver(lock, owner, dataDir)) continue;
    if (!owner && !stale && !exists(lock)) {
      const file = publishOwner(lock);
      if (file) return ownerLease(lock, file, socketPath);
      continue;
    }
    if (owner && !stale) {
      const executor = await connectExecutor(socketPath).catch(() => undefined);
      if (executor) return { role: 'proxy', executor };
    }
    if (Date.now() >= deadline) {
      throw new Error(owner && !stale
        ? `Bridge process ${owner.pid} holds grokbot-bridge/runtime.lock but does not answer; stop it and its Aether node, then restart the connector`
        : 'Node runtime is locked by a bridge that did not record its process; stop any prior bridge and node before removing grokbot-bridge/runtime.lock');
    }
    // The owner may still be starting: it makes the lock before its socket.
    await sleep(250, undefined, signal ? { signal } : undefined);
  }
}

function exists(lock) {
  try { statSync(lock); return true; }
  catch (error) {
    if (error.code === 'ENOENT') return false;
    throw error;
  }
}

function ownerLease(lock, file, socketPath) {
  let released = false;
  let stopping = false;
  let closed = false;
  let server;
  let opening;
  let closing = false;
  const finishRelease = () => {
    if (!released || opening || closing || closed) return;
    closed = true;
    // The socket goes before the lock: a new owner listens only after taking the lock.
    rmSync(socketPath, { force: true });
    rmSync(file, { force: true });
    try { rmdirSync(lock); }
    catch (error) { if (error.code !== 'ENOENT') throw error; }
  };
  const lease = {
    role: 'owner',
    recordNode(pid) { if (!released) writeOwner(file, { pid: process.pid, node: pid }); },
    async serve(executor, onClients) {
      if (stopping) return;
      opening = serveExecutor(socketPath, executor, onClients);
      try { server = await opening; }
      finally {
        opening = undefined;
        if (stopping) lease.stopServing();
        finishRelease();
      }
    },
    stopServing() {
      stopping = true;
      if (server) {
        const closing = server;
        server = undefined;
        closeServer(closing);
      }
    },
    release() {
      if (released) return;
      released = true;
      lease.stopServing();
      finishRelease();
    },
  };
  const closeServer = server => {
    closing = true;
    server.close(() => {
      closing = false;
      finishRelease();
    });
  };
  return lease;
}

function lines(socket, maxBytes, receive) {
  let parts = [];
  let size = 0;
  socket.on('data', chunk => {
    let start = 0;
    while (start < chunk.length) {
      const end = chunk.indexOf(10, start);
      const part = chunk.subarray(start, end === -1 ? chunk.length : end);
      size += part.length;
      if (size >= maxBytes) { socket.destroy(); return; }
      parts.push(part);
      if (end === -1) return;
      let message;
      try { message = JSON.parse(Buffer.concat(parts, size).toString('utf8')); }
      catch { socket.destroy(); return; }
      parts = [];
      size = 0;
      start = end + 1;
      receive(message);
    }
  });
  socket.on('error', () => {});
}

async function answer(executor, request) {
  const id = request?.id;
  const method = request?.method;
  if (!Object.hasOwn(OPERATIONS, method)) return { id, error: 'Unknown bridge request' };
  const params = request.params ?? {};
  try { return { id, result: await executor[method](...OPERATIONS[method].map(name => params[name])) }; }
  catch (error) { return { id, error: publicError(error) }; }
}

export async function serveExecutor(socketPath, executor, onClients = () => {}) {
  privateDirectory(path.dirname(socketPath));
  rmSync(socketPath, { force: true });
  const clients = new Set();
  const server = net.createServer(socket => {
    clients.add(socket);
    onClients(clients.size);
    lines(socket, MAX_REQUEST_BYTES, request => {
      void answer(executor, request).then(reply => {
        if (socket.destroyed) return;
        const line = JSON.stringify(reply) + '\n';
        socket.write(Buffer.byteLength(line) <= MAX_REPLY_BYTES ? line :
          JSON.stringify({ id: reply.id, error: 'Bridge reply is too large' }) + '\n');
      }).catch(() => socket.destroy());
    });
    socket.on('close', () => { clients.delete(socket); onClients(clients.size); });
  });
  try {
    await new Promise((resolve, reject) => {
      server.once('listening', resolve);
      server.once('error', reject);
      server.listen(socketPath);
    });
    // The private parent already prevents other users from connecting.
    chmodSync(socketPath, 0o600);
  } catch (error) {
    await new Promise(resolve => server.close(resolve));
    throw error;
  }
  const close = server.close.bind(server);
  server.close = callback => {
    for (const socket of clients) socket.destroy();
    return close(callback);
  };
  return server;
}

export function connectExecutor(socketPath) {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection(socketPath);
    socket.once('error', reject);
    socket.once('connect', () => { socket.off('error', reject); resolve(remoteExecutor(socket)); });
  });
}

function remoteExecutor(socket) {
  const waiting = new Map();
  let next = 0;
  let closed;
  const done = new Promise(resolve => { closed = resolve; });
  lines(socket, MAX_REPLY_BYTES, reply => {
    const call = waiting.get(reply?.id);
    if (!call) return;
    waiting.delete(reply.id);
    if (typeof reply.error === 'string') call.reject(new Error(reply.error));
    else call.resolve(reply.result);
  });
  socket.on('close', () => {
    for (const call of waiting.values()) call.reject(new Error(UNAVAILABLE));
    waiting.clear();
    closed();
  });
  const call = (method, params) => new Promise((resolve, reject) => {
    if (socket.destroyed) { reject(new Error(UNAVAILABLE)); return; }
    next += 1;
    const line = JSON.stringify({ id: next, method, params }) + '\n';
    if (Buffer.byteLength(line) > MAX_REQUEST_BYTES) {
      reject(new Error('Bridge request is too large'));
      return;
    }
    waiting.set(next, { resolve, reject });
    socket.write(line);
  });
  const params = (method, args) => OPERATIONS[method].length
    ? Object.fromEntries(OPERATIONS[method].map((name, index) => [name, args[index]]))
    : undefined;
  return {
    ...forwardOperations((method, args) => call(method, params(method, args))),
    closed: done,
    close: () => socket.destroy(),
  };
}
