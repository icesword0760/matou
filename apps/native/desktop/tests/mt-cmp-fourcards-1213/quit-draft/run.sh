#!/bin/bash
set -eu
cd "$(dirname "$0")/../../../.."
if [[ ${1:-} == regression ]]; then
  for suite in 1 unseeded order owner; do
    bash desktop/tests/mt-cmp-fourcards-1213/quit-draft/run.sh "$suite"
  done
  exit
fi
work=$(mktemp -d /tmp/m4XXXXXX)
trap 'rm -rf "$work"' EXIT
mkdir -m700 "$work/h" "$work/t"
env -i PATH="$(dirname "$(command -v cargo)"):$(dirname "$(command -v node)"):/usr/bin:/bin:/usr/sbin:/sbin" HOME="$work/h" TMPDIR="$work/t" CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket) (remote unix-socket))' /bin/bash -se -- "$@" <<'ISOLATED'
umask 077
run() { cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 "$@"; }
case "${1:-}" in
  ac07)
    run -p matou-native-runtime --features conversation-fake --lib ac07 -- --test-threads=1
    exit ;;
  1|unseeded)
    export MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1
    export MATOU_FOURCARDS_RUN="$(uuidgen)" MATOU_FOURCARDS="$1"
    run -p matou-native-desktop --features conversation-fake --lib fourcards_shared -- --ignored --test-threads=1
    exit ;;
  order)
    run -p matou-native-desktop --features conversation-fake --lib reconnect_order_tests -- --test-threads=1
    exit ;;
  switch)
    run -p matou-native-runtime --features conversation-fake --test conversation_switch_contract confirmed_switch_is_single_and_reopens_the_same_fake_session -- --test-threads=1
    exit ;;
esac
if [[ ${1:-} == owner ]]; then
  run -p matou-native-runtime --features conversation-fake --lib -- quit_draft_tests restored_evidence_only_follows_original_slashes composer_switch_refuses_unverified_resume_and_changed_target --test-threads=1
  run -p matou-native-runtime --no-default-features --lib -- quit_draft_tests fourcards_unverified_owner composer_switch_refuses_unverified_resume_and_changed_target --test-threads=1
  exit
fi
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --features conversation-fake
export MATOU_CONVERSATION_FIXTURES=1 MATOU_COMPOSER_V1=1
for phase in 0 1 2 3 4 5 6 7 8 9 10 11 12; do
  if [[ $phase = 11 ]]; then unset MATOU_COMPOSER_V1; else export MATOU_COMPOSER_V1=1; fi
  export QUIT_PHASE=$phase
  run -p matou-native-desktop --features conversation-fake --lib quit_process -- --ignored --test-threads=1
  /usr/bin/python3 -I - <<'PY'
import sqlite3, os, json
from pathlib import Path
root=Path.home()/'data'
p=int(os.environ['QUIT_PHASE'])
db=sqlite3.connect(root/'matou.sqlite')
ids=list(db.execute('select id from sessions order by rowid'))
assert len(ids)==2
if not p:
    db.execute("update sessions set kind='codex'")
    db.commit()
counts=[]
for i,(key,) in enumerate(ids):
    f=root/'conversation-modes'/(key.encode().hex()+'.json')
    if not p:
        f.parent.mkdir(exist_ok=True)
        f.write_text(json.dumps(dict(conversation_mode='conversation',fixture_kind='codex',identity=f'private-{i}')))
    h=f.with_suffix('.fake.jsonl')
    counts.append(sum(json.loads(line)['type']=='user' for line in h.read_text().splitlines()) if h.exists() else 0)
print('phase',p,'deliveries',counts,flush=True)
assert counts==[int(p>=4),int(p>=2)]
PY
done
ISOLATED
