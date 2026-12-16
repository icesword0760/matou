#!/bin/sh
set -eu
base=$(cd "$(dirname "$0")" && pwd -P)
node_dir=${DSH_NODE_DIR:-"$HOME/.nvm/versions/node/v24.13.0"}
pkg=$(cd "${DSH_PACKAGE_DIR:-$node_dir/lib/node_modules/@deepseek-ai/dsh}" && pwd -P)
node=$(cd "$node_dir/bin" && pwd -P)/node
h=$(mktemp -d "${TMPDIR:-/tmp}/controls.XXXXXXXX")
trap 'rmdir "$h"' EXIT
cd "$h"
h=$(pwd -P)
for seed in B A; do
env -i HOME="$h" TMP="$h" TEMP="$h" TMPDIR="$h" DSH_HOME="$h" /usr/bin/sandbox-exec -D NODE="$node" -D PKG="$pkg" -D TEST="$base/probe.mjs" -D WORK="$h" -p '
(version 1)
(deny default)
(deny file-read* file-write* process-fork network*)
(allow process-exec (literal (param "NODE")))
(allow file-map-executable (subpath "/System") (subpath "/usr/lib") (literal (param "NODE")))
(allow sysctl-read file-read-metadata)
(allow file-read* (literal "/") (subpath "/System") (subpath "/usr/lib") (literal "/dev/null") (literal "/dev/urandom") (literal (param "NODE")) (subpath (param "PKG")) (literal (param "TEST")) (subpath (param "WORK")))
(deny network*)
' "$node" --permission --allow-fs-read="$pkg" --allow-fs-read="$base/probe.mjs" "$base/probe.mjs" "$pkg" "$seed"
done
