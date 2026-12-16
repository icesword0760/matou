#!/bin/sh
set -eu
umask 077
cd "$(dirname "$0")/../../.."
work=$(mktemp -d /private/tmp/mb.XXXXXX)
export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
export HOME="$work" TMPDIR="$work" CARGO_NET_OFFLINE=true
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --features conversation-fake
cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 -p matou-native-desktop --features conversation-fake --lib --no-run --message-format=json | /usr/bin/python3 -c '
import json,sys
exe=None
for line in sys.stdin:
    item=json.loads(line)
    if item.get("reason")=="compiler-message" and item["message"]["level"]=="error":
        print(item["message"]["rendered"],file=sys.stderr)
    if item.get("executable") and item["target"]["name"]=="matou_native_desktop":
        exe=item["executable"]
if not exe or not item.get("success"): sys.exit(1)
print(exe)'
