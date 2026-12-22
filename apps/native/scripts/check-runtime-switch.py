"""macOS stock CLI through Matou JSON commands. Only disposable homes and loopback.

Build matou-native-runtime first. Supply the node installation that owns the CLI:
  python3 -B check-runtime-switch.py codex /path/to/bin/node [--same-provider | --same-model]
  python3 -B check-runtime-switch.py dsh /path/to/bin/node [--silent] [--same-provider | --same-model]
--silent sets recapOnOpen=false only in the disposable home. Without it the DSH
history test checks refusal, since an automatic recap could transmit history.
"""

import json, os, queue, subprocess, sys, tempfile, threading, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from dsh_idle_fixture import prepare

if not __debug__ or sys.platform != "darwin":
    sys.exit("requires macOS and assertions")
agent = sys.argv[1]
assert agent in ("codex", "dsh")
codex = agent == "codex"
thinking = "--thinking" in sys.argv
same = "--same-provider" in sys.argv
same_model = "--same-model" in sys.argv
assert sum((same,same_model,thinking))<=1
assert set(sys.argv[3:]) <= {"--silent", "--same-provider", "--same-model", "--thinking"}
native = Path(__file__).resolve().parents[1]
runtime = native / "target/debug/matou-native-runtime"
node = Path(sys.argv[2]).resolve(strict=True)
modules = node.parents[1] / "lib/node_modules"
package = modules / ("@openai/codex" if codex else "@deepseek-ai/dsh")
binary = (
    next(package.glob("node_modules/@openai/codex-darwin-arm64/vendor/*/bin/codex"))
    if codex
    else node
)
# Keep runtime.sock below macOS sun_path. Only this disposable workspace is writable.
temporary = tempfile.TemporaryDirectory(prefix="mt-switch-", dir="/private/tmp")
root = Path(temporary.name).resolve()
home, cwd = root / "h", root / "w"
home.mkdir()
(root / "package.json").write_text('{"name":"test","private":true}')
(root / "tmp").mkdir()
cwd.mkdir()
(cwd / ".git").mkdir()
(home / ".zshrc").write_text('PROMPT="test> "')
(home / ".codex").mkdir()
(home / ".codex/config.toml").write_text(
    f'check_for_update_on_startup=false\n[projects."{cwd}"]\ntrust_level="trusted"\n'
)
if not codex:
    prepare(root, package)
    if "--silent" in sys.argv:
        (home / ".dsh-tui").mkdir()
        (home / ".dsh-tui/settings.json").write_text(
            '{"version":1,"values":{"recapOnOpen":false}}'
        )
print(
    agent,
    json.loads((package / "package.json").read_text())["version"],
    sys.platform,
    sys.argv[3:],
)
hits = []
requests = []
lock = threading.Lock()


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        data = json.dumps(b.get("input", b.get("messages")))
        title = (
            "Generate a concise, single-line task title" in data
            if codex
            else b["messages"][0]["content"].startswith(
                "Create a concise title for an AI coding-assistant session"
            )
        )

        markers = [
            s
            for s in ("TEST_ONE", "TEST_TWO", "TEST_THREE", "ANSWER_1", "ANSWER_2")
            if s in data
        ]
        hit = (
            self.server.side,
            b["model"],
            (
                (b.get("reasoning") or {}).get("effort")
                if codex and not thinking
                else b.get("reasoning_effort")
            ),
            markers,
            self.headers.get("Authorization") == "Bearer fake-" + self.server.side,
        )
        if thinking and not title:
            if b.get("thinking", {}).get("type") == "disabled":
                assert "reasoning_effort" not in b
                hit = (*hit[:2], "none", *hit[3:])
            else:
                assert b.get("thinking", {}).get("type") == "enabled" and hit[2] in (
                    "low",
                    "high",
                    "max",
                )
        with lock:
            print(f"{'title' if title else 'request'} {hit}", flush=True)
            requests.append(hit)
            if not title:
                hits.append(hit)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        answer = '{"title":"Sample"}' if title else "ANSWER_" + str(len(hits))
        if codex and not thinking:
            item = dict(
                type="message",
                role="assistant",
                id="msg_" + str(time.time_ns()),
                content=[dict(type="output_text", text=answer)],
            )
            response = dict(
                id="resp_" + str(time.time_ns()),
                status="completed",
                output=[item],
                usage=dict(input_tokens=80, output_tokens=5, total_tokens=85),
            )
            for event in [
                dict(type="response.created", response=dict(id=response["id"])),
                dict(type="response.output_item.done", item=item),
                dict(type="response.completed", response=response),
            ]:
                self.wfile.write(
                    (
                        "event: "
                        + event["type"]
                        + "\ndata: "
                        + json.dumps(event)
                        + "\n\n"
                    ).encode()
                )
        else:
            for delta, finish in [
                (dict(role="assistant", content=answer), None),
                ({}, "stop"),
            ]:
                obj = dict(
                    id="chatcmpl-test",
                    object="chat.completion.chunk",
                    created=1,
                    model=b["model"],
                    usage=dict(prompt_tokens=80, completion_tokens=5, total_tokens=85),
                    choices=[dict(index=0, delta=delta, finish_reason=finish)],
                )
                self.wfile.write(("data: " + json.dumps(obj) + "\n\n").encode())
            self.wfile.write(b"data: [DONE]\n\n")


