#!/bin/bash
set -eu
if [[ $# == 0 ]]; then
  bash "$0" full 1
  exec bash "$0" test unseeded
fi
cd "$(dirname "$0")/../../.."
(
  work=$(mktemp -d /tmp/m4XXXXXX)
  mkdir -m 700 "$work/h" "$work/t"
  exec env -i PATH="$(dirname "$(command -v cargo)"):$(dirname "$(command -v node)"):/usr/bin:/bin:/usr/sbin:/sbin" HOME="$work/h" TMPDIR="$work/t" CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket) (remote unix-socket))' /bin/bash -se -- "$@" <<'ISOLATED'
umask 077
run() { cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 "$@"; }
if [[ "${1:-}" == replay ]]; then
  run -p matou-native-desktop --features conversation-fake --lib -- conversation_view::replay::tests:: conversation_view::tests:: --test-threads=1
  exit
fi
if [[ "${1:-}" == order ]]; then
  run -p matou-native-desktop --features conversation-fake --lib reconnect_order_tests -- --test-threads=1
  exit
fi
if [[ "${1:-}" == owner ]]; then
  run -p matou-native-runtime --no-default-features --lib fourcards_unverified_owner -- --test-threads=1
  exit
fi
if [[ "${1:-}" != test ]]; then
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --features conversation-fake
fi
[[ "${1:-}" != build ]] || exit 0
export MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1
MATOU_FOURCARDS_RUN="$(uuidgen)" MATOU_FOURCARDS="${2:-1}" run -p matou-native-desktop --features conversation-fake --lib fourcards_shared -- --ignored --nocapture --test-threads=1
ISOLATED
)
