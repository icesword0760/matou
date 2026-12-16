#!/bin/sh
set -eu
umask 077
cd "$(dirname "$0")/../../.."
work=$(mktemp -d /tmp/rXXXXXX)
mkdir "$work/home" "$work/t"
exec env -i PART="${1:-all}" PATH="$PATH" HOME="$work/home" TMPDIR="$work/t" CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" \
  MATOU_TEST_EDIT_FRAMES="$work/frames.json" MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true npm_config_offline=true /bin/bash -eu <<'CHECK'
run() {
  cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 "$@"
}
ipc() {
  echo "IPC ${MATOU_TEST_PRIMARY_MODEL:-${MATOU_TEST_ACP_MODEL:-base}}"
  MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1
}
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --features conversation-fake
if test "$PART" = all; then
run -p matou-native-runtime --features conversation-fake --lib --test conversation_host_control_contract --test conversation_worker_contract --test conversation_switch_contract --test protocol_contract --test claude_adapter_contract --test codex_adapter_contract --test antigravity_adapter_contract --test dsh_adapter_contract --test claude_protocol_contract --test codex_protocol_contract --test antigravity_protocol_contract --test dsh_protocol_contract -- --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- conversation_input:: rename_input:: conversation_wiring:: conversation_view:: conversation_materials:: --test-threads=1
test -s "$MATOU_TEST_EDIT_FRAMES"
run -p matou-native-runtime --features conversation-fake --lib -- replay_native_draft_frames replay_repair_frames replay_cross_batch_and_restore_frames --ignored --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- normal_child_exit_restarts_but_compatible_hello queued_old_input_paused_before_pipe hello_version_mismatch_blocks --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- conversation_view::composer::tests::ux_tests:: --include-ignored --test-threads=1
fi
for mode in claude codex null mismatch foreign recover; do MATOU_TEST_PRIMARY_MODEL=$mode ipc; done
ipc
for mode in ok wrong reject hold late; do MATOU_TEST_ACP_MODEL=$mode ipc; done
MATOU_TEST_TEXT_ONLY=1 ipc
MATOU_TEST_MENU_BODY=1 ipc
for mode in catalog slow claude dsh; do MATOU_TEST_DISCOVERY=1 MATOU_TEST_PRIMARY_MODEL=$mode ipc; done
MATOU_TEST_DISCOVERY=1 MATOU_TEST_ACP_MODEL=replace ipc
for pass in 1 2 3; do MATOU_TEST_DISCOVERY=1 MATOU_TEST_ACP_MODEL=replace MATOU_TEST_IMMEDIATE=1 ipc; done
cargo check --offline --locked -j2 -p matou-native-runtime -p matou-native-desktop --all-targets --features conversation-fake
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --no-default-features --lib
cd ../..
pnpm check:identifiers
git diff --check
CHECK
