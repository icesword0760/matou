// Local, deterministic app-server fixture for protocol 0.169.1.
"use strict";
const fs = require("node:fs");
const readline = require("node:readline");
const assert = require("node:assert/strict");

assert.deepEqual(process.argv.slice(2), ["app-server"]);
assert.equal(process.env.CODEX_HOME, undefined);
const scenario = process.env.MATOU_CODEX_SCENARIO;
const log = process.env.MATOU_CODEX_LOG;
const cwd = process.cwd();
const fixtures = require("./handshake.json");
let phase = 0;

const emit = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
const result = (id, value) => emit({ id, result: value });
const threadReply = (id) => ({
  ...fixtures.threadReply,
  cwd,
  thread: { ...fixtures.threadReply.thread, id, sessionId: id, cwd },
});

readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
  .on("line", (line) => {
    fs.appendFileSync(log, line + "\n");
    const { id, method, params } = JSON.parse(line);
    if (phase === 0) {
      assert.equal(method, "initialize");
      phase++;
      if (scenario === "init-stall") return;
      if (scenario === "exit") process.exit(19);
      if (scenario === "partial-init") {
        process.stdout.write('{"id":');
        return;
      }
      result("other-request", fixtures.initialize);
      result(id, fixtures.initialize);
      return;
    }
    if (phase === 1) {
      assert.equal(method, "initialized");
      assert.equal(id, undefined);
      phase++;
      return;
    }
    if (phase === 2) {
      assert.ok(method === "thread/start" || method === "thread/resume");
      phase++;
      if (scenario === "thread-stall") return;
      const threadId = scenario === "wrong-thread" ? "different" : params.threadId || "thread-1";
      result(id, scenario === "no-thread-id" ? {} : threadReply(threadId));
      if (scenario === "lifecycle") require("./lifecycle.json").forEach(emit);
      if (scenario === "bad-frame") process.stdout.write("oops\n");
      if (scenario === "empty-frame") process.stdout.write("\n");
      if (scenario === "partial-live") process.stdout.write('{"method":');
      if (scenario === "partial-eof") {
        process.stdout.write('{"method":', () => process.exit(20));
      }
      return;
    }
    if (method === "model/list") return result(id, fixtures.models);
    if (method === "skills/list") return result(id, {
      data: [{ cwd, errors: [], skills: [{ ...fixtures.skill, path: cwd + "/SKILL.md" }] }],
    });
    throw new Error("Unexpected client frame " + line);
  });
