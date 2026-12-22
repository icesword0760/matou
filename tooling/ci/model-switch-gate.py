"""Mac contract gate. --device additionally requires installed CLIs and loopback tests.

No fallback from real to simulated execution. Never treats an empty test filter as a pass.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
NATIVE = ROOT / "apps/native"
MANIFEST = NATIVE / "Cargo.toml"
SCRIPTS = NATIVE / "scripts"
HOST = "antigravity_wiring_contract"
FIRST = {
    name + "_model_switch_before_first_conversation"
    for name in ("claude", "agy", "codex", "dsh")
}
REQUIRED = FIRST | {
    "agy_model_switch_authorized_setup_without_user_keys",
    "agy_model_switch_unassigned_chat_before_first_conversation",
    "agy_model_switch_unassigned_chat_cold_resume",
    "fresh_claude_bp_card_uses_provider_models_without_a_prompt",
    "claude_model_switch_wrong_role_reverts_and_reclaims",
    "agy_model_switch_subscription_roundtrip_and_cold_resume",
    "codex_model_switch_wrong_title_reverts_and_reclaims_once",
    "dsh_model_switch_wrong_readback_reverts_and_reclaims_once",
    "session_effort_resumes_same_model_without_changing_allocation",
}


def run(*args, env=None, capture=False, timeout=900):
    result = subprocess.run(
        args,
        cwd=ROOT,
        env=env,
        text=True,
        timeout=timeout,
        stdout=subprocess.PIPE if capture else None,
    )
    if result.returncode:
        if capture:
            print(result.stdout, file=sys.stderr)
        raise SystemExit(f"failed: {Path(args[0]).name} (exit {result.returncode})")
    return result.stdout


def executable(package, *kind):
    lines = run(
        "cargo",
        "test",
        "--offline",
        "--locked",
        "--manifest-path",
        MANIFEST,
        "-p",
        package,
        *kind,
        "--no-run",
        "--message-format=json-render-diagnostics",
        capture=True,
    )
    artifacts = [json.loads(line) for line in lines.splitlines()]
    binaries = [
        Path(r["executable"])
        for r in artifacts
        if r.get("executable") and r["profile"]["test"]
    ]
    if len(binaries) != 1:
        raise SystemExit(
            f"{package}: expected one compiled test target, got {len(binaries)}"
        )
    return binaries[0]


def verify(binary, filters, required, env=None):
    output = run(binary, "--test-threads=2", *filters, capture=True, env=env)
    passed = {
        name.split("::")[-1]
        for name in re.findall(r"^test (\S+) \.\.\. ok$", output, re.M)
    }
    missing = required - passed
    if missing:
        raise SystemExit(
            "Missing, skipped or renamed required cases: " + ", ".join(sorted(missing))
        )
    print(binary.name, output.strip().splitlines()[-1], flush=True)


def device(desktop, host):
    env = dict(os.environ, MATOU_TEST_DESKTOP_BIN=str(desktop))
    run(
        "cargo",
        "build",
        "--locked",
        "--offline",
        "--manifest-path",
        MANIFEST,
        "--bin",
        "matou-native-runtime",
    )
    for name in ("claude", "agy", "codex", "dsh"):
        print(
            name, run(name, "--version", capture=True, timeout=15).strip(), flush=True
        )

    def script(name, *args):
        run(sys.executable, "-Bu", SCRIPTS / name, *args, env=env, timeout=210)

    script("check-claude-footer.py")
    script("check-claude-footer.py", "--permissions")
    script("check-claude-switch.py", shutil.which("claude"), "--idle-stream")
    for name in ("codex", "dsh"):
        key = "MATOU_TEST_" + name.upper() + "_NODE"
        node = os.getenv(key) or str(Path(shutil.which(name)).parent / "node")
        options = ["--silent"] if name == "dsh" else []
        for variant in [[], ["--same-provider"], ["--same-model"], ["--thinking"]]:
            script("check-runtime-switch.py", name, node, *options, *variant)
        if name == "dsh":
            script("check-runtime-switch.py", name, node)
    agy = shutil.which("agy")
    for mode in ("--gateways", "--effort"):
        script("check-agy-resume.py", agy, mode)
    with tempfile.TemporaryDirectory(dir="/private/tmp") as home:
        policy = '(version 1)(allow default)(deny network*)(allow network* (local ip "localhost:*")(remote ip "localhost:*"))(deny mach-lookup (global-name "com.apple.securityd"))'
        output = run(
            "sandbox-exec",
            "-p",
            policy,
            host,
            "--ignored",
            "--test-threads=1",
            "stock_gateway",
            env=dict(HOME=home, TMPDIR=home, PATH="/usr/bin:/bin", MATOU_TEST_AGY=agy),
            capture=True,
        )
        for case in (
            "stock_gateway_from_subscription_fixture",
            "stock_gateway_switch_without_sending_a_turn",
        ):
            if f"test {case} ... ok" not in output:
                raise SystemExit("stock agy case missing: " + case)
    print(
        "PASS: installed CLIs with loopback services. Not live-account or visual acceptance."
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", action="store_true")
    options = parser.parse_args()
    if sys.platform != "darwin" or not __debug__:
        raise SystemExit("macOS and assertions required")
    desktop = executable("matou-native-desktop", "--lib")
    host = executable("matou-native-runtime", "--test", HOST)
    verify(
        desktop,
        [
            "footer_models::",
            "effort_catalog_",
            "known_preset_provider_models_are_applied_automatically_in_other_agents",
        ],
        {
            "effort_catalog_labels_keep_original_values_in_both_locales",
            "effort_catalog_fable_can_save_off_and_follow_separately",
            "effort_catalog_distinguishes_off_unknown_and_unadjustable",
            "effort_catalog_new_vendor_does_not_inherit_a_model_name",
            "known_preset_provider_models_are_applied_automatically_in_other_agents",
            "model_success_is_silent_but_failure_and_rollback_are_visible",
            "agy_setup_enter_reaches_the_switch_not_the_chat",
            "four_agent_first_message_switch_and_effort",
            "fresh_provider_menu_clicks_change_only_the_current_run",
        },
    )
    verify(host, ["model_switch", "fresh_claude_bp_card", "session_effort"], REQUIRED)
    for suite, checks in {
        "agent_allocation": {
            "chat_compaction_honors_the_same_declared_switch_as_primary",
            "effort_selection_round_trips_without_touching_the_allocation",
            "custom_catalog_has_no_name_fallback_or_unknown_wire_values",
            "switches_do_not_reintroduce_unsupported_effort_levels",
        },
        "provider_launch_contract": {
            "declared_controls_can_be_changed_after_launching_with_follow"
        },
    }.items():
        verify(executable("matou-native-core", "--test", suite), sorted(checks), checks)
    runtime = executable("matou-native-runtime", "--lib")
    verify(
        runtime,
        [
            "claude_permission_restart_keeps_effort_only_for_the_same_receiver",
            "permission_needs_fresh_matching_settings_on_the_bound_thread",
            "effort_discovery_preserves_empty_and_unknown_levels",
            "explicit_thinking_replaces_stale_effort_without_losing_format",
            "compatible_patch",
            "agy_status_",
            "agy_setup_requires",
            "silent_resume_checks_recap",
        ],
        {
            "claude_permission_restart_keeps_effort_only_for_the_same_receiver",
            "permission_needs_fresh_matching_settings_on_the_bound_thread",
            "effort_discovery_preserves_empty_and_unknown_levels",
            "explicit_thinking_replaces_stale_effort_without_losing_format",
            "agy_status_accepts_cold_login_within_interactive_budget",
            "agy_setup_requires_a_complete_workspace_confirmation",
            "agy_compatible_patch_still_requires_the_status_contract",
            "codex_compatible_patch_still_requires_the_live_title",
            "silent_resume_checks_recap_not_other_tui_preferences",
        },
    )
    if options.device:
        device(desktop, host)
    else:
        print(
            "PASS: simulated contracts only. Run --device separately on the Mac test machine."
        )
