#!/bin/sh
set -eu
if [ "${1:-}" = "resume" ]; then id="${2:-}"; else id=""; fi
printf 'MATOU_FAKE_RELAUNCH provider=codex session_id=%s\n' "$id"
while IFS= read -r line; do
  printf 'MATOU_FAKE_INPUT %s\n' "$line"
done