ports = {}
for side in "AB":
    server = ThreadingHTTPServer(("127.0.0.1", 0), Mock)
    server.side = side
    ports[side] = server.server_port
    threading.Thread(target=server.serve_forever, daemon=True).start()
quote = lambda p: json.dumps(str(p))
policy = f"""(version 1)(allow default)(deny network*)
(allow network-outbound (remote ip "localhost:*"))
(allow network-bind network-inbound (local ip "localhost:*"))
(allow network* (local unix-socket (subpath {quote(root)})))
(deny mach-lookup (global-name "com.apple.securityd"))
(deny file-read* (subpath {quote(Path.home())}))
(allow file-read* (subpath {quote(root)}) (literal {quote(binary)}) (subpath {quote(package)}) (literal {quote(runtime)}) (subpath {quote(native/'runtime/control-assets')}))
(deny file-write*)(allow file-write* (subpath {quote(root)})(literal "/dev/null")(regex #"^/dev/(tty|pty|ptmx)"))"""
for path in [
    root,
    binary,
    package,
    modules / "@deepseek-harness-tui/dsh-tui",
    runtime,
    native / "runtime/control-assets",
]:
    for parent in path.parents:
        policy += f"(allow file-read-metadata (literal {quote(parent)}))"
if not codex:
    policy += (
        f'(allow file-read* (subpath {quote(modules/"@deepseek-harness-tui/dsh-tui")}))'
    )
    shim = root / "dsh-bin"
    shim.write_text(
        f'#!/bin/sh\nexec "{binary}" "{package}/lib/bin.js" "$@" 2>>"{root}/err"\n'
    )
    shim.chmod(0o700)
    binary = shim
env = dict(
    HOME=str(home),
    TMPDIR=str(root / "tmp"),
    PATH=f"{root}:/usr/bin:/bin:/usr/sbin:/sbin",
    TERM="xterm-256color",
    SHELL="/bin/zsh",
    LANG="en_US.UTF-8",
    DSH_HOME=str(root / "dsh"),
    MATOU_CODEX_COMMAND=str(binary),
    MATOU_DSH_COMMAND=str(binary),
)

p = subprocess.Popen(
    [
        "/usr/bin/sandbox-exec",
        "-p",
        policy,
        runtime,
        "--data-root",
        root / "d",
        "--workspace",
        cwd,
        "--shell-home",
        home,
        "--shell",
        "/bin/zsh",
    ],
    env=env,
    cwd=cwd,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
)
events = queue.Queue()


def read():
    for line in p.stdout:
        events.put(json.loads(line).get("Event"))
    events.put("EOF")


threading.Thread(target=read, daemon=True).start()


def write(o):
    p.stdin.write(json.dumps(o).encode() + b"\n")
    p.stdin.flush()


def send(cmd, **params):
    write({"Command": {cmd: params}})


def wait(test, timeout=16):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        e = events.get(timeout=end - time.monotonic())
        if e == "EOF":
            raise RuntimeError("runtime stopped")
        if not isinstance(e, dict):
            continue
        if "Frame" in e:
            f = e["Frame"]
            send("Applied", session_id=f["session_id"], sequence=f["sequence"])
            (root / "screen.json").write_text(json.dumps(f["screen"]))
        if "Diagnostic" in e:
            print(e["Diagnostic"])
        r = test(e)
        if r is not None:
            return r
    raise TimeoutError


