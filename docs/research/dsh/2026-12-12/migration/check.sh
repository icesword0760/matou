set -eu
D=${DSH_PACKAGE_DIR:-"$HOME/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-ai/dsh"}
U=$D/../../@deepseek-harness-tui/dsh-tui
P=$D/node_modules/@deepseek-ai
M=$(cd "$(dirname "$0")/../../../../.." && pwd)/apps/native/runtime/src
for f in "$D" "$U" "$P"/dsh-acp "$P"/dsh-sdk-jsonrpc-server "$P"/dsh-session-persistence-jsonl; do
  grep -m1 '"version":' "$f/package.json"
done
grep -nF "root: !!js" "$P/dsh-base/cordis.patch.yml" "$U/cordis.patch.yml" |grep sessions |sed 's/^.*yml://'
grep -nF 'DSH_TUI_SESSION_ROOT' "$M/conversation/launch.rs"
for f in "$P"/dsh-sdk-app "$P"/dsh-acp-app; do
  echo "${f##*/} ask tool rows $(grep -c 'id: tool-ask-user' "$f/cordis.patch.yml" || true)"
done
grep -nE 'kind: "prompt"|agent.followup|agent.model.select' "$P/dsh-sdk-jsonrpc-server/lib/index.js"
grep -nE 'already in flight|agent.followup|not resumable|cwd does not match' "$P/dsh-acp/lib/index.js"
grep -oE 'on(Request|Notification)\(methods.agent.session.[[:alnum:]]+' "$P/dsh-acp/lib/index.js"
for repo in "${ORCA_SRC:?set ORCA_SRC}" "${T3_SRC:?set T3_SRC}"; do git -C "$repo" rev-parse HEAD; done
