#!/usr/bin/python3 -I
"""Private fixture interpreter. Forward only configuration traffic, never save frames."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import tempfile


def reason(data):
    data = data.lower()
    groups = {
        "permission": (
            "permission denied",
            "operation not permitted",
            "os error 1)",
            "os error 13)",
        ),
        "missing": ("no such file", "not found", "os error 2)"),
        "project": ("project root", "git root", "workspace root"),
        "dependency": ("executable", "dependency", "shell", "ripgrep"),
        "field": ("unknown field", "invalid type", "missing field"),
        "path": ("canonical", "absolute path", "working directory"),
        "config": ("config",),
    }
    return [
        name for name, patterns in groups.items() if any(p in data for p in patterns)
    ]


def check(condition):
    if not condition:
        raise ValueError()


def token(value):
    return isinstance(value, str) and re.fullmatch(
        r"[A-Za-z0-9_./:\[\]-]{1,256}", value
    )


def denied_kind(msg):
    if isinstance(msg, dict) and msg.get("type") == "control_request":
        r = msg.get("request")
        if isinstance(r, dict) and r.get("subtype") == "interrupt":
            return "deny-interrupt"
    return "deny-other"


def allow(msg, claude):
    if claude:
        check(
            set(msg) == {"type", "request_id", "request"}
            and msg["type"] == "control_request"
        )
        check(token(msg["request_id"]))
        r = msg["request"]
        op = r["subtype"]
        if op == "initialize":
            check(r == dict(subtype=op, hooks=None))
        elif op == "get_settings":
            check(r == dict(subtype=op))
        elif op == "set_model":
            check(set(r) == {"subtype", "model"} and token(r["model"]))
        elif op == "apply_flag_settings":
            check(
                set(r) == {"subtype", "settings"}
                and set(r["settings"]) == {"effortLevel"}
            )
            check(token(r["settings"]["effortLevel"]))
        else:
            raise ValueError()
        return op
    op = msg["method"]
    if op == "initialized":
        check(set(msg) == {"method"})
        return op
    check(
        set(msg) == {"id", "method", "params"}
        and (type(msg["id"]) is int or token(msg["id"]))
    )
    p = msg["params"]
    if op == "initialize":
        check(token(p["clientInfo"]["version"]))
        check(
            p
            == dict(
                clientInfo=dict(name="matou", version=p["clientInfo"]["version"]),
                capabilities=dict(experimentalApi=True),
            )
        )
    elif op == "thread/start":
        check(set(p) == {"cwd"} and Path(p["cwd"]).resolve() == Path.cwd())
    elif op == "skills/list":
        check(
            set(p) == {"cwds"}
            and len(p["cwds"]) == 1
            and Path(p["cwds"][0]).resolve() == Path.cwd()
        )
    elif op == "model/list":
        check(p == {} or (set(p) == {"cursor"} and token(p["cursor"])))
    elif op == "thread/read":
        check(
            set(p) == {"threadId", "includeTurns"}
            and p["includeTurns"] is False
            and token(p["threadId"])
        )
    elif op == "thread/settings/update":
        check(
            set(p) == {"threadId", "model", "effort"}
            and token(p["threadId"])
            and token(p["model"])
        )
        check(p["effort"] is None or token(p["effort"]))
    else:
        raise ValueError()
    return op


def clean(c, check_env):
    return (
        c["closed-0"] == 1
        and sum(n for k, n in c.items() if k.startswith("closed-")) == 1
        and c["config-absent"] == 1
        and c["empty"] + c["reuse"] == 1
        and not c["timeout"]
        and not c["unexpected-child"]
        and not c["blocked"]
        and not any(k.startswith(("fail-", "deny-")) for k in c)
        and not c["config-present"]
        and (check_env == "claude" or c["group-empty"] == 1)
    )


def main():
    root = Path(__file__).resolve().parent
    check(root.parent == Path("/private/tmp") and root.name.startswith("ms."))
    check((root / "verified").is_file() and root in Path.cwd().resolve().parents)
    if sys.argv[1:] == ["--supervised"]:
        args, log = json.loads(sys.stdin.buffer.readline(16384))
        check(args[0].endswith("/claude/fake-claude.cjs"))
        sys.argv[1:] = args
        os.environ["MATOU_FIXTURE_LOG"] = log
    claude = sys.argv[1].endswith("/claude/fake-claude.cjs")
    name = "claude" if claude else "codex"
    log = Path(os.environ["MATOU_FIXTURE_LOG" if claude else "MATOU_CODEX_LOG"])
    check(root in log.resolve().parents)
    with log.open("x") as output:

        def record(label):
            print(label, file=output, flush=True)

        workspace = Path.cwd().resolve()
        if claude:
            restart = (root / "restart").is_file()
            slot = len(list(root.glob("slot-*"))) if restart else 0
            if restart:
                check(slot < 3)
                (root / f"slot-{slot}").touch(exist_ok=False)
            if restart and slot != 1:
                base = root / "first"
                if slot == 0:
                    base.mkdir()
                else:
                    import time

                    for _ in range(100):
                        if (root / "first-closed").exists():
                            break
                        time.sleep(0.025)
                    check((root / "first-closed").exists())
            else:
                base = Path(tempfile.mkdtemp(dir=root, prefix="h"))
            home = base / "home"
            if slot != 2:
                home.mkdir(mode=0o700)
            check(home.resolve() == home and not (home / "settings.json").exists())
            tmp = Path(tempfile.mkdtemp(dir=base, prefix="tmp"))
            env = dict(PATH="/usr/bin:/bin", HOME=str(home), TMPDIR=str(tmp))
            check(
                sys.argv[2:-1]
                == "--input-format stream-json --output-format stream-json --verbose --print --include-partial-messages --permission-prompt-tool stdio --session-id".split()
            )
            check(re.fullmatch("[0-9a-f-]{36}", sys.argv[-1]))
            args = ["--bare", "--no-session-persistence", *sys.argv[2:]]
            env.update(
                CLAUDE_CODE_TMPDIR=str(tmp),
                CLAUDE_CONFIG_DIR=str(home),
                CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
                CLAUDE_CODE_SDK_READS_SESSION_STATE="1",
            )
        else:
            check(
                sys.argv[1].endswith("/codex/fake-codex.cjs")
                and sys.argv[2:] == ["app-server"]
            )
            job = workspace.parent / "relay"
            check(workspace.name == "workspace" and workspace.parent.parent == root)
            job.mkdir()
            os.mkfifo(job / "in", 0o600)
            os.mkfifo(job / "out", 0o600)
            (job / "ready").touch()
            from types import SimpleNamespace

            child = SimpleNamespace(
                stdin=(job / "in").open("wb"), stdout=(job / "out").open("rb")
            )
            check((job / "empty").is_file())
            record("empty")
        if claude:
            binary = root / "cli" / name
            if slot == 2:
                record("reuse")
            else:
                check(not any(home.iterdir()))
                record("empty")
            child = subprocess.Popen(
                [
                    "/usr/bin/sandbox-exec",
                    "-D",
                    "ROOT=" + str(root),
                    "-D",
                    "WORK=" + str(workspace),
                    "-D",
                    "EMPTY=" + str(base),
                    "-D",
                    "BIN=" + str(binary),
                    "-f",
                    str(root / "offline.sb"),
                    str(binary),
                    *args,
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=env,
            )
        pending = {}
        thread_id = None

        def errors():
            for raw in child.stderr:
                if (
                    b"permission denied" in raw.lower()
                    or b"operation not permitted" in raw.lower()
                ):
                    record("permission-denied")

        def replies():
            nonlocal thread_id
            for raw in child.stdout:
                response = json.loads(raw)
                if claude and response.get("type") == "control_response":
                    reply = response["response"]
                    record(
                        "success" if reply.get("subtype") == "success" else "rejected"
                    )
                    if "applied" in (reply.get("response") or {}):
                        record("applied")
                elif not claude and "id" in response:
                    record("success" if "result" in response else "rejected")
                    method = pending.pop(response["id"], None)
                    if "error" in response:
                        err = response["error"]
                        code = err.get("code")
                        record(
                            "rpc-"
                            + (
                                str(code)
                                if code in (-32600, -32602, -32603, -32000)
                                else "other"
                            )
                        )
                        for label in reason(str(err)):
                            record("rpc-" + label)

                    if (
                        "error" in response
                        and "config" in str(response["error"]).lower()
                    ):
                        record("config-rejected")
                    if (
                        method in ("thread/start", "thread/read")
                        and "result" in response
                    ):
                        returned = response["result"]["thread"]["id"]
                        if method == "thread/start":
                            check(thread_id is None and token(returned))
                            thread_id = returned
                        else:
                            check(returned == thread_id)
                            record("same-thread")
                sys.stdout.buffer.write(raw)
                sys.stdout.buffer.flush()

        def failure(kind):
            phase = "shutdown" if log.with_suffix(".closing").is_file() else "active"
            record(kind + "-" + phase)
            record("blocked")

        def drain(target):
            try:
                target()
            except BrokenPipeError:
                failure("fail-reply-pipe")
            except Exception:
                failure("fail-reply" if target == replies else "fail-stderr")

        readers = []
        for target in (errors, replies) if claude else (replies,):
            reader = threading.Thread(target=drain, args=(target,), daemon=True)
            readers.append(reader)
            reader.start()
        stage = "fail-read"
        try:
            for line in sys.stdin.buffer:
                stage = "fail-parse"
                msg = json.loads(line)
                stage = denied_kind(msg)
                op = allow(msg, claude)
                if not claude and "id" in msg:
                    if op in ("thread/read", "thread/settings/update"):
                        check(thread_id and msg["params"]["threadId"] == thread_id)
                    pending[msg["id"]] = op
                if op == "thread/start":
                    record(
                        "canonical"
                        if msg["params"]["cwd"] == str(workspace)
                        else "alias"
                    )
                stage = "fail-write"
                record(op)
                child.stdin.write(
                    json.dumps(msg, separators=(",", ":")).encode() + b"\n"
                )
                child.stdin.flush()
                stage = "fail-read"
            record("input-eof")
        except BrokenPipeError:
            failure("fail-write-pipe")
        except Exception:
            failure(stage)
        finally:
            try:
                child.stdin.close()
            except OSError:
                failure("fail-close")
            if not claude:
                return
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                record("timeout")
                child.kill()
                child.wait(timeout=2)
            for reader in readers:
                reader.join(1)
                if reader.is_alive():
                    failure("fail-drain")
            config = home / ("settings.json" if claude else "config.toml")
            record("config-present" if config.exists() else "config-absent")
            record("closed-" + str(child.returncode))
            if restart and slot == 0 and child.returncode == 0 and not config.exists():
                (root / "first-closed").touch()


if __name__ == "__main__":
    main()
