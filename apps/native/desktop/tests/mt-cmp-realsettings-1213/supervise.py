"""Own the offline processes independently of the disposable adapter relay."""

import collections
import os
from pathlib import Path
import subprocess
import sys
import threading
import time

root = Path.cwd()
mode = sys.argv[2]
check_env = os.environ["MATOU_TEST_PRIMARY_MODEL"]
if (
    root.parent != Path("/private/tmp")
    or not root.name.startswith("ms.")
    or not (root / "verified").is_file()
    or os.environ.get("MATOU_OFFLINE_SETTINGS") != "1"
):
    sys.exit(2)
if mode == "restart" and check_env == "claude":
    (root / "restart").touch()
elif mode not in ("baseline", "canonical", "split", "shared-tmp", "adapter", "direct"):
    sys.exit(2)
if check_env != "codex" and mode not in ("baseline", "restart"):
    sys.exit(2)
if mode in ("canonical", "adapter", "direct"):
    os.environ["TMPDIR"] = str(root)

if mode == "direct":
    (root / "direct").touch()
from runpy import run_path

gate = run_path(str(root / "gate.py"))
reason = gate["reason"]
clean = gate["clean"]


def serve_claude(job, workspace):
    # Keep the checking gate alive through EOF even when the runtime kills node.
    with (job / "in").open("rb", buffering=0) as src, (job / "out").open(
        "wb", buffering=0
    ) as dst:
        gate_process = subprocess.Popen(
            ["/usr/bin/python3", "-I", str(root / "gate.py"), "--supervised"],
            cwd=workspace,
            env={},
            stdin=src,
            stdout=dst,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )

    def record(label):
        with (job / "status").open("a") as stream:
            print(label, file=stream)

    try:
        status = gate_process.wait(timeout=55)
        record("gate-ok" if status == 0 else "fail-gate")
    except subprocess.TimeoutExpired:
        os.killpg(gate_process.pid, 9)
        gate_process.wait(timeout=2)
        record("timeout")
    try:
        os.killpg(gate_process.pid, 0)
    except ProcessLookupError:
        record("group-empty")
    except PermissionError:
        record("fail-group-check")
    else:
        os.killpg(gate_process.pid, 9)
        record("unexpected-child")


def serve(job):
    # These paths are derived from the private test tree, never from CLI output.
    workspace = job.parent / "workspace"
    assert workspace.resolve() == workspace and workspace.is_dir()
    if check_env == "claude":
        return serve_claude(job, workspace)
    base = job / "private"
    base.mkdir()
    home = workspace if mode != "split" else base / "home"
    if home != workspace:
        home.mkdir()
    tmp = base / "tmp"
    tmp.mkdir()
    if mode in ("shared-tmp", "adapter", "direct"):
        tmp = home
    assert not any(home.iterdir())
    binary = root / "cli/codex"

    def record(label):
        with (job / "status").open("a") as stream:
            print(label, file=stream)

    def errors(stream):
        for line in stream:
            for label in reason(line.decode(errors="replace")):
                record("stderr-" + label)

    (job / "empty").touch()
    with (job / "in").open("rb", buffering=0) as src, (job / "out").open(
        "wb", buffering=0
    ) as dst:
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
                "app-server",
            ],
            stdin=src,
            stdout=dst,
            stderr=subprocess.PIPE,
            cwd=workspace,
            start_new_session=True,
            env=dict(
                PATH="/usr/bin:/bin",
                HOME=str(home),
                CODEX_HOME=str(home),
                TMPDIR=str(tmp),
            ),
        )
    t = threading.Thread(target=errors, args=(child.stderr,), daemon=True)
    t.start()
    try:
        child.wait(timeout=55)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait(timeout=2)
        record("timeout")
    t.join(1)
    try:
        os.killpg(child.pid, 0)
    except ProcessLookupError:
        record("group-empty")
    else:
        os.killpg(child.pid, 9)
        record("unexpected-child")
    record("config-present" if (home / "config.toml").exists() else "config-absent")
    record("closed-" + str(child.returncode))


test = subprocess.Popen(
    [
        sys.argv[1],
        "installed_settings_from_desktop",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
    start_new_session=True,
)
# Drain during execution. Keep only the known test status markers.
markers = set()


def drain_status():
    for line in test.stdout:
        for marker in (
            b"1 passed",
            b"DIRECT ready",
            b"OFFLINE applied=2 cancel_writes=0",
        ):
            if marker in line:
                markers.add(marker)


reader = threading.Thread(target=drain_status, daemon=True)
reader.start()
jobs = {}
deadline = time.monotonic() + 90
timed_out = False
while test.poll() is None:
    if time.monotonic() >= deadline:
        timed_out = True
        try:
            os.killpg(test.pid, 9)
        except ProcessLookupError:
            pass
        test.wait(timeout=3)
        break
    for path in root.glob("matou-supervisor-*/relay/ready"):
        if path.parent not in jobs:
            t = threading.Thread(target=serve, args=(path.parent,), daemon=True)
            jobs[path.parent] = t
            t.start()
    time.sleep(0.025)
deadline = time.monotonic() + 58
for t in jobs.values():
    t.join(max(0, deadline - time.monotonic()))
reader.join(2)
two = b"OFFLINE applied=2 cancel_writes=0" in markers
ok = (
    not timed_out
    and not reader.is_alive()
    and not any(t.is_alive() for t in jobs.values())
    and test.returncode == 0
    and b"1 passed" in markers
    and (b"DIRECT ready" in markers if mode == "direct" else two)
)
print(
    "test-exit",
    test.returncode,
    "scenario",
    mode,
    "two-applied",
    two,
    "timeout",
    timed_out,
)
logs = list(root.glob("matou-supervisor-*/data/conversation-modes/*.fake.frames"))
reused = 0
for path in logs:
    job = path.parents[2] / "relay"
    deadline = time.monotonic() + 5
    if check_env == "claude":
        while "closed-" not in path.read_text() and time.monotonic() < deadline:
            time.sleep(0.05)
    counts = collections.Counter(path.read_text().splitlines())
    if (job / "status").exists():
        counts.update((job / "status").read_text().splitlines())
    reused += counts["reuse"]
    if check_env == "claude":
        changed = bool(counts["set_model"] or counts["apply_flag_settings"])
        expected_reads = 3 if changed else 1
        balanced = (
            counts["gate-ok"] == counts["group-empty"] == 1
            and counts["initialize"] == 1
            and counts["get_settings"] == counts["applied"] == expected_reads
            and counts["set_model"] == counts["apply_flag_settings"] == int(changed)
            and counts["success"] == 1 + expected_reads + 2 * int(changed)
            and counts["input-eof"] == 1
        )
        ok = ok and balanced
        print("balanced", balanced)
    print(dict(counts), "clean", clean(counts, check_env))
    ok = ok and clean(counts, check_env) and not counts["rejected"]
ok = ok and reused == int(mode == "restart")
expected = 1 if mode == "direct" else 3
sys.exit(0 if ok and len(logs) == expected and len(jobs) == expected else 1)
