#!/bin/bash
# Builds only. The only executable started below is a filtered lib test.
set -euo pipefail
cd "$(dirname "$0")/../../../apps/native"
export CARGO_TARGET_DIR="$PWD/target/wave3-uxcheck"
flags=(--offline --locked -j2 -p matou-native-desktop)
if [[ ${1:-} == build ]]; then
    cargo build "${flags[@]}"
    exit
fi
mkdir -p "$CARGO_TARGET_DIR"
cargo test "${flags[@]}" --lib --no-run --message-format=json-render-diagnostics |
    python3 -c 'import sys,json
paths = [d["executable"] for d in map(json.loads,sys.stdin) if d.get("executable") and d["target"]["name"]=="matou_native_desktop"]
assert len(paths)==1,paths
print(paths[0])' > "$CARGO_TARGET_DIR/ux-test-path.txt"
bin=$(cat "$CARGO_TARGET_DIR/ux-test-path.txt")
[[ "$bin" == "$CARGO_TARGET_DIR"/debug/deps/matou_native_desktop-* ]]
base=$(mktemp -d /tmp/mux.XXXXXX)
mkdir "$base/home" "$base/tmp"
exec env -i PATH=/usr/bin:/bin HOME="$base/home" TMPDIR="$base/tmp/" LANG=en_US.UTF-8 "$bin" "conversation_view::composer::tests::ux_tests::${1:-}" --nocapture --test-threads=1 --include-ignored
