"""Stock Claude Code bare mode, only synthetic messages and two local endpoints."""
import json
import select
import time
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import uuid
from http.server import BaseHTTPRequestHandler, HTTPServer
from switch_fixture import sandbox

if sys.platform != "darwin" or not __debug__:
    sys.exit("requires macOS sandbox and assertions")
binary = Path(sys.argv[1]).resolve(strict=True)
interactive = sys.argv[2:3] == ["--role-tui"]
models = dict(A="claude-sonnet-4-5", B="claude-haiku-4-5")
hits = []
failed_bodies = []
failed_features = []
idle_providers = {}


class Messages(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        side = self.server.side
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        text = json.dumps(body.get("messages", []))
        hits.append((side, self.path.split("?")[0], body.get("model"),
                     self.headers.get("x-api-key") == ("synthetic-"+side.lower() if interactive and stage != "FIRST" else "fake-"+side),
                     [tag for tag in markers if tag in text]))
        if stage == "FAIL":
            # Compare synthetic requests in memory only, never log messages or headers.
            failed_bodies.append(body)
            features = set(self.headers.get("anthropic-beta","").split(","))
            failed_features.append(features)
            first = failed_bodies[0]
            changed = sorted(k for k in set(first) | set(body) if first.get(k) != body.get(k))
            print("detail",len(failed_bodies),"stream",body.get("stream",False),
                  "retry-count",self.headers.get("x-stainless-retry-count","absent"),
                  "max_tokens",body.get("max_tokens"),"changed",changed,
                  "thinking", body.get("thinking"), "beta removed",sorted(failed_features[0]-features),
                  "beta added",sorted(features-failed_features[0]),
                  "roles",[m["role"] for m in body["messages"]],flush=True)
            self.send_response(400)
            self.send_header("Content-Type","application/json")
            self.end_headers()
            self.wfile.write(b'{"type":"error","error":{"type":"invalid_request_error","message":"fixture refusal"}}')
            return
        msg = dict(type="message", id=f"msg_{len(hits)}", role="assistant", model=models[side],
                   content=[], usage=dict(input_tokens=80,output_tokens=1), stop_reason=None)
        self.send_response(200)
        self.send_header("Content-Type","text/event-stream")
        self.end_headers()
        events = [
            dict(type="message_start",message=msg),
            dict(type="content_block_start",index=0,content_block=dict(type="text",text="")),
            dict(type="content_block_delta",index=0,delta=dict(type="text_delta",text="ANSWER_"+stage)),
            dict(type="content_block_stop",index=0),
            dict(type="message_delta",delta=dict(stop_reason="end_turn",stop_sequence=None),
                 usage=dict(output_tokens=5)),
            dict(type="message_stop")]
        for e in events:
            self.wfile.write(("event: "+e["type"]+"\ndata: "+json.dumps(e)+"\n\n").encode())


def stream_resume(args, env, cwd, prompt):
    """Initialize with empty input, then submit exactly one synthetic user event."""
    with subprocess.Popen(args, env=env, cwd=cwd, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0) as proc:
        def send(event):
            proc.stdin.write((json.dumps(event)+"\n").encode())

        def read(kind):
            deadline = time.monotonic()+12
            while time.monotonic() < deadline:
                if not select.select([proc.stdout], [], [], .3)[0]:
                    continue
                line = proc.stdout.readline()
                assert line, "unexpected EOF"
                event = json.loads(line)
                if event.get("type") == kind:
                    return event
            raise TimeoutError(kind)

        try:
            count = len(hits)
            send(dict(type="control_request", request_id="init", request=dict(subtype="initialize")))
            result = read("control_response")["response"]
            assert result["request_id"] == "init" and result["subtype"] == "success"
            info = result["response"]
            idle_providers[side] = (info.get("account") or {}).get("apiProvider")
            time.sleep(.5)
            print("initialize", side, info.get("claude_code_version"),
                  "idle", info.get("session_state") == "idle",
                  "session matches", info.get("session_id") == session,
                  "model matches", info.get("model") == models[side],
                  "account keys", sorted(info.get("account") or {}),
                  "requests", len(hits)-count, flush=True)
            assert len(hits) == count
            if prompt:
                send(dict(type="user", message=dict(role="user", content=prompt)))
                reply = read("result")
            proc.stdin.close()
            assert proc.wait(timeout=6) == 0
            if prompt:
                return subprocess.CompletedProcess(args, 0, json.dumps(reply))
            assert len(hits) == count
        finally:
            if proc.poll() is None:
                proc.kill()


ports = {}
for name in models:
    server = HTTPServer(("127.0.0.1",0), Messages)
    server.side = name
    threading.Thread(target=server.serve_forever,daemon=True).start()
    ports[name] = server.server_port

session = str(uuid.uuid4())
markers, history = [], []
with tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parents[1]/"target") as tmp:
    root = Path(tmp)
    cwd = root/"work"
    cwd.mkdir()
    (root/"home").mkdir()
    if interactive:
        from claude_role_fixture import role_turn
        test = Path(sys.argv[3]).resolve(strict=True)
        assert test.parent == root.parent/"debug/deps" and test.name.startswith("matou_native_runtime-")
        assert sys.stdin.isatty() and sys.stdout.isatty()
        stage = "GUIDE"
        print("Manual local guide only. Exit before any prompt submission. Temporary cwd", cwd, flush=True)
        env = dict(HOME=str(root/"home"),TMPDIR=tmp,PATH="/usr/bin:/bin",TERM="xterm-256color",
                   ANTHROPIC_BASE_URL=f"http://127.0.0.1:{ports['A']}",
                   ANTHROPIC_API_KEY="matou-local-role-gateway",CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
        subprocess.run(sandbox(binary,root,ports["A"])+["--strict-mcp-config","--tools","","--disable-slash-commands"],
                       env=env,cwd=cwd,timeout=300,check=True)
        assert not hits
    stream = sys.argv[2:] == ["--idle-stream"]
    stages = [('FIRST','A'), ('SECOND','B'), ('RETURN','A')]
    stages += [('IDLE','B'), ('IDLE_BACK','A')] if stream else [('FAIL','B'), ('BACK','A')]
    if interactive:
        stages = [stages[0], ("SILENT","B"), ("ROLLBACK","A"), *stages[1:3]]
    for stage, side in stages:
        if interactive and stage != "FIRST":
            if stage in ("SILENT", "ROLLBACK"):
                role_turn(binary,root,test,ports,side,session,hits,markers,silent=True)
                continue
            markers.extend(["ASK_"+stage,"ANSWER_"+stage])
            models[side] = "shared"
            role_turn(binary,root,test,ports,side,session,hits,markers)
            continue
        env = dict(HOME=str(root/"home"),TMPDIR=tmp,PATH="/usr/bin:/bin",
                   ANTHROPIC_BASE_URL=f"http://127.0.0.1:{ports[side]}",
                   ANTHROPIC_API_KEY="fake-"+side,CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
        cmd = sandbox(binary,root,ports[side])+["--bare","--strict-mcp-config","--tools","",
            "--disable-slash-commands","--model",models[side],"--output-format","json",
            "--session-id" if not history else "--resume", session, "-p", "ASK_"+stage]
        markers.extend(["ASK_"+stage,"ANSWER_"+stage])
        count = len(hits)
        if stream and history:
            args = cmd[:cmd.index("--output-format")] + [
                "--resume", session, "-p", "--input-format", "stream-json",
                "--output-format", "stream-json", "--verbose"]
            if stage.startswith("IDLE"):
                stream_resume(args, env, cwd, None)
                continue
            p = stream_resume(args, env, cwd, "ASK_"+stage)
        else:
            p = subprocess.run(cmd,env=env,cwd=cwd,stdin=subprocess.DEVNULL,capture_output=True,timeout=25)
        print(stage,p.returncode,hits[count:],flush=True)
        if stage == "FAIL":
            failures = hits[count:]
            assert failures and all(row == failures[0] for row in failures)
        else:
            assert len(hits)==count+1
        receiver,path,model,auth,found = hits[-1]
        assert (receiver,path,model,auth)==(side,"/v1/messages",models[side],True)
        assert all(tag in found for tag in history+["ASK_"+stage])
        reply = json.loads(p.stdout)
        assert reply["session_id"]==session
        if stage=="FAIL":
            assert p.returncode and reply["is_error"]
        else:
            assert not p.returncode and reply["result"]=="ANSWER_"+stage
            history.extend(["ASK_"+stage,"ANSWER_"+stage])
    if interactive:
        assert len(hits) == 3
        sys.exit(0)
    if stream:
        assert len(hits) == 3
        print("distinct nonempty provider reports", all(idle_providers.values())
              and len(set(idle_providers.values())) == 2)
        print("stream-json A/B/A replies verified; no interactive readiness claim")
        sys.exit(0)
    print("recovery verified; failure requests", len(failures))
    assert len(failures)==1, "duplicate failure requests"
