#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
make -C "$ROOT" all
exec "$ROOT/build/stcp-local" server udp "${1:-19754}" "${2:-65536}" "${3:-1}" "${4:-1}"
