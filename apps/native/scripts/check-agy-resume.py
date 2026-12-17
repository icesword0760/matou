"""macOS-only offline agy smoke test. No account, no external hosts, no app data."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread


class Endpoint(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        path = self.path.split("?")[0]
        if effort_probe:
            levels.append(json.loads(body)["generationConfig"]["thinkingConfig"]["thinkingLevel"])
        markers = [tag for tag in tags if tag.encode() in body]
        sent = " ".join(self.headers.values())
        keys = [name for name in ("gateway","alternate","api") if ("fake-" + name) in sent]
        requests.append((self.server.route, path, markers, keys))
        if "REQUEST_BUSY" in markers and turn == "BUSY":
            pending.set()
            release.wait(12)
            return
        if turn == "FAIL":
            self.send_error(400, "fixture refusal")
            return
        response = {
            "candidates": [{
                "content": {"parts": [{"text": "REPLY_" + turn}], "role": "model"},
                "finishReason": "STOP", "index": 0,
            }],
            "usageMetadata": {"promptTokenCount": 23, "candidatesTokenCount": 4, "totalTokenCount": 27},
        }
        payload = ("data: " + json.dumps(response) + "\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def server(name):
    listener = ThreadingHTTPServer(("127.0.0.1", 0), Endpoint)
    listener.route = name
    Thread(target=listener.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{listener.server_port}"


def run(root, gateway, conversation, seed=False):
    env = dict(HOME=str(root), TMPDIR=str(root), PATH="/usr/bin:/bin", NO_PROXY="127.0.0.1")
    args = ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)"
            '(allow network* (local ip "localhost:*")(remote ip "localhost:*"))',
            executable, "--gemini_dir", str(root / "profile"), "--output-format", "stream-json",
            "--print-timeout", "8s", "-p", "REQUEST_" + turn]
    if effort_probe:
        args[2] += '(deny mach-lookup (global-name "com.apple.securityd"))'
        env.update(AGY_LLM_GATEWAY_URL=gw, AGY_LLM_GATEWAY_API_KEY="fake-gateway",
                   AGY_LLM_GATEWAY_MODELS=effort_model)
        args += ["--model", effort_model]
        if turn != "DEFAULT":
            args += ["--effort", turn.lower()]
    elif gateway:
        env.update(AGY_LLM_GATEWAY_URL=gw, AGY_LLM_GATEWAY_API_KEY="fake-gateway", AGY_LLM_GATEWAY_MODELS="astra")
        args += ["--model", "astra"]
    elif paired:
        alternate = "one" if seed else "orbit"
        env.update(AGY_LLM_GATEWAY_URL=api, AGY_LLM_GATEWAY_API_KEY="fake-alternate", AGY_LLM_GATEWAY_MODELS=alternate)
        args += ["--model", alternate]
    else:
        env.update(GEMINI_API_KEY="fake-api", GOOGLE_GEMINI_BASE_URL=api)
        args += ["--settings", '{"modelProvider":"gemini"}']
    if conversation:
        args += ["--conversation", conversation]
    if seed:
        assert os.environ.get("MATOU_TEST_AGY_SANDBOX") == str(root)
        assert not (root / "profile").exists() and root.name == "workspace"
        args = args[3:]  # the integration test already runs under sandbox-exec
    with subprocess.Popen(args, env=env, cwd=root, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            if turn == "BUSY":
                assert pending.wait(10), "No in-flight request"
                proc.terminate()
            stdout, stderr = proc.communicate(timeout=12)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            release.set()
    events = [json.loads(line) for line in stdout.splitlines()]
    ids = [e.get("conversation_id") for e in events if e.get("event") == "init"]
    assert len(ids) == 1 and ids[0] and (not conversation or conversation == ids[0]), (turn, ids, stderr[:220])
    assert requests, "Expected a local request"
    route, path, markers, keys = requests[-1]
    print(turn, proc.returncode, "same-id" if conversation else "initial", route, path, markers, flush=True)
    expected = "gateway" if gateway else ("alternate" if paired else "api")
    model = "/astra:" if gateway else (f"/{alternate}:" if paired else "/gemini-")
    if effort_probe:
        model = f"/{effort_model}:"
        assert levels == [turn if turn != "DEFAULT" else "HIGH"], levels
        print("verified thinkingLevel", levels[0], flush=True)
    assert all(r == expected and model in p for r, p, _, _ in requests)
    if paired or effort_probe:
        assert all(k == [expected] for _, _, _, k in requests), "Unexpected gateway authentication"
    assert "REQUEST_" + turn in markers
    assert set(completed).issubset(markers)
    if turn in ("BUSY", "FAIL"):
        assert proc.returncode or any(e.get("result", {}).get("is_error") for e in events)
    else:
        assert proc.returncode == 0 and ("REPLY_" + turn).encode() in stdout
        completed.extend(["REQUEST_" + turn, "REPLY_" + turn])
    return ids[0]


def verify_idle_resume(root, conversation, gateway):
    """Check status before the next user turn. Never submit a prompt or approve a dialog."""
    import fcntl
    import pty
    import select
    import struct
    import termios
    import time
    model = "astra" if gateway else "orbit"
    path = root / ("status-" + model)
    settings = root / "settings.json"
    settings.write_text(json.dumps({"statusLine": {
        "type": "command", "command": 'cat > "$STATUS_PATH"', "stack_with_default": False,
    }}))
    env = dict(HOME=str(root), TMPDIR=str(root), TERM="xterm-256color", PATH="/usr/bin:/bin",
               STATUS_PATH=str(path), AGY_LLM_GATEWAY_URL=gw if gateway else api,
               AGY_LLM_GATEWAY_API_KEY="fake-gateway" if gateway else "fake-alternate",
               AGY_LLM_GATEWAY_MODELS=model)
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 110, 0, 0))
    args = ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)"
            '(allow network* (local ip "localhost:*")(remote ip "localhost:*"))',
            executable, "--gemini_dir", str(root / "profile"), "--settings", str(settings),
            "--model", model, "--conversation", conversation]
    count = len(requests)
    with subprocess.Popen(args, env=env, cwd=root, stdin=slave, stdout=slave,
                          stderr=slave, start_new_session=True) as proc:
        try:
            deadline = time.monotonic() + 7
            observed = None
            while time.monotonic() < deadline and proc.poll() is None:
                if select.select([master], [], [], .2)[0]:
                    if b"\x1b[6n" in os.read(master, 16384):
                        os.write(master, b"\x1b[1;1R")  # terminal cursor position only
                if not path.exists():
                    continue
                try:
                    data = json.loads(path.read_text())
                except json.JSONDecodeError:
                    continue
                observed = (data.get("session_id") == conversation, data.get("conversation_id") == conversation,
                            (data.get("model") or {}).get("id"), data.get("agent_state"))
                if observed[:3] == (True, True, model):
                    print("idle resume", model, "both IDs match", flush=True)
                    break
            else:
                raise AssertionError(("status unconfirmed", observed))
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait()
            os.close(master)
            os.close(slave)
    assert len(requests) == count, "Unexpected model request during resume"


if __name__ == "__main__":
    if sys.platform != "darwin" or not __debug__:
        sys.exit("Requires macOS sandbox-exec and enabled assertions")
    executable = Path(sys.argv[1]).resolve(strict=True)
    effort_probe = sys.argv[2:] == ["--effort"]
    paired = sys.argv[2:] in (["--gateways"], ["--seed"])
    api, gw = server("alternate" if paired else "api"), server("gateway")
    tags, completed = [], []
    pending, release = Event(), Event()
    conversation = None
    if sys.argv[2:] == ["--seed"]:
        turn = "ONE"
        tags, requests = ["REQUEST_ONE"], []
        print(run(Path.cwd(), False, None, seed=True))
        sys.exit(0)
    target = Path(__file__).resolve().parents[1] / "target"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target) as directory:
        if effort_probe:
            for effort_model in ("gemini-4-neon", "gemini-4-carbon", "gemini-4-argon",
                                 "gemini-4-hydrogen", "gemini-4-flash", "gemini-3.1-pro-preview"):
                conversation = None
                tags, completed = [], []
                case = Path(directory) / effort_model
                case.mkdir()
                turns = ["LOW", "MEDIUM", "HIGH"]
                if effort_model == "gemini-4-neon":
                    turns.insert(0, "DEFAULT")
                for turn in turns:
                    tags.extend(["REQUEST_" + turn, "REPLY_" + turn])
                    requests, levels = [], []
                    conversation = run(case, True, conversation)
            sys.exit(0)
        for turn, gateway in [("ONE", False), ("TWO", True), ("THREE", False),
                              ("BUSY", False), ("FAIL", True), ("BACK", False)]:
            tags.extend(["REQUEST_" + turn, "REPLY_" + turn])
            requests = []
            release.clear()
            conversation = run(Path(directory), gateway, conversation)
        if paired:
            verify_idle_resume(Path(directory), conversation, True)
            verify_idle_resume(Path(directory), conversation, False)
