"""macOS: run the installed Claude Code via Matou against a disposable Messages server."""

import sys
from footer_driver import click

if sys.platform != "darwin" or not __debug__:
    sys.exit("requires macOS and assertions")
import json, os, threading, tempfile, time, shutil, subprocess, http.server, queue, pathlib

rt = pathlib.Path(__file__).resolve().parents[1] / "target/debug/matou-native-runtime"
cli = shutil.which("claude")
q = queue.Queue()
hits = []
screen = []
permissions = queue.Queue()


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        b = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if self.headers.get("x-claude-code-request-class") == "main":
            hits.append(
                (
                    b["model"],
                    b.get("output_config", {}).get("effort"),
                    json.dumps(b["messages"]),
                    b.get("thinking", {}).get("type"),
                )
            )
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def emit(kind, **kw):
            self.wfile.write(
                (
                    "event: "
                    + kind
                    + "\ndata: "
                    + json.dumps(dict(type=kind, **kw))
                    + "\n\n"
                ).encode()
            )

        emit(
            "message_start",
            message=dict(
                id="msg_mock_" + str(len(hits)),
                type="message",
                role="assistant",
                model=b["model"],
                content=[],
                stop_reason=None,
                usage=dict(input_tokens=10, output_tokens=1),
            ),
        )
        emit("content_block_start", index=0, content_block=dict(type="text", text=""))
        emit(
            "content_block_delta",
            index=0,
            delta=dict(type="text_delta", text="REPLY_" + str(len(hits))),
        )
        emit("content_block_stop", index=0)
        emit(
            "message_delta",
            delta=dict(stop_reason="end_turn"),
            usage=dict(output_tokens=3),
        )
        emit("message_stop")


