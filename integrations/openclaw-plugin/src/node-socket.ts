// Stays attached to the node socket: it connects, says ready, hands each node
// message to onMessage, and connects again when the connection closes.
import net from "node:net";
import { setTimeout as sleep } from "node:timers/promises";
import {
  MAX_DISCARDED_LINE,
  MAX_LINE,
  MAX_TASKS,
  PAYLOAD_TOO_LARGE,
  PROTOCOL,
  RECONNECT_MS,
  encode,
  oversizedTaskId,
  parseNodeLine,
} from "./protocol.ts";
import type { AgentMessage, NodeMessage } from "./protocol.ts";

export interface NodeSocketOptions {
  path: string;
  onMessage: (message: NodeMessage) => void;
  onStatus?: (connected: boolean) => void;
  retryMs?: number;
}

export class NodeSocket {
  readonly #path: string;
  readonly #onMessage: (message: NodeMessage) => void;
  readonly #onStatus: (connected: boolean) => void;
  readonly #retryMs: number;
  #socket: net.Socket | undefined;

  constructor(options: NodeSocketOptions) {
    this.#path = options.path;
    this.#onMessage = options.onMessage;
    this.#onStatus = options.onStatus ?? (() => {});
    this.#retryMs = options.retryMs ?? RECONNECT_MS;
  }

  async run(signal: AbortSignal): Promise<void> {
    while (!signal.aborted) {
      await this.#session(signal);
      try {
        await sleep(this.#retryMs, undefined, { signal });
      } catch {}
    }
  }

  send(message: AgentMessage): boolean {
    const socket = this.#socket;
    if (socket === undefined || socket.destroyed) {
      return false;
    }
    const line = encode(message);
    if (Buffer.byteLength(line) > MAX_LINE) {
      if (message.type !== "result") {
        return false;
      }
      const failure = encode({ type: "failed", id: message.id, reason: PAYLOAD_TOO_LARGE });
      if (Buffer.byteLength(failure) > MAX_LINE) {
        return false;
      }
      socket.write(failure);
      return false;
    }
    socket.write(line);
    return true;
  }

  #session(signal: AbortSignal): Promise<void> {
    return new Promise((resolve) => {
      const socket = net.createConnection(this.#path);
      let buffer = Buffer.alloc(0);
      // The line over MAX_LINE that is being dropped.
      let dropped: { id: string; size: number } | undefined;
      const stop = () => socket.destroy();
      signal.addEventListener("abort", stop, { once: true });
      if (signal.aborted) {
        stop();
      }

      socket.on("connect", () => {
        socket.write(
          encode({ type: "ready", protocol: PROTOCOL, max_tasks: MAX_TASKS, max_line_bytes: MAX_LINE }),
        );
        this.#socket = socket;
        this.#onStatus(true);
      });
      socket.on("data", (chunk: Buffer) => {
        buffer = Buffer.concat([buffer, chunk]);
        while (buffer.length > 0) {
          const end = buffer.indexOf(0x0a);
          if (dropped === undefined) {
            if (end !== -1 && end < MAX_LINE) {
              const message = parseNodeLine(buffer.subarray(0, end).toString("utf8"));
              buffer = buffer.subarray(end + 1);
              if (message !== undefined) {
                this.#onMessage(message);
              }
              continue;
            }
            if (end === -1 && buffer.length < MAX_LINE) {
              return;
            }
            const id = oversizedTaskId(buffer);
            if (id === undefined) {
              socket.destroy();
              return;
            }
            dropped = { id, size: 0 };
          }
          const length = end === -1 ? buffer.length : end + 1;
          dropped.size += length;
          buffer = buffer.subarray(length);
          if (dropped.size > MAX_DISCARDED_LINE) {
            socket.destroy();
            return;
          }
          if (end !== -1) {
            const { id } = dropped;
            dropped = undefined;
            this.#onMessage({ type: "too_large", id });
          }
        }
      });
      // An error is always followed by close, so the cleanup runs there.
      socket.on("error", () => {});
      socket.on("close", () => {
        signal.removeEventListener("abort", stop);
        // Sessions run one at a time, so the socket is this one's exactly
        // when it connected.
        if (this.#socket === socket) {
          this.#socket = undefined;
          this.#onStatus(false);
        }
        resolve();
      });
    });
  }
}
