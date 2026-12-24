import assert from "node:assert/strict";
import { test } from "node:test";
import {
  LINE_HEAD,
  MAX_DISCARDED_LINE,
  MAX_LINE,
  MAX_TASKS,
  PAYLOAD_TOO_LARGE,
  PROTOCOL,
  RECONNECT_MS,
  SOCKET_FILE,
  defaultDataDir,
  frameTask,
  parseNodeLine,
} from "../src/protocol.ts";
import { contract } from "./fake-node.ts";

test("the constants are the contract", () => {
  assert.equal(PROTOCOL, contract.protocol);
  assert.equal(SOCKET_FILE, contract.socket_file);
  assert.equal(MAX_LINE, contract.max_line_bytes);
  assert.equal(MAX_DISCARDED_LINE, contract.max_discarded_line_bytes);
  assert.equal(LINE_HEAD, contract.line_head_bytes);
  assert.deepEqual([PAYLOAD_TOO_LARGE], contract.failed_reasons);
  assert.equal(RECONNECT_MS, contract.reconnect_seconds * 1000);
  // The plugin takes more than the default of one task at once, and says so.
  assert.ok(MAX_TASKS > contract.default_max_tasks);
  assert.deepEqual(contract.messages.optional_fields.ready, ["max_tasks", "max_line_bytes"]);
});

test("the default data dir follows the contract", () => {
  for (const example of contract.data_dir.examples) {
    const env = example.env === null ? {} : { [contract.data_dir.env]: example.env };
    assert.equal(defaultDataDir(env, example.home), example.data_dir, JSON.stringify(example));
  }
});

test("a task is framed as the contract shows", () => {
  for (const example of contract.frame.examples) {
    assert.equal(frameTask(example.instructions, example.text), example.framed);
  }
});

test("skips a task whose instructions or text is not a string", () => {
  for (const payload of [{ id: "t1", text: "hello" }, { id: "t1", instructions: "hello", text: 1 }]) {
    assert.equal(parseNodeLine(JSON.stringify({ type: "task", ...payload })), undefined);
  }
});
