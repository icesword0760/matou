#!/bin/sh
set -eu
base=$(cd "$(dirname "$0")" && pwd -P)
node_dir=${DSH_NODE_DIR:-"$HOME/.nvm/versions/node/v24.13.0"}
pkg=$(cd "${DSH_PACKAGE_DIR:-$node_dir/lib/node_modules/@deepseek-ai/dsh}" && pwd -P)
node=$(cd "$node_dir/bin" && pwd -P)/node
work=$(mktemp -d /tmp/dsh-command.XXXXXXXX)
trap 'rmdir "$work"' EXIT
cd "$work"
env -i HOME="$work" DSH_HOME="$work" TMP="$work" TMPDIR="$work" TEMP="$work" \
 /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' \
 "$node" --permission --allow-fs-read="$pkg" --allow-fs-read="$base/probe.mjs" \
 "$base/probe.mjs" "$pkg"
