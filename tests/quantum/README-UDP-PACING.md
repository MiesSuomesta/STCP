# STCP Quantum UDP pacing patch

This patch adds `--udp-gap-us N` to the local test runner.

## Semantics

- Default: `0` (pacing disabled; existing behavior retained).
- Range: `0..60000000` microseconds (maximum 60 seconds).
- The interval is enforced independently by each UDP client worker.
- It is a minimum target gap between successive sends by that worker.
- The current UDP test is stop-and-wait: each worker waits for the echo before
  attempting the next datagram. Therefore the measured send-to-send interval
  can exceed the requested gap because it includes echo round-trip time.
- TCP is not paced and the server implementation is unchanged.

The client uses `CLOCK_MONOTONIC` and absolute `clock_nanosleep()` deadlines.
It reports per-worker minimum, average and maximum send-completion intervals.
The Python runner aggregates these values into the final summary and JSON.

## Build and run

```sh
make clean
make -j"$(nproc)"

./scripts/test-all.sh \
  --threads 16 \
  --tcp-bytes $((64*1024*1024)) \
  --udp-bytes $((64*1024*1024)) \
  --rounds 5 \
  --udp-gap-us 10
```

The full project build and live STCP run must be performed in the user's
complete checkout, because the supplied source archive intentionally contains
only the five files needed for this patch and omits the other project sources.