with tempfile.TemporaryDirectory(dir="/private/tmp") as t:
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    env = {
        "HOME": t,
        "TMPDIR": t,
        "PATH": os.path.dirname(cli) + ":/usr/bin:/bin",
        "MATOU_CLAUDE_COMMAND": cli,
        "MATOU_DISABLE_LIVE_EGRESS": "1",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "DISABLE_AUTOUPDATER": "1",
        "SHELL": "/bin/zsh",
    }
    d = pathlib.Path(t)
    w = d / "work"
    w.mkdir()
    data = d / "data"
    data.mkdir()
    (d / ".claude.json").write_text(
        json.dumps(
            {
                "hasCompletedOnboarding": True,
                "theme": "dark",
                "projects": {str(w): {"hasTrustDialogAccepted": True}},
            }
        )
    )
    (data / "provider-config.json").write_text(
        json.dumps(
            {
                "version": 1,
                "revision": 2,
                "activeProviderIds": {"claude-code": "test"},
                "providers": {
                    "claude-code": [
                        {
                            "id": "test",
                            "cli": "claude-code",
                            "name": "Fixture",
                            "model": "sonnet" if "--mapped" in sys.argv else "deepseek-flash",
                            "reasoningEffort": "high" if "--mapped" in sys.argv else (
                                "low" if "--defaults" in sys.argv else "follow"
                            ),
                            "apiKey": "fixture-only",
                            "endpoint": "http://127.0.0.1:" + str(srv.server_port),
                            "modelMapping": {
                                "opus": "deepseek-v4-pro", "sonnet": "deepseek-flash",
                                "haiku": "deepseek-flash",
                            } if "--mapped" in sys.argv else dict.fromkeys(
                                ["opus", "sonnet", "haiku"], "deepseek-flash"
                            ),
                            "effortMapping": {
                                "opus": "max", "sonnet": "low", "haiku": "none",
                            } if "--mapped" in sys.argv else dict.fromkeys(
                                ["opus", "sonnet", "haiku"], "follow"
                            ),
                            "modelMetadata": [
                                {
                                    "id": m,
                                    "contextWindow": 1048576,
                                    "supportedEfforts": ["low", "high", "max"],
                                    "thinkingTypes": ["enabled", "disabled"],
                                }
                                for m in ["deepseek-flash", "deepseek-v4-pro"]
                            ],
                        }
                    ]
                },
            }
        )
    )
    cmd = [
        "sandbox-exec",
        "-p",
        '(version 1)(allow default)(deny network*)(allow network* (local unix-socket (subpath "'
        + t
        + '"))(local ip "localhost:*")(remote ip "localhost:*"))(deny mach-lookup (global-name "com.apple.securityd"))',
        str(rt),
        "--data-root",
        str(data),
        "--workspace",
        str(w),
        "--shell-home",
        t,
        "--shell",
        "/bin/zsh",
    ]
    p = subprocess.Popen(
        cmd,
        cwd=t,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )

    input_lock = threading.Lock()
    delivered = []
    states = []

    def send(obj):
        with input_lock:
            if p.stdin.closed:
                return
            p.stdin.write(json.dumps(obj).encode() + b"\n")
            p.stdin.flush()

    def read():
        for l in p.stdout:
            ev = json.loads(l).get("Event", {})
            if not isinstance(ev, dict):
                continue
            if "Frame" in ev:
                f = ev["Frame"]
                screen[:] = ["".join(c.get("text", " ") for c in f["screen"]["cells"])]
                if "--stress" in sys.argv:
                    delivered.append(("Select model" in screen[0], "s to use this session only" in screen[0]))
                send(
                    {
                        "Command": {
                            "Applied": {
                                "session_id": f["session_id"],
                                "sequence": f["sequence"],
                            }
                        }
                    }
                )
                continue
            if "Ready" in ev:
                q.put(ev["Ready"]["hierarchy"]["session"]["id"])
            for node in ev.get("Graph", {}).get("nodes", []):
                if node.get("currentMode") == "claude-code":
                    state = (node.get("workStatus"), bool(node.get("checkingInput")))
                    if not states or states[-1]!=state:
                        states.append(state)
            for res in ev.get("Graph", {}).get("providerPermissionModeResults", []):
                permissions.put(res)
            for res in ev.get("Graph", {}).get("agentModelResults", []):
                q.put(res)

    threading.Thread(target=read, daemon=True).start()
    try:
        send({"Hello": {"version": 3}})
        sid = q.get(timeout=6)

        def call(name, **args):
            send({"Command": {name: dict(session_id=sid, **args)}})

        def inp(s):
            call("Input", bytes=list(s.encode()), defer_ordering=False)

        def wait_for(check):
            end = time.monotonic() + 18
            while time.monotonic() < end:
                v = check()
                if v:
                    return v
                time.sleep(0.15)
            raise TimeoutError("Claude did not confirm the expected state")

        wait_for(lambda: screen)
        if "--role-edits" in sys.argv:
            import sqlite3
            assignments = {
                role: dict(providerId="test", model=model, effort=effort)
                for role, model, effort in [
                    ("opus", "deepseek-flash", "low"),
                    ("sonnet", "deepseek-v4-pro", "high"),
                    ("fable", "deepseek-flash", "follow"),
                    ("haiku", "deepseek-flash", "follow"),
                ]
            }
            db = sqlite3.connect(data / "matou.sqlite")
            with db:
                db.execute("insert or replace into preferences values(?,?,?)",
                           ("agent.modelPreferences", json.dumps(dict(contextWindows={}, compaction=dict(mode="follow",effort="follow"),claudeRoleAssignments=assignments)), 1))
            db.close()
        inp("claude\r")
        wait_for(
            lambda: "Do you want to use this API key?" in screen[0]
            or "deepseek-flash with" in screen[0]
        )
        if "Do you want to use this API key?" in screen[0]:
            inp("\x1b[A\r")
        counter = 0

        def request(cmd, **args):
            global counter
            counter += 1
            send({"Command": {cmd: dict(request_id=counter, **args)}})
            m = q.get(timeout=15)
            while m.get("state") in ("switching", "restoring-original"):
                m = q.get(timeout=30)
            assert m["requestId"] == counter and not m.get("error"), m.get("state")
            return m

        def inspect():
            m = request("InspectAgentModels", session_id=sid)
            return m if m.get("liveModel") and m.get("workStatus") == "idle" else None

        if "--role-edits" in sys.argv:
            def at(role, level):
                def read_menu():
                    m = request("InspectAgentModels", session_id=sid)
                    return m if (m.get("workStatus") == "idle" and m.get("currentRole") == role
                                 and m.get("currentEffort") == level) else None
                return wait_for(read_menu)

            def ask(marker, role, level):
                n = len(hits)
                if n:
                    at(role, level)
                inp(marker + "\r")
                wait_for(lambda: len(hits) == n+1 and f"REPLY_{n+1}" in screen[0])
                m = at(role, level)
                model, strength, history, thinking = hits[n]
                assert marker in history and model == m["current"]["model"]
                assert ("none" if thinking == "disabled" else strength) == level
                print(marker, role, model, level, "verified")

            def choose(level, expected):
                m = at("opus", level)
                name, args = click(m, m["current"], expected)
                assert request(name, **args)["state"] == "effort-set"

            def model_menu():
                inp("/model")
                time.sleep(.3)
                inp("\r")
                wait_for(lambda: "Select model" in screen[0] and "Low effort" in screen[0])

            wait_for(lambda: "matou-role/opus with low effort" in screen[0])
            ask("INITIAL", "opus", "low")
            assignments["opus"]["effort"] = "max"
            send({"Command": {"SetClaudeRoleAssignments": dict(request_id=1000, assignments=assignments)}})
            time.sleep(.75)
            ask("OLD_CARD", "opus", "low")
            choose("low", "none")
            ask("DISABLED", "opus", "none")
            model_menu()
            inp("\r")
            wait_for(lambda: "Select model" not in screen[0])
            ask("NATIVE_RESELECT", "opus", "low")
            choose("low", "none")
            choose("none", "low")
            ask("FOOTER_RESELECT", "opus", "low")
            choose("low", "none")
            inp("/effort low")
            time.sleep(.3)
            inp("\r")
            wait_for(lambda: "Change effort level?" in screen[0] or "Set effort level to low" in screen[0])
            if "Change effort level?" in screen[0]:
                inp("\r")
            ask("EFFORT_RESELECT", "opus", "low")
            model_menu()
            for key in ["\x1b[B"] * 2 + ["\x1b[C"] * 4:
                inp(key)
                time.sleep(.2)
            wait_for(lambda: "Max effort" in screen[0])
            inp("s")
            wait_for(lambda: "Switch model?" in screen[0])
            inp("\r")
            ask("NATIVE_BOTH", "sonnet", "max")
            print("PASS")
            sys.exit(0)
        menu = wait_for(inspect)
        if "--follow-first" in sys.argv:
            inp("FOLLOW_BASE\r")
            wait_for(lambda: hits and "REPLY_1" in screen[0])
            baseline = hits[0][1]
            assert baseline in ("high", "max"), baseline
            for model, level, expected in [
                ("deepseek-flash", "low", "low"),
                ("deepseek-v4-pro", None, baseline),
                ("deepseek-flash", None, "low"),
            ]:
                m = wait_for(inspect)
                cmd, args = click(m, {**m["current"], "model": model}, level)
                assert cmd == "SwitchClaudeInPlace"
                request(cmd, **args)
                after = wait_for(inspect)
                assert after["currentEffort"] == expected, (model, after.get("currentEffort"))
                n = len(hits)
                inp(f"FOLLOW_{n}\r")
                wait_for(lambda: len(hits) > n and f"REPLY_{n + 1}" in screen[0])
                assert hits[-1][:2] == (model, expected), hits[-1][:2]
                print(model, expected)
            print("PASS first visit uses original native effort")
            sys.exit(0)
        if "--defaults" in sys.argv or "--mapped" in sys.argv:
            assert menu["currentEffort"] == "low", menu.get("currentEffort")
            inp("INITIAL_LEVEL\r")
            wait_for(lambda: hits and "REPLY_1" in screen[0])
            assert hits[0][:2] == ("deepseek-flash", "low"), hits[0][:2]
            print("PASS initial footer and request agree on low")
            sys.exit(0)
        if "--local" in sys.argv:
            for command in ["/model", "/status", ""]:
                states.clear()
                if command:
                    inp(command)
                    time.sleep(.3)
                inp("\r")
                if command:
                    time.sleep(.55)
                    if command == "/model":
                        assert "Select model" in screen[0]
                    inp("\x1b")
                start = time.monotonic()
                if not command:
                    wait_for(lambda: any(pending for _, pending in states))
                after = wait_for(inspect)
                delay = time.monotonic() - start
                print(command or "empty", round(delay,3), states, flush=True)
                assert delay <= 1.5 and not hits and after["runId"] == menu["runId"]
                assert all(status != "running" for status, _ in states)
            states.clear()
            inp("TEST_1")
            time.sleep(.3)
            inp("\r")
            wait_for(lambda: hits and "REPLY_1" in screen[0])
            wait_for(inspect)
            print("real turn", states)
            assert any(status=="running" for status,_ in states) and states[-1]==("idle", False)
            print("PASS local commands and real turn")
            sys.exit(0)
        if "--interrupt" in sys.argv:
            inp("UNSENT_TEST")
            wait_for(lambda:"UNSENT_TEST" in screen[0])
            model = "deepseek-v4-pro"
            for action in ["Input","Resize"]:
                current = wait_for(inspect)
                cmd, args = click(current, {**current["current"], "model":model})
                assert cmd == "SwitchClaudeInPlace"
                other = dict(bytes=[13],defer_ordering=False) if action=="Input" else dict(cols=53,rows=30,cell_width_px=8,cell_height_px=18)
                counter+=1
                with input_lock:
                    p.stdin.write(("".join(json.dumps({"Command":v})+"\n" for v in [
                        {cmd:dict(request_id=counter,**args)}, {action:dict(session_id=sid,**other)}
                    ])).encode())
                    p.stdin.flush()
                result=q.get(timeout=5)
                assert result["requestId"]==counter and result["state"]=="blocked", result.get("state")
                time.sleep(.5)
                assert "UNSENT_TEST" in screen[0] and "Select model" not in screen[0] and not hits
                after = wait_for(inspect)
                assert after["runId"]==menu["runId"] and after["current"]==menu["current"]
                print(action,"PASS safe interruption, no submission or restart")
            sys.exit(0)
        if "--stress" in sys.argv:
            import statistics
            call("Resize",cols=52,rows=33,cell_width_px=8,cell_height_px=18)
            before = (data / "provider-config.json").read_bytes()
            inp("中文草稿ABC")
            time.sleep(.3)
            inp("\x1b[D\x1b[D")
            wait_for(lambda:"中文草稿ABC" in screen[0])
            durations = []
            start_index = len(delivered)
            for i in range(30):
                m = wait_for(inspect)
                model = "deepseek-v4-pro" if i%2==0 else "deepseek-flash"
                cmd, args = click(m, {**m["current"], "model":model})
                assert cmd == "SwitchClaudeInPlace"
                start = time.monotonic()
                result = request(cmd, **args)
                durations.append(round((time.monotonic()-start)*1000))
                assert result["state"] == "model-set"
                latest = wait_for(inspect)
                assert latest["current"]["model"] == model and latest["runId"] == menu["runId"]
                assert latest["bindingId"] == menu["bindingId"] and not hits
                wait_for(lambda:"中文草稿ABC" in screen[0])
                print("turn",i+1,model,durations[-1],"ms")
            assert (data / "provider-config.json").read_bytes() == before
            inp("X")
            wait_for(lambda:"中文草稿AXBC" in screen[0])
            exposed = sum(any(item) for item in delivered[start_index:])
            print("footer frames",len(delivered)-start_index,"picker visible",exposed,"median ms",statistics.median(durations),"max ms",max(durations))
            assert exposed == 0 and not hits
            print("PASS 30 switches, draft, cursor, process and history identity")
            sys.exit(0)
        if "--in-place" in sys.argv:
            assert menu.get("nativePicker")
            config = (data / "provider-config.json").read_bytes()
            defaults = d / ".claude/settings.json"

            def preference():
                settings = json.loads(defaults.read_text()) if defaults.exists() else {}
                return settings.get("model"), settings.get("effortLevel")

            before = preference()
            for n, model in enumerate(["deepseek-v4-pro", "deepseek-flash", "deepseek-v4-pro"]):
                draft = "UNSENT_" + str(n)
                inp(draft)
                wait_for(lambda: draft in screen[0])
                expected_level = ["low", "max", "low"][n]
                for level in ([None, expected_level] if n < 2 else [None]):
                    m = wait_for(inspect)
                    assert m["runId"] == menu["runId"] and m["bindingId"] == menu["bindingId"]
                    target = {**m["current"], "model": model}
                    cmd, args = click(m, target, level)
                    assert cmd == "SwitchClaudeInPlace"
                    result = request(cmd, **args)
                    assert result["state"] == ("effort-set" if level else "model-set")
                    wait_for(lambda: draft in screen[0] and "Select model" not in screen[0])
                    after = wait_for(inspect)
                    assert after["current"] == target
                    if level:
                        assert after["currentEffort"] == level
                assert len(hits) == n and preference() == before and (data/"provider-config.json").read_bytes() == config
                inp("\r")
                wait_for(lambda: len(hits) > n and "REPLY_" + str(n+1) in screen[0])
                assert hits[n][:2] == (model,expected_level) and draft in hits[n][2], hits[n][:2]
                assert after["currentEffort"] == expected_level
                assert not n or ("UNSENT_0" in hits[n][2] and "REPLY_1" in hits[n][2])
                after = wait_for(inspect)
                assert after["runId"] == menu["runId"] and after["bindingId"] == menu["bindingId"]
                print("verified", model, expected_level, "draft, history, defaults and original process")
            print("PASS")
            sys.exit(0)
        if "--command-only" in sys.argv:
            original = menu["bindingId"]
            inp("/model")
            time.sleep(0.4)
            inp("\r")
            wait_for(lambda: "Select model" in screen[0])
            inp("\r")
            wait_for(lambda: "Select model" not in screen[0])
            wait_for(lambda: any((d / ".claude/projects").rglob("*.jsonl")))
            time.sleep(1)
            menu = wait_for(inspect)
            assert menu["bindingId"] == original and not hits
            print("verified command-only transcript before first request")
        initial = menu["runId"]
        saved = (data / "provider-config.json").read_bytes()
        assert menu["effortOptions"] == ["none", "low", "high", "max"], menu.get(
            "effortOptions"
        )
        for i, (model, effort) in enumerate(
            [
                ("deepseek-v4-pro", "max"),
                ("deepseek-flash", "low"),
                ("deepseek-v4-pro", "high"),
            ]
            + (
                []
                if "--permissions" in sys.argv
                else [("deepseek-v4-pro", "none"), ("deepseek-v4-pro", "low")]
            ),
            1,
        ):
            target = {**menu["current"], "model": model}
            for level in [None, effort]:
                if level is None and menu["current"] == target:
                    continue
                if level and menu["currentEffort"] == level:
                    continue
                previous_binding = menu["bindingId"]
                cmd, args = click(menu, target, level)
                result = request(cmd, **args)
                live = cmd == "SwitchClaudeInPlace"
                expected = ("effort-set" if level else "model-set") if live else "switched"
                assert result["state"] == expected, result
                menu = wait_for(inspect)
                assert menu["current"] == target and (menu["runId"] == initial) == live, menu["current"]
                assert menu["bindingId"] == previous_binding
                initial = menu["runId"]
            assert len(hits) == i - 1 and menu["currentEffort"] == effort
            if "--permissions" in sys.argv:
                mode = ["acceptEdits", "plan", "manual"][i - 1]
                old_binding = menu["bindingId"]
                call("SetProviderPermissionMode", mode=mode)
                result = permissions.get(timeout=20)
                assert not result.get("error"), result.get("error")
                assert result["permissionMode"] == mode
                menu = wait_for(inspect)
                assert menu["runId"] != initial and menu["bindingId"] == old_binding
                assert menu["current"] == target and menu["currentEffort"] == effort, (
                    menu["current"]["model"],
                    menu["currentEffort"],
                )
                assert len(hits) == i - 1, "permission restart submitted a message"
                initial = menu["runId"]
                print("verified permission restart", mode, model, effort)
            # Inspect the actual stock picker without confirming a new default.
            inp("/model")
            time.sleep(0.35)
            inp("\r")
            wait_for(lambda: "Select model" in screen[0] and model + " ✔" in screen[0])
            if effort != "none":
                assert effort.title() + " effort" in screen[0], effort
            print("native /model", model, effort if effort != "none" else "no native off level")
            inp("\x1b")
            wait_for(lambda: "Select model" not in screen[0])
            inp("TEST_" + str(i))
            time.sleep(0.3)
            inp("\r")
            wait_for(lambda: len(hits) >= i and "REPLY_" + str(i) in screen[0])
            menu = wait_for(inspect)
            actual, strength, messages, thinking = hits[-1]
            assert actual == model
            if effort == "none":
                assert thinking == "disabled" and strength is None, (thinking, strength)
            else:
                assert strength == effort and thinking != "disabled", (
                    thinking,
                    strength,
                )
            assert all("TEST_" + str(n) in messages for n in range(1, i + 1)) and all(
                "REPLY_" + str(n) in messages for n in range(1, i)
            )
            assert (
                menu["current"] == target
                and menu["currentEffort"] == effort
                and menu["runId"] == initial
                and (data / "provider-config.json").read_bytes() == saved
            )
            print("verified", i, actual, strength, "native restart, history retained")
        if "--native" in sys.argv:
            # Only the disposable home receives the CLI's /effort default.
            for cmd, expected in [("/effort high", "deepseek-v4-pro"), ("/model", "deepseek-flash")]:
                inp(cmd)
                time.sleep(0.35)
                inp("\r")
                if cmd.startswith("/effort"):
                    wait_for(lambda: "Change effort level?" in screen[0] or "Set effort level to high" in screen[0])
                    if "Change effort level?" in screen[0]:
                        inp("\r")
                if cmd == "/model":
                    wait_for(lambda: "Select model" in screen[0])
                    inp("\x1b[A")
                    time.sleep(0.3)
                    inp("s")
                    wait_for(lambda: "Switch model?" in screen[0])
                    inp("\r")
                def selected():
                    m = request("InspectAgentModels", session_id=sid)
                    return m.get("current", {}).get("model") == expected and m.get("currentEffort") == "high"
                wait_for(selected)
                n = len(hits)
                inp("TEST_REVERSE")
                time.sleep(0.35)
                inp("\r")
                wait_for(lambda: len(hits) > n and "REPLY_" + str(n+1) in screen[0])
                assert hits[-1][:2] == (expected, "high"), hits[-1][:2]
                print("verified native change", cmd, expected, "high")
        print("PASS")
    finally:
        with input_lock:
            p.stdin.close()
        p.wait(timeout=10)
        srv.shutdown()
