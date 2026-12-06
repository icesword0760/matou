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
let turns = 0;
const nativeTurn = (id, status) => ({ id, items: [], status });
const terminal = {
  type: "commandExecution", id: "background-1", command: "fixture command", commandActions: [],
  cwd, processId: "pty-1", status: "inProgress",
};

const emit = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
const result = (id, value) => emit({ id, result: value });
const note = (method, params) => emit({ method, params });
const turn = (method, id, status) => note(method, {
  threadId: "thread-1", turn: nativeTurn(id, status),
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
      const reply = threadReply(threadId);
      if (scenario === "turns" && method === "thread/resume") {
        reply.thread.turns.push(nativeTurn("old-turn", "completed"));
        turn("turn/started", "old-turn", "inProgress");
        note("item/agentMessage/delta", { threadId, turnId: "old-turn", itemId: "old-item", delta: "stale replay" });
      }
      result(id, scenario === "no-thread-id" ? {} : reply);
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
    if (method === "turn/start") {
      turns++;
      assert.equal(params.threadId, "thread-1");
      const turnId = turns === 1 ? "turn-1" : "turn-2";
      if (scenario === "start-unconfirmed") return;
      if (scenario === "background" && turns === 2) {
        note("item/completed", { threadId: "thread-1", turnId: "turn-1", completedAtMs: 2,
          item: { ...terminal, status: "failed", exitCode: 7 } });
      }
      turn("turn/started", turnId, "inProgress");
      if (scenario === "turns") emit(approvals.command);
      if (scenario === "start-missing-reply-after-end" && turns === 1) {
        turn("turn/completed", turnId, "completed");
        return;
      }
      result(id, { turn: nativeTurn(turnId, "inProgress") });
      if (scenario === "background") {
        if (turns === 1) {
          note("item/started", { threadId: "thread-1", turnId, startedAtMs: 1, item: terminal });
        }
        turn("turn/completed", turnId, "completed");
      }
      return;
    }
    if (method === "turn/steer") {
      assert.equal(params.expectedTurnId, "turn-1");
      if (scenario === "steer-race") {
        turn("turn/completed", "turn-1", "completed");
        emit({ id, error: { code: -32000, message: "No active turn" } });
      } else {
        result(id, { turnId: params.expectedTurnId });
      }
      return;
    }
    if (method === "turn/interrupt") {
      assert.equal(params.turnId, "turn-1");
      if (scenario === "stop-unconfirmed") {
        result(id, {});
        turn("turn/completed", "stray-turn", "interrupted");
      } else {
        // A matching turn/completed is independently sufficient. Withhold the ACK.
        turn("turn/completed", "turn-1", "interrupted");
      }
      return;
    }
    if (method === undefined && scenario === "turns" && id === 41) {
      resolved(id);
      return;
    }
    if (method === "model/list") return result(id, fixtures.models);
    if (method === "skills/list") return result(id, {
      data: [{ cwd, errors: [], skills: [{ ...fixtures.skill, path: cwd + "/SKILL.md" }] }],
    });
    throw new Error("Unexpected client frame " + line);
  });
