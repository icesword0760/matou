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
const approvals = require("./approvals.json");
const questions = require("./questions.json");
let phase = 0;

const emit = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
const result = (id, value) => emit({ id, result: value });
const note = (method, params) => emit({ method, params });
const turn = (method, id, status) => note(method, {
  threadId: "thread-1", turn: { id, items: [], status },
});
const resolved = (id) => note("serverRequest/resolved", { threadId: "thread-1", requestId: id });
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
      if (scenario === "approvals") {
        turn("turn/started", "turn-1", "inProgress");
        [approvals.hook, approvals.command, approvals.command, approvals.patch, approvals.permissions].forEach(emit);
      }
      if (scenario === "permission-grant") emit(approvals.permissions);
      if (scenario === "worker-approval") emit(approvals.command);
      if (scenario === "broken-stdin") {
        fs.closeSync(0);
        emit(approvals.command);
        setInterval(() => {}, 60000);
      }
      if (scenario === "questions") {
        [approvals.command, questions.native, questions.form, questions.unknown, { ...questions.form, id: 53 }].forEach(emit);
      }
      if (scenario === "worker-form") emit(questions.form);
      if (scenario === "lifecycle") require("./lifecycle.json").forEach(emit);
      if (scenario === "bad-frame") process.stdout.write("oops\n");
      if (scenario === "empty-frame") process.stdout.write("\n");
      if (scenario === "partial-live") process.stdout.write('{"method":');
      if (scenario === "partial-eof") {
        process.stdout.write('{"method":', () => process.exit(20));
      }
      return;
    }
    if (scenario === "approvals" && method === undefined) {
      if (id === 41) return; // No provider confirmation until the next request is answered.
      if (id === "41") {
        emit(approvals.command); // Duplicate while delivery is pending.
        emit(approvals.completed);
        resolved("41");
        return;
      }
      if (id === -9) {
        resolved(-9);
        turn("turn/completed", "turn-1", "completed");
        emit({ ...approvals.command, id: 88 });
        emit({ ...approvals.command, id: 88 });
        return;
      }
      if (id === 88) {
        assert.ok(JSON.parse(line).error);
        turn("turn/started", "next", "inProgress");
        return;
      }
    }
    if (method === undefined && (scenario === "worker-approval" || scenario === "permission-grant")) {
      resolved(id);
      return;
    }
    if (method === undefined && (scenario === "questions" || scenario === "worker-form")) {
      if (id === 52) {
        assert.equal(JSON.parse(line).error.code, -32601);
        emit(questions.plain);
      } else {
        resolved(id);
      }
      return;
    }
    if (method === "model/list") return result(id, fixtures.models);
    if (method === "skills/list") return result(id, {
      data: [{ cwd, errors: [], skills: [{ ...fixtures.skill, path: cwd + "/SKILL.md" }] }],
    });
    throw new Error("Unexpected client frame " + line);
  });
