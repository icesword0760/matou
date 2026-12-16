#!/bin/sh
set -eu
base=$(cd "$(dirname "$0")" && pwd -P)
node_dir=${DSH_NODE_DIR:-"$HOME/.nvm/versions/node/v24.13.0"}
pkg=$(cd "$node_dir/lib/node_modules/@deepseek-ai/dsh" && pwd -P)
node="$node_dir/bin/node"
test="$base/image-probe.mjs"
work=$(mktemp -d /tmp/mtiXXXXXX)
mkdir "$work/home"
cd "$work/home"
root=$(cd .. && pwd -P)
work=$(pwd -P)
env -i HOME="$work" TMPDIR="$work" DSH_HOME="$work" /usr/bin/sandbox-exec -D NODE="$node" -D PKG="$pkg" -D TEST="$test" -D WORK="$root" -p '
(version 1)
(deny default)
(allow process-exec (literal (param "NODE")))
(allow file-map-executable (subpath "/System") (subpath "/usr/lib") (literal (param "NODE")) (subpath (param "PKG")))
(allow sysctl-read file-read-metadata)
(allow file-read* (literal "/") (literal "/private") (literal "/private/tmp") (subpath "/System") (subpath "/usr/lib") (literal "/dev/null") (literal "/dev/urandom") (literal (param "NODE")) (subpath (param "PKG")) (literal (param "TEST")) (subpath (param "WORK")))
(allow file-write* (subpath (param "WORK")))
(deny network* process-fork)
' "$node" "$test" "$pkg"
