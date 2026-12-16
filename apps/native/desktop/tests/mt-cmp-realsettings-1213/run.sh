#!/bin/sh
set -eu
umask 077
cd "$(dirname "$0")"
test "${MATOU_OFFLINE_SETTINGS:-}" = 1
case "${1:-}" in claude|codex) provider=$1;; *) exit 2;; esac
/usr/bin/python3 -I negative.py
exe=$(env -i HOME="$HOME" PATH="$PATH" sh build.sh)
test -x "$exe"
# The ignored case itself must also fail before creating any bridge.
if env -i PATH=/usr/bin:/bin "$exe" installed_settings_from_desktop --ignored 2>&1 | grep -q 'missing isolation flag'; then
    echo missing-opt-in-refused
else
    exit 1
fi
fixture=$PWD
scenario=${2:-baseline}
. ./probe.sh
cd "$work"
env -i HOME="$work" TMPDIR="/tmp/${work##*/}" PATH="$work:/usr/bin:/bin" MATOU_TEST_PRIMARY_MODEL="$provider" \
  MATOU_OFFLINE_SETTINGS=1 MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 \
  MATOU_DISABLE_LIVE_EGRESS=1 MATOU_COMPOSER_V1=1 /usr/bin/python3 -I "$fixture/supervise.py" "$exe" "$scenario"
