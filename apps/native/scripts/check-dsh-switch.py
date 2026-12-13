"""DSH headless seed and optional isolated TUI resumes, fake OpenAI-compatible endpoints only."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from switch_fixture import sandbox

if sys.platform != 'darwin' or not __debug__:
    sys.exit("requires macOS sandbox and assertions")
binary, package = (Path(p).resolve(strict=True) for p in sys.argv[1:3])
automatic = sys.argv[3:] == ['--auto-recap-tui']
small = sys.argv[3:] == ['--small-tui']
window = 64000 if small else 128000
select_tui = automatic or small or sys.argv[3:] == ['--select-tui']
preset = sys.argv[3:] == ['--preset-tui']
policy_probe = len(sys.argv) == 5 and sys.argv[3] == "--standard-policy"
standard = policy_probe or (len(sys.argv) == 5 and sys.argv[3] == "--standard-runtime")
idle = standard or preset or select_tui or sys.argv[3:] == ['--idle-tui']
assert idle or not sys.argv[3:]
observed = []
hits = []


class Chat(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        name = self.server.side
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if idle and self.path == "/observe":
            if body.get("ready") and body.get("run_id") == "synthetic":
                hud = body.get("hud", {})
                if standard and (body.get("standardVerified") is not True or (root/"observation.yml").exists()):
                    observed.append((False,False,None,None))
                if preset:
                    actual = body.get("presetEvidence")
                    if not observed:
                        print("live preset", actual,flush=True)
                    if actual != [None,'standard',4096,0.16,'summary-provider','summary-model']:
                        observed.append((False,False,None,None))
                if not observed:
                    print("selection",body.get("selectable"),body.get("switchApplied"),body.get("agent_status"),body.get("switchTokens"),hud.get("contextWindowSize"), flush=True)
                verified = not select_tui or (
                    (body.get("switchApplied") is True if stage != "COLD" else "switchApplied" not in body)
                    and body.get("selectable") is True
                    and body.get("cwd") == str(cwd) and hud.get("effort") == "high"
                    and hud.get("contextWindowSize") == window and (body.get("switchTokens") or 0)>0)
                if stage == "FRESH":
                    fresh_ids.add(body["session_id"])
                    verified = (verified and len(fresh_ids) == 1 and bool(body["session_id"])
                                and body["session_id"] != session and hud.get("effort") is None)
                else:
                    verified = verified and body["session_id"] == session
                observed.append((verified, body.get("persisted"),
                                 hud.get("provider"), hud.get("model")))
            self.send_response(200)
            self.end_headers()
            return
        text = json.dumps(body["messages"])
        if stage in {"SILENT","COLD","ROLLBACK","FRESH"}:
            print("unexpected idle request", stage, "recap", "Create a compact session recap" in text, flush=True)
        print("shape", [x["role"] for x in body["messages"]], body.get("max_tokens"), len(text), body.get("reasoning_effort"))
        hits.append((name,self.path,body["model"],self.headers.get("Authorization")=="Bearer fake-"+name,
                     [tag for tag in markers if tag in text]))
        if select_tui and session:
            assert body.get("reasoning_effort") == "high"
        if stage == "FAIL":
            self.send_response(400)
            self.send_header("Content-Type","application/json")
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"synthetic refusal","type":"invalid_request_error"}}')
            return
        self.send_response(200)
        self.send_header("Content-Type","text/event-stream")
        self.end_headers()
        for delta, finish in [(dict(role="assistant",content="ANSWER_"+stage),None),({},"stop")]:
            data = dict(id="chatcmpl-test",object="chat.completion.chunk",created=1,model=body["model"],
                        choices=[dict(index=0,delta=delta,finish_reason=finish)])
            self.wfile.write(("data: "+json.dumps(data)+"\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


ports = {}
for name in ("A","B"):
    server = HTTPServer(("127.0.0.1",0), Chat)
    server.side = name
    threading.Thread(target=server.serve_forever,daemon=True).start()
    ports[name] = server.server_port

session = None
markers = []
with tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parents[1]/"target") as tmp:
    root = Path(tmp)
    cwd = root/"work"
    cwd.mkdir()
    (cwd/".git").mkdir()
    (root/"home").mkdir()
    if idle:
        from dsh_idle_fixture import prepare, check_idle
        tui, bridge = prepare(root, package)
        if policy_probe:
            source = root/'dsh/profiles/dsh-tui/cordis.patch.yml'
            raw = source.read_text()
            marker = "name: '@deepseek-ai/dsh-compaction-basic'"
            assert raw.count(marker) == 1
            policy = dict(headroomTokens=4096, retainRatio=0.16,
                          modelPolicies=[dict(provider='unrelated',model='keep',maxTokens=2048)])
            source.write_text(raw.replace(marker, marker+'\n                config: '+json.dumps(policy)))
        if preset:
            from dsh_idle_fixture import observe_standard
            observe_standard(root, bridge)
        if (standard or select_tui or preset) and not automatic:
            settings = root / "home/.dsh-tui/settings.json"
            settings.parent.mkdir()
            settings.write_text(json.dumps({"version":1,"values":{"recapOnOpen":False}}))
    else:
        (root/"node_modules").symlink_to(package/"node_modules")
    stages = [('FIRST','A'), ('SECOND','B'), ('RETURN','A'), ('FAIL','B'), ('BACK','A')]
    if preset or standard:
        stages = [('FIRST','A'),('SILENT','A'),('COLD','A')]
    if policy_probe:
        fresh_ids = set()
        stages.append(('FRESH','A'))
    if select_tui and not small:
        # No prompt on either launch. Verify a recorded change, then an ordinary
        # cold start with no model.select, before returning to the source.
        stages[1:1] = [('SILENT','B'), ('COLD','B'), ('ROLLBACK','A')]
    for stage, side in stages:
        env = dict(HOME=str(root/"home"),TMPDIR=tmp,PATH="/usr/bin:/bin",DSH_HOME=str(root/"dsh"),
                   MATOU_DSH_ROUTE_KEY="fake-"+side)
        model = "fixture-"+side
        provider = "local-"+side
        if standard or select_tui:
            provider = "matou-"+hashlib.sha256(f"http://127.0.0.1:{ports[side]}/v1".encode()).hexdigest()[:16]
        patch = root / (side+".yml")
        providers = {provider:dict(api="openai-completions",apiKeyEnv="MATOU_DSH_ROUTE_KEY",
                    baseURL=f"http://127.0.0.1:{ports[side]}/v1",
                    models=[dict(id=model,name=model,contextWindow=128000)])}
        choice = dict(provider=provider, model=model)
        if select_tui:
            choice["reasoningEffort"] = "high"
            providers[provider]["models"][0].update(contextWindow=window, reasoningEfforts={"high":"high"})
        patch.write_text("- id: llm-pi-ai\n  config:\n    providers: "+json.dumps(providers)
                         +"\n- id: agent-default-model\n  config: "+json.dumps(choice)+"\n")
        cmd = sandbox(binary,root,ports[side],package)+[package/"lib/bin.js","headless","--patch",patch,"--json"]
        if idle and session:
            if preset and stage=="SILENT":
                from dsh_idle_fixture import standard_overlay
                standard_overlay(root, cmd, env, cwd, patch)
            if standard:
                from dsh_idle_fixture import runtime_overlay
                patch = runtime_overlay(root, cmd, env, ports[side], Path(sys.argv[4]).resolve(strict=True), tui)
                env['MATOU_DSH_SUMMARY_KEY']='fake-B'
                cmd[-2] = patch
                if policy_probe and stage == 'SILENT':
                    from dsh_idle_fixture import check_native_engine
                    check_native_engine(root, cmd, env, package, patch, provider)
            before = len(hits)
            observed.clear()
            prompt = "ASK_"+stage
            silent = stage in {"SILENT","COLD","ROLLBACK","FRESH"}
            if not silent:
                markers.append(prompt)
            check_idle(cmd, env, cwd, tui, bridge, patch, ports[side], None if stage=="FRESH" else session, observed,
                       choice if select_tui and stage != "COLD" else None,
                       (prompt,hits,before) if select_tui and not silent else None)
            print(stage,hits[before:],flush=True)
            assert len(hits) == before + int(select_tui and not silent)
            if stage=="FRESH":
                assert observed and all(ok and (p,m)==(provider,model) for ok,_,p,m in observed)
            else:
                assert observed and all(row == (True, True, provider, model) for row in observed)
            if silent:
                continue
            if not select_tui:
                break
            assert hits[-1] == (side,"/v1/chat/completions",model,True,markers)
            if stage != 'FAIL': markers.append("ANSWER_"+stage)
            continue
        if session:
            cmd += ["--session-id",session]
        count = len(hits)
        markers.append("ASK_"+stage)
        p = subprocess.run(cmd+[markers[-1]],env=env,cwd=cwd,stdin=subprocess.DEVNULL,capture_output=True,timeout=25)
        print(stage,p.returncode,hits[count:],flush=True)
        events = [json.loads(line) for line in p.stdout.splitlines()]
        ids = [e['sessionId'] for e in events if e['type']=='session']
        print([e['type'] for e in events], 'same',not session or ids==[session],'refused',b'synthetic refusal' in p.stderr+p.stdout)
        assert len(ids)==1 and (not session or session==ids[0])
        session=ids[0]
        assert len(hits) - count == (2 if stage == "FIRST" else 1)
        for receiver,path,actual,key,seen in hits[count:]:
            assert (receiver,path,actual,key)==(side,"/v1/chat/completions",model,True)
            assert seen == markers
        if stage == "FAIL":
            assert p.returncode and b"synthetic refusal" in p.stderr+p.stdout
        else:
            assert p.returncode == 0 and ("ANSWER_"+stage).encode() in p.stdout
            markers.append("ANSWER_"+stage)
