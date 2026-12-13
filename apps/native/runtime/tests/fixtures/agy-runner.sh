#!/bin/sh
# Test-only driver. Never put fixture data on the command line.
set -eu
exec /bin/sh "${AGY_TEST_TRACES:?}/../agy" "$@"
