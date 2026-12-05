#!/bin/sh
set -eu

cd "$(dirname "$0")"

test_bin=$(mktemp /tmp/stcp-rx-policy.XXXXXX)
trap 'rm -f "$test_bin"' EXIT HUP INT TERM

rustc \
    --edition=2024 \
    --test \
    -O \
    -A dead_code \
    rx_policy_harness.rs \
    -o "$test_bin"

"$test_bin" rx_policy:: --nocapture
