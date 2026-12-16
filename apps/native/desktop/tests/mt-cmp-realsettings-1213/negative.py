import runpy
from pathlib import Path

allow = runpy.run_path(str(Path(__file__).with_name("gate.py")))["allow"]
cases = [
    (True, dict(type="user", message={})),
    (
        True,
        dict(type="control_request", request_id="id", request=dict(subtype="unknown")),
    ),
    (
        True,
        dict(
            type="control_request",
            request_id="id",
            request=dict(subtype="get_settings", input=[]),
        ),
    ),
    (False, dict(id=1, method="turn/start", params={})),
    (
        False,
        dict(id=1, method="thread/read", params=dict(threadId="id", includeTurns=True)),
    ),
    (False, dict(id=1, method="thread/resume", params={})),
    (False, dict(id=1, method="unknown", params={})),
]
for provider, frame in cases:
    try:
        allow(frame, provider)
    except (KeyError, ValueError):
        continue
    raise SystemExit(1)
print("blocked", len(cases))

from collections import Counter

clean = runpy.run_path(str(Path(__file__).with_name("gate.py")))["clean"]
good = Counter(["empty", "closed-0", "group-empty", "config-absent"])
if not clean(good, "codex"):
    raise SystemExit(1)
for bad in (good - Counter([key]) for key in good):
    if clean(bad, "codex"):
        raise SystemExit(1)
for key in ("closed-1", "closed--9", "config-present", "blocked", "unexpected-child"):
    if clean(good + Counter([key]), "codex"):
        raise SystemExit(1)
print("cleanup negatives", 9)

gate = runpy.run_path(str(Path(__file__).with_name("gate.py")))
interrupt = dict(
    type="control_request", request_id="synthetic", request=dict(subtype="interrupt")
)
try:
    allow(interrupt, True)
except ValueError:
    if gate["denied_kind"](interrupt) != "deny-interrupt":
        raise SystemExit(1)
else:
    raise SystemExit(1)
for kind in (
    "fail-parse-active",
    "deny-interrupt-shutdown",
    "fail-write-pipe-shutdown",
    "fail-drain-shutdown",
    "timeout",
):
    if clean(good + Counter([kind]), "claude"):
        raise SystemExit(1)
print("interrupt refused; failure negatives", 5)
