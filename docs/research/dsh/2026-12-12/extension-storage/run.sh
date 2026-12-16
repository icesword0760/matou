#!/bin/sh
set -eu
umask 077
base=$(cd "$(dirname "$0")" && pwd -P)
node_dir=${DSH_NODE_DIR:-"$HOME/.nvm/versions/node/v24.13.0"}
pkg=$(cd "${DSH_PACKAGE_DIR:-$node_dir/lib/node_modules/@deepseek-ai/dsh}" && pwd -P)
node=$(cd "$node_dir/bin" && pwd -P)/node
root=$(mktemp -d "$base/.sample.XXXXXXXX")
probe(){
 h="$root/$1"
 mkdir -p "$h"
 (cd "$h"
 env -i HOME="$h" TMPDIR="$h" DSH_HOME="$h" /usr/bin/sandbox-exec -D NODE="$node" -D PKG="$pkg" -D TEST="$base/probe.mjs" -D WORK="$h" -p '
(version 1)
(deny default)
(allow process-exec (literal (param "NODE")))
(allow file-map-executable (subpath "/System") (subpath "/usr/lib") (literal (param "NODE")) (subpath (param "PKG")))
(allow sysctl-read file-read-metadata)
(allow file-read* (literal "/") (subpath "/System") (subpath "/usr/lib") (literal "/dev/null") (literal "/dev/urandom") (literal (param "NODE")) (subpath (param "PKG")) (literal (param "TEST")) (subpath (param "WORK")))
(allow file-write* (subpath (param "WORK")))
(deny network* process-fork)
' "$node" "$base/probe.mjs" "$pkg" "$2" "$1")
}
for mode in stale static race torn publish migration; do probe "$mode" "$mode"; done
probe interrupted midturn
probe interrupted interrupted
probe same same
for mode in clean drop retry combo; do
 probe "$mode" "$mode"
 probe "$mode" restart
done
