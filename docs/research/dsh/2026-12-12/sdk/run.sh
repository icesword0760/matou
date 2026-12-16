set -eu
base=$(cd "$(dirname "$0")" && pwd -P)
node_dir=${DSH_NODE_DIR:-"$HOME/.nvm/versions/node/v24.13.0"}
pkg=${DSH_PACKAGE_DIR:-"$node_dir/lib/node_modules/@deepseek-ai/dsh"}
h=$(mktemp -d "${TMPDIR:-/tmp}/dsh-isolated.XXXXXXXX")
trap 'rmdir "$h"' EXIT
cd "$h"
env -i HOME="$h" TMPDIR="$h" TMP="$h" TEMP="$h" DSH_HOME="$h" "$node_dir/bin/node" --permission --allow-fs-read="$pkg/node_modules/@deepseek-ai" --allow-fs-read="$base/probe.mjs" "$base/probe.mjs" "$pkg/node_modules/@deepseek-ai"
