#!/bin/bash
set -euo pipefail
umask 077
[[ $# -le 1 && ( $# == 0 || $1 == --check || $1 == --build ) ]] || {
  echo 'Only --build (default) and --check. GUI disabled.' >&2; exit 2;
}
[[ $(uname -s) == Darwin && -x /usr/bin/sandbox-exec ]] || exit 2
cd "$(dirname "$0")/../../.."
work=$(mktemp -d /tmp/m4XXXXXX)
trap 'rm -rf -- "$work"; test ! -e "$work" && echo "removed $work"' EXIT
mkdir "$work/h" "$work/t"
build() {
  env -i PATH="$(dirname "$(command -v cargo)"):/usr/bin:/bin:/usr/sbin:/sbin" HOME="$work/h" TMPDIR="$work/t" CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" CARGO_NET_OFFLINE=true \
    /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' cargo \
    --config 'profile.dev.package.matou-native-runtime.opt-level=0' \
    --config 'profile.dev.package.matou-native-runtime.incremental=true' \
    --config 'profile.dev.package.matou-native-desktop.opt-level=0' \
    --config 'profile.dev.package.matou-native-desktop.incremental=true' \
    build --offline --locked -j2 --features conversation-fake "$@"
}
build -p matou-native-runtime --bin matou-native-runtime
build -p matou-native-desktop --example composer_preview
[[ ${1:-} == --check ]] || exit 0
# Keep Cargo's scratch files out of the runtime root.
root=$(mktemp -d /tmp/m4XXXXXX)
trap 'rm -rf -- "$work" "$root"; test ! -e "$root" && test ! -e "$work" && echo "removed $work $root"' EXIT
mkdir "$root/h" "$root/t" "$root/bin"
native=$PWD
cp target/debug/examples/composer_preview "$root/bin/"
cp "$(command -v node)" "$root/bin/node"
cd "$root"
check() {
  /usr/bin/env -i HOME="$root/h" TMPDIR="$root/t" PATH="$root/bin" MATOU_PREVIEW=1 \
    MATOU_FOURCARDS_RUN="$(uuidgen)" MATOU_FOURCARDS=unseeded MATOU_DISABLE_LIVE_EGRESS=1 \
    MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 \
    "$@" "$root/bin/composer_preview" --check
}
reject() {
  local output
  if output=$("$@" 2>&1); then echo 'unexpected success' >&2; exit 1; fi
  echo "$output"
  [[ "$output" == *"$reason"* ]] || exit 1
}
reason='only --check'
reject /usr/bin/env -i "$root/bin/composer_preview"
reject /usr/bin/env -i "$root/bin/composer_preview" --gui
reject /usr/bin/env -i "$root/bin/composer_preview" --check extra
reason='missing isolation flag'
reject check MATOU_PREVIEW=0
reject check MATOU_DISABLE_LIVE_EGRESS=0
reason='unexpected environment'
reject check MATOU_TEST_PRIMARY_MODEL=codex
reason='wrong private root'
reject check HOME="$root/t"
reason='missing runtime'
reject check
cp "$native/target/debug/matou-native-runtime" "$root/bin/"
touch "$root/h/occupied"
reason='nonempty'
reject check
rm "$root/h/occupied"
check
