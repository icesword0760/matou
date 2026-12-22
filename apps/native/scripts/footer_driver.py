"""Feed a local fixture's actual menu through the GPUI interaction test."""

import json
import os
from pathlib import Path
import subprocess


def click(menu, target, level=None):
    binary = Path(os.environ["MATOU_TEST_DESKTOP_BIN"]).resolve(strict=True)
    deps = Path(__file__).resolve().parents[1] / "target/debug/deps"
    if binary.parent != deps or not binary.name.startswith("matou_native_desktop-"):
        raise ValueError("expected the local desktop test executable")
    payload = json.dumps(dict(menu=menu, target=target, level=level))
    result = subprocess.run(
        [
            binary,
            "--exact",
            "workspace::footer_controls::footer_models::interaction::four_agent_first_message_switch_and_effort",
            "--nocapture",
        ],
        env={**os.environ, "MATOU_FOOTER_STEP": payload},
        capture_output=True,
        text=True,
        timeout=20,
    )
    if result.returncode:
        raise RuntimeError(result.stderr[-800:])
    (command,) = [
        json.loads(line.removeprefix("MATOU_CONFIRMED="))
        for line in result.stdout.splitlines()
        if line.startswith("MATOU_CONFIRMED=")
    ]
    ((name, args),) = command.items()
    if name == "SwitchClaudeInPlace":
        if args["model"] != target["model"] or args.get("effort") != level:
            raise AssertionError("unexpected in-place selection")
    elif (
        name != ("SetSessionEffort" if level is not None else "ConfirmAgentModelSwitch")
        or args["target"] != target
        or args.get("level") != level
    ):
        raise AssertionError("the footer selected a different destination or effort")
    for key, field in [
        ("run_id", "runId"),
        ("session_id", "sessionId"),
        ("binding_id", "bindingId"),
        ("revision", "revision"),
    ]:
        if args[key] != menu[field]:
            raise AssertionError("stale card or configuration")
    del args["request_id"]
    print("GPUI click", menu["agent"], name, flush=True)
    return name, args
