#!/bin/sh
set -eu
id=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--conversation" ]; then id="$2"; shift 2; continue; fi
  shift
 done
printf 'MATOU_FAKE_RELAUNCH provider=antigravity session_id=%s\n' "$id"
while IFS= read -r line; do
  printf 'MATOU_FAKE_INPUT %s\n' "$line"
done
