#!/bin/bash
# The legacy shell switch checks the PTY with /bin/ps. Sandbox its Node
# receivers separately, so macOS can still run that system utility.
set -eu
cd "$(dirname "$0")/../../.."
work=$(mktemp -d /tmp/mrXXXXXX)
mkdir -m 700 "$work/h" "$work/t" "$work/bin"
printf '#!/bin/bash\nexec /usr/bin/sandbox-exec -p %q %q "$@"\n' '(version 1)(allow default)(deny network*)' "$(command -v node)" > "$work/bin/node"
chmod 700 "$work/bin/node"
exec env -i PATH="$work/bin:$(dirname "$(command -v cargo)"):$(dirname "$(command -v node)"):/usr/bin:/bin:/usr/sbin:/sbin" HOME="$work/h" TMPDIR="$work/t" CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true /bin/bash -se <<'ISOLATED'
umask 077
run() { cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 "$@"; }
desktop() { run -p matou-native-desktop --features conversation-fake --lib "$@"; }
ipc() { MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 desktop composer_menu_to_private_runtime -- --ignored --test-threads=1; }
export MATOU_TEST_EDIT_FRAMES="$TMPDIR/frames.json"
desktop -- conversation_input:: conversation_wiring:: conversation_view::composer:: --test-threads=1
desktop -- conversation_view::composer::tests::ux_tests:: --ignored --test-threads=1
for mode in claude codex null mismatch foreign recover; do echo "primary $mode"; MATOU_TEST_PRIMARY_MODEL=$mode ipc; done
for mode in ok wrong reject hold late; do echo "acp $mode"; MATOU_TEST_ACP_MODEL=$mode ipc; done
for mode in catalog slow claude dsh; do echo "directory $mode"; MATOU_TEST_DISCOVERY=1 MATOU_TEST_PRIMARY_MODEL=$mode ipc; done
MATOU_TEST_DISCOVERY=1 MATOU_TEST_ACP_MODEL=replace MATOU_TEST_IMMEDIATE=1 ipc
cargo check --offline --locked -j2 -p matou-native-runtime -p matou-native-desktop --all-targets --features conversation-fake
cargo check --offline --locked -j2 -p matou-native-runtime --no-default-features --all-targets
cd ../..
export PATH="${PATH#*:}"
/usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' pnpm check:identifiers
git diff --check
ISOLATED
