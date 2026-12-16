#!/bin/sh
set -eu

case "${0##*/}" in
    codex|fixture-codex)
        [ "$1" = --version ] || exit 1
        case "${0##*/}" in
            codex) printf 'codex-cli 0.198.0\n' ;;
            fixture-codex) printf 'codex-cli 0.201.0\n' ;;
        esac
        ;;
    fixture-shell)
        [ "$1" = -ilc ] || exit 1
        printf 'startup output\n__MATOU_LOGIN_PATH__=%s\n' "$HOME"
        ;;
    fixture-login-shell)
        [ "$1" = -ilc ] || exit 1
        printf 'probe\n' >> "$PROBE_LOG"
        printf '__MATOU_LOGIN_PATH__=%s\n' "$PATH"
        ;;
    *) exit 1 ;;
esac
