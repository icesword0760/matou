#!/bin/sh
set -eu
umask 077
# Sourced by run.sh from the fixture directory.
test "$(uname -s)" = Darwin
test "${MATOU_OFFLINE_SETTINGS:-}" = 1
work=$(mktemp -d /private/tmp/ms.XXXXXX)
mkdir "$work/cli" "$work/home"
echo synthetic > "$work/sentinel"
env -i HOME="$work/home" TMPDIR="$work" PATH=/usr/bin:/bin /usr/bin/clang probe.c -o "$work/cli/probe" -lsandbox
profile=$work/offline.sb
bin=$(dirname "$(command -v claude)")/../lib/node_modules
claude=$bin/@anthropic-ai/claude-code/bin/claude.exe
codex=$bin/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex
for name in "${provider:?}"; do
    src=$claude
    if test "$name" = codex; then src=$codex; fi
    test -x "$src"
    /usr/bin/file -L "$src" | grep -q "Mach-O 64-bit executable arm64"
    cp "$src" "$work/cli/$name"
    cmp -s "$src" "$work/cli/$name"
done
cp gate.py "$work/gate.py"
if test "$provider" = claude; then
    cp relay.py "$work/node"
else
    cp gate.py "$work/node"
fi
chmod 700 "$work/node"
cp offline.sb "$work/"
cd "$work/cli"
env -i HOME="$PWD" TMPDIR="$PWD" PATH=/usr/bin:/bin /usr/bin/sandbox-exec -D "EMPTY=$PWD" -D "ROOT=$work" -D "WORK=$PWD" -D "BIN=$PWD/probe" -f "$profile" "$PWD/probe" "$work/sentinel" parent </dev/null 2>probe.err >probe.out || { rc=$?; cat probe.err; exit "$rc"; }
cat probe.out
for name in "${provider:?}"; do
    mkdir "$name-home"
    cmp -s "$work/cli/$name" "$(if test "$name" = claude; then echo "$claude"; else echo "$codex"; fi)"
    env -i HOME="$PWD/$name-home" TMPDIR="$PWD/$name-home" PATH=/usr/bin:/bin /usr/bin/sandbox-exec -D "EMPTY=$PWD/$name-home" -D "ROOT=$work" -D "WORK=$PWD/$name-home" -D "BIN=$PWD/$name" -f "$profile" "$PWD/$name" --version </dev/null 2>/dev/null | grep -E '^([0-9]+\.[0-9]+\.[0-9]+ \(Claude Code\)|codex-cli [0-9]+\.[0-9]+\.[0-9]+)$'
done
touch "$work/verified"
