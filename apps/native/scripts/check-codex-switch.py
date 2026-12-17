"""macOS: stock Codex Responses routing in a disposable, signed-out fixture."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

if sys.platform != 'darwin' or not __debug__:
    sys.exit("requires macOS and enabled assertions")
named = sys.argv[2:] == ["--named-tui"]
interactive = named or sys.argv[2:] == ["--fixed-tui"]
fixed = interactive or sys.argv[2:] == ['--fixed-provider']
assert fixed or not sys.argv[2:]
binary = Path(sys.argv[1]).resolve(strict=True)
models = {"A": "gpt-5.4", "B": "gpt-5.3-codex"}
hits = []
titles = []


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        side = self.server.side
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        title = 'Generate a concise, single-line task title' in json.dumps(request['input']) and 'title' in (request.get("text") or {}).get("format",{}).get("schema",{}).get("properties",{})
        if interactive:
            print("purpose", "title" if title else "conversation",flush=True)
        text = json.dumps(request['input'])
        (titles if title else hits).append((side, self.path, request['model'],
                     self.headers.get('Authorization') == 'Bearer fake-' + side,
                     [tag for tag in markers if tag in text]))
        item = dict(type="message", role="assistant", id=f"msg_{len(hits)+len(titles)}",
                    content=[dict(type="output_text", text=json.dumps({"title":"Fixture title"}) if title else "ANSWER_" + stage)])
        response = dict(id=f"resp_{len(hits)+len(titles)}", status="completed", output=[item],
                        usage=dict(input_tokens=80, output_tokens=5, total_tokens=85))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in [dict(type="response.created", response=dict(id=response["id"])),
                      dict(type="response.output_item.done", item=item),
                      dict(type="response.completed", response=response)]:
            self.wfile.write(('event: '+event['type']+'\ndata: '+json.dumps(event)+'\n\n').encode())


def start(side):
    server = HTTPServer(('127.0.0.1', 0), Mock)
    server.side = side
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_port


def launch(args):
    port = ports[side]
    url = f"http://127.0.0.1:{port}/v1"
    provider = "matou_" + hashlib.sha256(url.encode()).hexdigest()[:16]
    settings = dict(name=provider, base_url=url, env_key="MATOU_CODEX_ROUTE_KEY",
                    wire_api="responses", requires_openai_auth=False)
    config = ["check_for_update_on_startup=false", f'model_provider="{provider}"',
              f'model="{selected}"']
    config.extend(f"model_providers.{provider}.{k}={json.dumps(v)}" for k,v in settings.items())
    env = dict(HOME=str(root / "home"), CODEX_HOME=str(root / "home/cdx"), TMPDIR=str(root),
               MATOU_CODEX_ROUTE_KEY="fake-"+side, PATH="/usr/bin:/bin")
    if stage == "BOTH":
        other = "B" if side == "A" else "A"
        old = f"http://127.0.0.1:{ports[other]}/v1"
        name = "matou_" + hashlib.sha256(old.encode()).hexdigest()[:16]
        previous = dict(settings, name=name, base_url=old, env_key="UNAVAILABLE_PREVIOUS_KEY")
        config.extend(f"model_providers.{name}.{k}={json.dumps(v)}" for k,v in previous.items())
    from switch_fixture import sandbox
    if interactive and thread:
        config = [item for item in config if not item.startswith("model=")]
        return [*sandbox(binary, root, port), *(v for c in config for v in ("-c", c)),
                "-c", 'tui.terminal_title=["thread-id","model"]', "--model", selected,
                "resume", thread], env
    return [*sandbox(binary, root, port), *args,
            *(v for c in config for v in ("-c", c))], env


ports = {s: start(s) for s in models}
markers, history = [], []
thread = None
with tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parents[1] / "target") as tmp:
    root = Path(tmp)
    cwd = root / "work"
    cwd.mkdir()
    (root / "home/cdx").mkdir(parents=True)
    stages = [('FIRST','A'), ('ONLY_B','B'), ('RETURN','A'), ('BOTH','B'), ('BACK','A')]
    if fixed:
        stages = [('FIRST','A'), ('OTHER_MODEL','A'), ('RETURN','A')]
    if interactive:
        stages[1:1] = [('SILENT','A'), ('ROLLBACK','A')]
    if named:
        stages.insert(1,('SEED','A'))
    for stage, side in stages:
        selected = models['B'] if stage in {'OTHER_MODEL','SILENT'} else models[side]
        args = ["exec"] + (["resume"] if thread else []) + ["--json", "--skip-git-repo-check"]
        cmd, env = launch(args)
        prompt = "ASK_" + stage
        markers.extend([prompt, "ANSWER_" + stage])
        count = len(hits)
        if interactive and thread:
            from codex_idle_fixture import resume
            silent = stage in {"SILENT","ROLLBACK"}
            title_count = len(titles)
            resume(cmd, env, cwd, thread, selected, hits, titles, None if silent else prompt, history[-1])
            expect_title = stage == "SEED" or (not named and stage == "OTHER_MODEL")
            print(stage, "conversation", len(hits)-count, "title", len(titles)-title_count, flush=True)
            assert titles[title_count:] == ([(side,"/v1/responses",selected,True,[prompt])] if expect_title else [])
            if not silent:
                assert hits[count:] == [(side, "/v1/responses", selected, True, history+[prompt])]
                history.extend([prompt, "ANSWER_"+stage])
            continue
        proc = subprocess.run(cmd + ([thread] if thread else []) + [prompt],
                              cwd=cwd, env=env, capture_output=True, timeout=25)
        if side == "B":
            reason = b"modelProviderNotConfigured" if stage == "ONLY_B" else b"Cannot change this thread's model provider"
            assert proc.returncode and reason in proc.stderr and not proc.stdout
            assert len(hits) == count
            print(stage, "rejected before request:", reason.decode(), flush=True)
            continue
        events = [json.loads(line) for line in proc.stdout.splitlines()]
        ids = [e["thread_id"] for e in events if e["type"] == "thread.started"]
        print(stage, "exit", proc.returncode, "id-ok", len(ids)==1 and (not thread or ids[0]==thread),
              "received", hits[count:], flush=True)
        assert len(ids)==1 and (not thread or ids[0]==thread)
        thread = ids[0]
        assert len(hits)==count+1
        receiver, path, model, auth, found = hits[-1]
        assert (receiver,path,model,auth)==(side,"/v1/responses",selected,True)
        assert found == history+[prompt]
        assert proc.returncode == 0 and ("ANSWER_"+stage).encode() in proc.stdout
        history.extend([prompt, "ANSWER_"+stage])
