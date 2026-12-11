#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
make -C "$ROOT" all
exec python3 "$ROOT/runner/run.py" --binary "$ROOT/build/stcp-local" "$@"
