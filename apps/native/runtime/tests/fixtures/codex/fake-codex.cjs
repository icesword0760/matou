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
let restoredThread;
let turns = 0;
const external = scenario.startsWith('settings-unlisted') ||
  (scenario === 'settings' && fs.existsSync(log + '.unlisted'));
let model = external ? 'deepseek-chat' : 'fake-model', effort = 'low', updates = 0, reads = 0;
if (external) {
  const provider = scenario === 'settings-unlisted-official' ? 'openai' : 'matou-local';
  fixtures.threadReply.modelProvider = fixtures.threadReply.thread.modelProvider = provider;
  fixtures.threadReply.model = scenario === 'settings-unlisted-mismatch' ? 'different' : model;
  if (scenario === 'settings-unlisted-config') delete fixtures.threadReply.model;
}
let skillQueries = 0;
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
    const { id, method, params } = JSON.parse(line);
    const kind = method === 'turn/start' ? (params.input[0].text === 'hello' ? 'body1' : 'wrong') : method;
    fs.appendFileSync(log, (log.endsWith('.counts') ? kind : line) + "\n");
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
      if (scenario === "normal" && method === "thread/resume") reply.reasoningEffort = "high";
      if (scenario.startsWith("restore-")) {
        reply.reasoningEffort = "low";
        if (scenario === "restore-change") Object.assign(reply, {model:"new-model",reasoningEffort:"high"});
        if (scenario === "restore-applied") reply.approvalPolicy = "untrusted";
        if (scenario === "restore-strict" || scenario === "restore-applied" || scenario.startsWith("restore-policy-")) {
          reply.sandbox = {type:"readOnly", networkAccess:false};
          if (scenario === "restore-policy-network") reply.sandbox.networkAccess = true;
          if (scenario === "restore-policy-reviewer") reply.approvalsReviewer = "auto_review";
          if (scenario === "restore-policy-scope") reply.sandbox.access = {type:"fullAccess"};
          if (scenario === "restore-policy-missing") delete reply.sandbox.networkAccess;
          if (scenario === "restore-policy-never") reply.approvalPolicy = "never";
        }
        if (scenario === "restore-wide") reply.sandbox.networkAccess = true;
        restoredThread = {
          ...reply.thread, model: reply.model, reasoningEffort: reply.reasoningEffort,
          status: {type: "idle"}, turns: [],
        };
      }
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
    if (method === "account/read") {
      assert.deepEqual(params, {refreshToken:false});
      if (scenario === "account-race") note("account/updated",{authMode:"chatgpt"});
      result(id, {account:{type:"chatgpt", workspaceName:"Same"},userId:scenario==="account-missing"?null:"opaque-user",
        workspaceRouting:{chatgptAccountId:"opaque-workspace",backendOrigin:"https://fixture.invalid",accountRoutingOverride:"NO_CONSTRAINT"}});
      if (scenario === "account-change") note("account/updated",{authMode:"chatgpt"});
      return;
    }
    if (scenario.startsWith("settings") && (method !== "turn/start" || updates > 0)) {
      if (method === "model/list") {
        const item = (model, levels) => ({...fixtures.models.data[0],id:model,model,
          supportedReasoningEfforts:levels.map(reasoningEffort=>({reasoningEffort,description:"level"})),defaultReasoningEffort:levels[0]});
        if (external) {
          const data = [item("gpt-5", ["low", "high"])];
          if (scenario === "settings-unlisted-hidden") data.push({...item(model, ["low"]), hidden:true});
          return result(id, {data});
        }
        return result(id,{data:[item("fake-model",scenario==="settings-recover"?["low","high"]:["low"]),item("other",["medium","high"]),{...item("hidden",["low"]),hidden:true}]});
      }
      if (method === "thread/settings/update") {
        if (scenario==="settings-recover") {
          const [target,level]=[["other","medium"],["fake-model","low"],["fake-model","high"],["fake-model","low"]][updates++];
          assert.deepEqual(params,{threadId:"thread-1",model:target,effort:level});
        } else if (scenario==="settings-null") {
          assert.deepEqual(params,{threadId:"thread-1",model:"fake-model",effort:"low"});
          updates++;
        } else assert.deepEqual(params,{threadId:"thread-1",model:"other",effort:updates++?"high":"medium"});
        if (scenario==="settings-reject") return emit({id,error:{code:-1,message:"denied"}});
        if (scenario!=="settings-mismatch") ({model,effort}=params);
        note("thread/settings/updated",{threadId:"thread-1",threadSettings:{model,effort}});
        return result(id,{});
      }
      if (method === "thread/read") {
        assert.deepEqual(params,{threadId:"thread-1",includeTurns:false});
        if (++reads>1 && scenario==="settings-revoke") note("account/updated",{});
        if (scenario==="settings-recover" && (reads===2 || reads===5)) {
          // Lose this readback, but the next independent read sees the effective settings.
          return;
        }
        if (scenario==="settings-late" && reads===2) note("thread/settings/updated",{threadId:"thread-1",threadSettings:{model,effort}});
        const reasoningEffort = !updates && scenario==="settings-null"?null:
          ({"settings-missing":undefined,"settings-bad":false,"settings-blank":" ","settings-unknown":"other"}[scenario]);
        const malformed=["settings-missing","settings-bad","settings-blank","settings-unknown"].includes(scenario);
        return result(id,{thread:{...threadReply(updates && scenario==="settings-foreign"?"foreign":"thread-1").thread,model,
          reasoningEffort:malformed || reasoningEffort===null?reasoningEffort:effort}});
      }
      if (method==="turn/start") {
        assert.equal(model,"other"); assert.equal(effort,"high");
        assert.deepEqual(params,{threadId:"thread-1",input:[{type:"text",text:"hello",text_elements:[]}]});
      }
    }
    if (method === "turn/start") {
      turns++;
      if (scenario === "skills-rejected") return emit({ id, error: { code: -32602, message: "rejected" } });
      assert.equal(params.threadId, "thread-1");
      const turnId = turns === 1 ? "turn-1" : "turn-2";
      if (scenario === "start-unconfirmed") return;
      if (scenario === "background" && turns === 2) {
        note("item/completed", { threadId: "thread-1", turnId: "turn-1", completedAtMs: 2,
          item: { ...terminal, status: "failed", exitCode: 7 } });
      }
      turn("turn/started", turnId, "inProgress");
      if (scenario === "turns") emit(approvals.command);
      if (["start-missing-reply-after-end", "skills-missing-reply"].includes(scenario) && turns === 1) {
        turn("turn/completed", turnId, "completed");
        return;
      }
      result(id, { turn: nativeTurn(turnId, "inProgress") });
      // The private IPC test releases the turn after clicking the model menu.
      if (scenario === "settings" && params.input[0].text === "hold-for-next-setting") {
        const timer = setInterval(() => {
          if (!fs.existsSync(log + ".complete")) return;
          clearInterval(timer);
          turn("turn/completed", turnId, "completed");
        }, 10);
        timer.unref();
      }
      if (external) {
        assert.equal(params.model ?? fixtures.threadReply.model, "deepseek-chat");
        turn("turn/completed", turnId, "completed");
      }
      if (scenario === "settings-slow") {
        note("item/completed", {threadId:"thread-1",turnId,item:{type:"agentMessage",id:"final",text:"visible body",phase:"final_answer"}});
        turn("turn/completed",turnId,"completed");
      }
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
    if (method === "thread/read" && restoredThread) {
      assert.deepEqual(params, {threadId: restoredThread.id, includeTurns: false});
      return result(id, {thread: restoredThread});
    }
    if (method === "thread/read" && scenario === "normal") {
      assert.deepEqual(params, {threadId:"thread-1",includeTurns:false});
      return emit({id,error:{code:-32601,message:"unsupported"}});
    }
    if (method === "thread/compact/start") {
      if (scenario === "skills-overflow") {
        note("skills/changed", {});
        for (let i = 0; i < 64; i++) note("fixture/noise", { i });
      }
      if (scenario === "compact-error") return emit({ id, error: { code: -32601, message: "unsupported" } });
      if (scenario === "compact-unmatched") return result(id + 1, {});
      if (scenario.startsWith("compact-receipt")) {
        const item = (method, key) => note("item/" + method, {
          threadId:"thread-1",turnId:"manual",item:{type:"contextCompaction",id:key},
        });
        result(id, {});
        turn("turn/started", "manual", "inProgress");
        if (scenario.endsWith("-auto")) note("item/completed", {
          threadId:"thread-1",turnId:"manual",item:{type:"userMessage",id:"user",content:[]},
        });
        item("started","c1");
        item("completed",scenario.endsWith("-wrong") ? "c2" : "c1");
        if (scenario.endsWith("-legacy")) note("thread/compacted", {threadId:"thread-1",turnId:"manual"});
        return turn("turn/completed", "manual", scenario.endsWith("-stopped") ? "interrupted" : "completed");
      }
      turn("turn/started", "compact-turn", "inProgress");
      turn("turn/completed", "compact-turn", "completed");
      return result(id, {});
    }
    if (method === "skills/list" && ["settings-slow","worker-approval"].includes(scenario)) return;
    if (method === "skills/list" && scenario === "settings-catalog") {
      const [requested] = params.cwds;
      assert.equal(params.cwds.length,1);
      assert.equal(fs.realpathSync(requested),cwd);
      const skill = (name, more={}) => ({...fixtures.skill, path:cwd+"/"+name+"/SKILL.md",name,...more});
      const sendSkills = skills => result(id,{data:[{cwd:requested,errors:[],skills},
        {cwd:cwd+"/other",errors:[],skills:[skill("wrong-project")]}]});
      if (++skillQueries===1) {
        note("skills/changed",{}); note("skills/changed",{});
        return sendSkills([skill("revoked")]);
      }
      if (skillQueries===2) return result(id,{data:[]});
      assert.equal(skillQueries,3);
      return sendSkills([skill("review"),skill("review",{scope:"user"}),skill("审查"),skill("model"),
        skill("disabled",{enabled:false}),skill("hidden",{hidden:true}),skill("automatic",{userInvocable:false})]);
    }
    if (method === "skills/list" && scenario === "settings-verified-local") {
      const path = require("node:path").join(params.cwds[0], ".agents", "skills", "fixture-skill", "SKILL.md");
      return result(id, { data: [{cwd: params.cwds[0], errors: [], skills: [{ ...fixtures.skill, pluginId: null, path }]}] });
    }
    if (method === "skills/list" && scenario.startsWith("skills-")) {
      assert.deepEqual(params.cwds, [cwd]);
      skillQueries++;
      if (scenario === "skills-overflow" && skillQueries === 2) return result(id, { data: [] });
      if (scenario === "skills-failure" && skillQueries > 1) return result(id, { data: [] });
      const skill = (path) => ({ ...fixtures.skill, path: cwd + "/" + path + "/SKILL.md" });
      const skills = [skill("A"), skill("B"), { ...skill("C"), enabled: false }];
      if (scenario === "skills-missing-enabled") delete skills[1].enabled;
      if (scenario === "skills-string-enabled") skills[1].enabled = "true";
      if (scenario === "skills-race") note("skills/changed", {});
      if (scenario === "skills-duplicate") skills.push(skill("B"));
      result(id, { data: [
        { cwd: cwd + "/other", errors: [], skills: [skill("other")] },
        { cwd, errors: [], skills },
      ] });
      if (scenario === "skills-revoke") note("skills/changed", {});
      return;
    }
    if (method === "skills/list") return result(id, {
      data: [{ cwd: params.cwds[0], errors: [], skills: [{ ...fixtures.skill, path: cwd + "/SKILL.md" }] }],
    });
    throw new Error("Unexpected client frame " + line);
  });
