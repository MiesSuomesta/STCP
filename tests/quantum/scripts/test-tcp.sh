#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
make -C "$ROOT" all
exec "$ROOT/build/stcp-local" server tcp "${1:-19753}" "${2:-1048576}" "${3:-1}" "${4:-1}"
