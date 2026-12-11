#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

THREADS="${THREADS:-128}"
CYCLES="${CYCLES:-100}"
BYTES="${BYTES:-512}"
TIMEOUT="${TIMEOUT:-180}"
SETTLE="${SETTLE:-2}"

STAMP="$(date +%Y%m%d-%H%M%S)"
OUT="${OUT:-/SSD/tmp/quantum/churn-$STAMP}"

mkdir -p "$OUT"

exec > >(tee -a "$OUT/churn.log") 2>&1

START="$(date '+%Y-%m-%d %H:%M:%S')"
START_SECONDS=$SECONDS
PASSED=0


format_duration() {
    local seconds="$1"
    printf '%02d:%02d:%02d' \
        "$((seconds / 3600))" \
        "$((seconds / 60 % 60))" \
        "$((seconds % 60))"
}

progress() {
    local phase="$1"
    local elapsed pct filled bar empty avg eta

    elapsed=$((SECONDS - START_SECONDS))
    pct=$((PASSED * 100 / CYCLES))
    filled=$((PASSED * 40 / CYCLES))

    printf -v bar '%*s' "$filled" ''
    printf -v empty '%*s' "$((40-filled))" ''

    avg="--:--:--"
    eta="--:--:--"

    if (( PASSED > 0 )); then
        avg="$(format_duration "$((elapsed / PASSED))")"
        eta="$(format_duration "$((elapsed * (CYCLES-PASSED) / PASSED))")"
    fi

    {
        echo "=============================================="
        echo "STCP QUANTUM CHURN PROGRESS"
        echo "=============================================="
        printf 'Updated:   %s\n' "$(date '+%F %T')"
        printf 'Phase:     %s\n' "$phase"
        printf 'Progress:  [%s%s] %d%%\n' \
            "${bar// /#}" "${empty// /-}" "$pct"
        printf 'Cycles:    %d/%d\n' "$PASSED" "$CYCLES"
        printf 'TCP:       %d/%d sessions\n' \
            "$((PASSED*THREADS))" "$((CYCLES*THREADS))"
        printf 'UDP:       %d/%d sessions\n' \
            "$((PASSED*THREADS))" "$((CYCLES*THREADS))"
        printf 'Total:     %d/%d sessions\n' \
            "$((PASSED*THREADS*2))" "$((CYCLES*THREADS*2))"
        printf 'Elapsed:   %s\n' "$(format_duration "$elapsed")"
        printf 'Avg cycle: %s\n' "$avg"
        printf 'ETA:       %s\n' "$eta"
        printf 'Refcnt:    %s\n' \
            "$(cat /sys/module/stcp/refcnt 2>/dev/null || echo unknown)"
        echo "=============================================="
    } > "$OUT/progress.txt.tmp"

   pncnote -a "STCP CHURN" "CHURN PROGRESS" "$(cat $OUT/progress.txt.tmp)"

    mv "$OUT/progress.txt.tmp" "$OUT/progress.txt"
    cat "$OUT/progress.txt"
}

snapshot() {
    local name="$1"

    cat /proc/meminfo > "$OUT/mem-$name.txt"
    cat /proc/net/sockstat > "$OUT/sockstat-$name.txt"
    cat /sys/module/stcp/refcnt > "$OUT/refcnt-$name.txt"
}

finish() {
    local rc=$?
    trap - EXIT

    snapshot final || rc=1

    echo
    echo "========================================"
    echo "STCP QUANTUM CHURN SUMMARY"
    echo "========================================"
    echo "Cycles passed: $PASSED/$CYCLES"
    echo "TCP sessions in passed cycles: $((PASSED * THREADS))"
    echo "UDP sessions in passed cycles: $((PASSED * THREADS))"
    echo "Total sessions in passed cycles: $((PASSED * THREADS * 2))"
    echo "Elapsed: $((SECONDS - START_SECONDS)) s"
    echo "Final module refcnt:"
    cat "$OUT/refcnt-final.txt" || rc=1
    pncnote -a "STCP CHURN" "STCP QUANTUM CHURN DONE" "Run time: $((SECONDS - START_SECONDS)) s"

    if sudo -n journalctl -k --since "$START" \
        --no-pager > "$OUT/kernel.log"; then

        if grep -Ei \
            'LIFETIME-BUG|BUG:|WARNING:|KASAN|Oops|use-after-free' \
            "$OUT/kernel.log" > "$OUT/kernel-errors.log"; then
            cat "$OUT/kernel-errors.log"
            rc=1
        fi
    else
        echo "Kernel log unavailable"
        rc=1
    fi

    if [[ "$(cat "$OUT/refcnt-final.txt")" != "0" ]]; then
        echo "ERROR: Module reference count is not zero"
        rc=1
    fi

    if (( rc == 0 && PASSED == CYCLES )); then
        progress "FINISHED - PASS"
        pncnote -a "STCP CHURN" "TEST RESULT" "Run time: $((SECONDS - START_SECONDS)) s, PASSED TEST"
        echo "OVERALL RESULT: PASS"
    else
        progress "FINISHED - FAIL"
        pncnote -a "STCP CHURN" "TEST RESULT" "Run time: $((SECONDS - START_SECONDS)) s, FAILED TEST"
        rc=1
    fi

    echo "Results: $OUT"
    exit "$rc"
}

[[ -r /sys/module/stcp/refcnt ]] || {
    echo "ERROR: STCP module not loaded"
    exit 1
}

[[ "$(cat /sys/module/stcp/refcnt)" == "0" ]] || {
    echo "ERROR: STCP module already in use"
    exit 1
}

[[ "$CYCLES" =~ ^[1-9][0-9]*$ ]] || {
    echo "ERROR: Invalid CYCLES"
    exit 1
}

sudo -v
snapshot before
trap finish EXIT

(
	echo "STCP QUANTUM CONNECT/CLOSE CHURN"
	echo "Threads: $THREADS"
	echo "Cycles: $CYCLES"
	echo "Payload: $BYTES bytes"
	echo "Results: $OUT"
) | tee /tmp/startup.$$.msg

pncnote -a "STCP CHURN" "Status" "$(cat /tmp/startup.$$.msg)"
rm -f /tmp/startup.$$.msg

for ((i=1; i<=CYCLES; i++)); do
    printf -v ID '%04d' "$i"

    echo
    echo "=== CHURN CYCLE $i/$CYCLES ==="
    progress "RUNNING cycle $i/$CYCLES (TCP then UDP)"

    python3 "$ROOT/runner/run.py" \
        --threads "$THREADS" \
        --rounds 1 \
        --tcp-bytes "$BYTES" \
        --udp-bytes "$BYTES" \
        --timeout "$TIMEOUT" \
        --memory-interval 1 \
        --memory-settle "$SETTLE" \
        --json "$OUT/cycle-$ID.json"

    snapshot "$ID"

    REFS="$(cat "$OUT/refcnt-$ID.txt")"

    if [[ "$REFS" != "0" ]]; then
        echo "ERROR: Residual module references: $REFS"
        exit 1
    fi

    PASSED=$((PASSED + 1))
    progress "COMPLETED cycle $i/$CYCLES"

    echo "CHURN_CYCLE_PASS $i/$CYCLES"
    echo "Module refcnt: $REFS"
done
