#!/bin/sh
set -eu
base=$(cd "$(dirname "$0")" && pwd -P)
node_dir=${DSH_NODE_DIR:-"$HOME/.nvm/versions/node/v24.13.0"}
pkg=${DSH_PACKAGE_DIR:-"$node_dir/lib/node_modules/@deepseek-ai/dsh"}
pkg=$(cd "$pkg" && pwd -P)
node=$(cd "$node_dir/bin" && pwd -P)/node
h=$(mktemp -d /tmp/matou-host.XXXXXXXX)
trap 'rmdir "$h"' EXIT
cd "$h"
env -i HOME="$h" TMPDIR="$h" TMP="$h" TEMP="$h" DSH_HOME="$h" XDG_CACHE_HOME="$h" /usr/bin/python3 -ISB "$base/client.py" "$node" "$pkg" "$base/probe.mjs"