counter = 0


def request(cmd, blocked=False, **args):
    global counter
    counter += 1
    send(cmd, request_id=counter, **args)

    def check(e):
        g = e.get("Graph", {})
        for r in [
            g.get("providerSettingsResult") or {},
            *g.get("agentModelResults", []),
        ]:
            if r.get("requestId") == counter and r.get("state") not in (
                "switching",
                "restoring-original",
            ):
                if blocked:
                    assert r.get("state") == "blocked", r
                else:
                    assert not r.get("error"), r.get("error")
                return r

    return wait(check, 40)


def run():
    write({"Hello": {"version": 3}})
    sid = wait(lambda e: e.get("Ready", {}).get("graph", {}).get("focusedSessionId"))
    rows = []
    models = ["gpt-5.4", "gpt-5.4" if same_model else "gpt-5.3-codex"]
    if thinking:
        models = ["new-vendor-a", "new-vendor-b"]
    for side, model, level in zip("AB", models, ["low", "high"]):
        if not same or side == "A":
            catalog = dict(
                protocol=(
                    "openai-responses"
                    if codex and not thinking
                    else "openai-completions"
                ),
                models=[
                    dict(id=value, contextWindow=258400)
                    for value in (models if same else [model])
                ],
            )
            provider = request(
                "SaveProvider",
                input=dict(
                    cli="claude-code",
                    name="Local " + side,
                    model=model,
                    endpoint=f"http://127.0.0.1:{ports[side]}/v1",
                    apiKey="fake-" + side,
                    modelMetadata=[
                        (
                            dict(
                                id=m["id"],
                                supportedEfforts=["low", "high", "max"],
                                thinkingTypes=["disabled", "enabled"],
                            )
                            if thinking
                            else dict(
                                id=m["id"], supportedEfforts=["low", "medium", "high"]
                            )
                        )
                        for m in catalog["models"]
                    ],
                    agentCatalogs={"dsh" if thinking else agent: catalog},
                ),
            )["provider"]
        rows.append(
            dict(
                target=dict(
                    source="claude-code", providerId=provider["id"], model=model
                ),
                effort=level,
                contextWindow=128000,
            )
        )
    revision = request("GetProviderSettings")["snapshot"]["revision"]
    request(
        "SaveAgentAllocation",
        agent=agent,
        draft=False,
        revision=revision,
        allocation=dict(rows=rows, defaultIndex=0),
    )

    def type_text(s):
        send("Input", session_id=sid, bytes=list(s.encode()), defer_ordering=False)

    type_text(agent + "\r")

    def inspect(existing=False):
        for _ in range(45):
            time.sleep(0.35)
            m = request("InspectAgentModels", session_id=sid)
            if (
                m.get("workStatus") == "idle"
                and bool(m.get("bindingId"))
                and bool(m.get("freshCard")) != existing
                and (m.get("effortOptions") or m.get("autoRecapUnverified"))
            ):
                return m
        raise AssertionError(m)

    m = inspect()

    def permission(mode):
        nonlocal m
        count = len(hits)
        send("SetProviderPermissionMode", session_id=sid, mode=mode)
        replies = wait(
            lambda e: e.get("Graph", {}).get("providerPermissionModeResults") or None
        )
        (reply,) = [r for r in replies if r["sessionId"] == sid]
        assert reply["permissionMode"] == mode and not reply.get("error"), reply.get(
            "error"
        )
        after = inspect(True)
        for key in ("bindingId", "current", "currentEffort", "default"):
            assert after[key] == m[key], key
        assert after["runId"] != m["runId"] and len(hits) == count
        (history,) = (home / ".codex/sessions").rglob("*.jsonl")
        events = [
            json.loads(line)["payload"] for line in history.read_text().splitlines()
        ]
        applied = [e for e in events if e.get("type") == "thread_settings_applied"][-1]
        assert applied["thread_id"] == history.stem[-36:]
        settings = applied["thread_settings"]
        assert (
            settings["model"] == m["model"]
            and settings["reasoning_effort"] == m["currentEffort"]
        )
        assert (
            settings["active_permission_profile"]["id"]
            == {"readOnly": ":read-only", "askForApproval": ":workspace"}[mode]
        )
        assert (
            settings["approvals_reviewer"] == "user"
            and settings["approval_policy"] == "on-request"
        )
        m = after
        print("verified permission restart", mode, m["model"], m["currentEffort"])

    chosen = {}
    def switch(index, level=None):
        nonlocal m
        n = len(hits)
        target = rows[index]["target"]
        params = dict(
            session_id=sid,
            run_id=m["runId"],
            binding_id=m["bindingId"],
            revision=m["revision"],
            target=target,
        )
        if os.getenv("MATOU_TEST_DESKTOP_BIN"):
            from footer_driver import click

            cmd, args = click(m, target, level)
            r = request(cmd, **args)
        else:
            r = (
                request("SetSessionEffort", role=None, level=level, **params)
                if level
                else request("ConfirmAgentModelSwitch", **params)
            )
        print("switch", target["model"], level or chosen.get(index, rows[index]["effort"]), r["state"])
        assert r["state"] == "switched", r
        after = inspect(not m.get("freshCard"))
        if level is not None:
            chosen[index] = level
        assert after["current"] == target and after["currentEffort"] == chosen.get(
            index, rows[index]["effort"]
        ), after
        assert after["default"] == rows[0]["target"] and len(hits) == n
        if not m.get("freshCard"):
            assert after["bindingId"] == m["bindingId"]
        m = after

    print("empty", m["model"], m["currentEffort"])
    original = m
    switch(1)
    request(
        "ConfirmAgentModelSwitch",
        blocked=True,
        session_id=sid,
        run_id=original["runId"],
        binding_id=original["bindingId"],
        revision=original["revision"],
        target=rows[0]["target"],
    )
    assert inspect()["runId"] == m["runId"]
    if thinking:
        assert m["effortOptions"] == ["none", "low", "high", "max"], m.get(
            "effortOptions"
        )
    switch(1, "none" if thinking else "medium")
    assert requests == []
    print("stale command blocked, zero requests before first turn")
    if not codex:
        time.sleep(1)
        type_text(chr(27))
        time.sleep(0.7)
    if thinking:
        for i, level in enumerate(["none", "low", "high", "max"]):
            if i:
                switch(1, level)
            assert m["currentEffort"] == level and len(hits) == i
            type_text(["TEST_ONE", "TEST_TWO", "TEST_THREE", "TEST_FOUR"][i])
            time.sleep(0.55)
            type_text(chr(13))
            m = inspect(True)
            assert (
                len(hits) == i + 1
                and hits[-1][:3] == ("B", models[1], level)
                and hits[-1][-1]
            )
            if i:
                assert "ANSWER_1" in hits[-1][3]
        print("PASS off and three distinct levels")
        return
    for i, tag in enumerate(["TEST_ONE", "TEST_TWO", "TEST_THREE"]):
        if codex and not same and not same_model and i:
            permission("readOnly" if i == 1 else "askForApproval")
        if i:
            switch(0 if i == 1 else 1)
        if i == 1:
            switch(0, "high")
        assert len(hits) == i
        type_text(tag)
        time.sleep(0.55)
        type_text(chr(13))
        m = inspect(True)
        print(
            "after turn", i + 1, m.get("model"), m.get("currentEffort"), m.get("reason")
        )
        assert len(hits) == i + 1
        side, model, level, markers, key = hits[-1]
        assert (
            key
            and side == ("AAA" if same else "BAB")[i]
            and model == models[int(i != 1)]
            and level == ["medium", "high", "medium"][i]
        )
        assert tag in markers and (
            not i or ("TEST_ONE" in markers and "ANSWER_1" in markers)
        )
        if i == 2:
            assert "TEST_TWO" in markers and "ANSWER_2" in markers
        if m.get("autoRecapUnverified"):
            assert not codex and "--silent" not in sys.argv
            request(
                "ConfirmAgentModelSwitch",
                blocked=True,
                session_id=sid,
                run_id=m["runId"],
                binding_id=m["bindingId"],
                revision=m["revision"],
                target=rows[0]["target"],
            )
            assert inspect(True)["runId"] == m["runId"] and len(hits) == 1
            print("PASS history blocked by auto recap")
            return
    print("PASS")


try:
    run()
finally:
    p.stdin.close()
    p.wait(timeout=12)
    temporary.cleanup()
