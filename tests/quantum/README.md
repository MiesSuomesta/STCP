# STCP Quantum Local Test

Standalone local client/server smoke and data-integrity suite for the Linux
STCP socket family. It uses the real STCP kernel socket API; it does not load,
unload, or modify the kernel module.

## ABI

- Address family: `AF_STCP` = 45
- Protocol: 253 for both transports
- TCP: `SOCK_STREAM`
- UDP: `SOCK_DGRAM`

The UDP server intentionally follows the current STCP API exercised by the
existing reference test: `socket(SOCK_DGRAM)`, `bind()`, `listen()`, then
`accept()`. This is not a generic POSIX UDP server.

## Build

```sh
make
```

## One-command test runner

Run with the STCP module already loaded:

```sh
./scripts/test-all.sh
```

Defaults:

- TCP: 1 MiB per round
- UDP: 64 KiB per round, split into 512-byte datagrams
- One round per transport
- One concurrent client/server session by default
- Loopback address `127.0.0.1`
- TCP port 19753; UDP port 19754

Example with larger transfers and repeated rounds:

```sh
./scripts/test-all.sh --tcp-bytes 16777216 --udp-bytes 262144 --rounds 5 --threads 4
```

The runner writes `stcp-local-report.json` in the current working directory.

## Concurrent sessions / worker threads

`--threads N` starts N independent client threads and N independent server
worker threads for each transport. Each worker owns a separate STCP socket and
performs the complete connect/accept, transfer, echo, and integrity-check flow
at the same time. It is not a single connection split across N threads.

The supported range is 1-128; default is 1. The requested count is reported
in live logs and in the JSON plan. Progress and byte/datagram totals are
aggregated across all `(worker, round)` pairs, while each C log line carries
its worker ID.

Example: four simultaneous TCP sessions and four simultaneous UDP sessions,
each sending 16 MiB per round for three rounds:

```sh
./scripts/test-all.sh --threads 4 --tcp-bytes 16777216 \
  --udp-bytes 262144 --rounds 3
```

This means 192 MiB of application data per direction for TCP across the four
sessions, and 3 MiB per direction for UDP. TCP and UDP suites run one after
the other; concurrency is within each transport test.

## Manual server/client

Terminal 1:

```sh
./build/stcp-local server tcp 19753 1048576 1 1
```

Terminal 2:

```sh
./build/stcp-local client tcp 127.0.0.1 19753 1048576 1 1
```

UDP:

```sh
# Terminal 1
./build/stcp-local server udp 19754 65536 1 1

# Terminal 2
./build/stcp-local client udp 127.0.0.1 19754 65536 1 1
```

## Scope and limitations

This first version validates socket creation, connect/accept, bidirectional
echo, transfer length, and deterministic payload integrity. Successful
connect/accept exercises the production handshake path, but this tool does
not independently inspect cryptographic internals or HNDL counters. Those
will be added as separate tests using the existing STCP socket options and
statistics ABI once the baseline local runner is validated.

The test suite never invokes `insmod`, `rmmod`, `modprobe`, or `make test`.
It only opens and closes its own STCP sockets.

## Live diagnostics and large runs

The runner streams server and client output to the terminal while the test is
running. C-side events include socket creation, bind/listen, accept, connect,
round start/end, transfer progress, payload verification failures, socket
close, and errno details. TCP progress is reported at approximately 1 MiB
intervals; UDP progress is reported at approximately 64 KiB intervals, with
the first few datagrams logged individually.

The default per-transport client timeout is 300 seconds and can be overridden:

```sh
./scripts/test-all.sh --timeout 600 \
  --tcp-bytes 67108864 --udp-bytes 1048576 --rounds 20
```

UDP uses 512-byte application datagrams in this test. A 64 MiB round therefore
requires 131,072 datagrams; 20 rounds require 2,621,440 datagrams. This is a
large packet-rate test, not just a bulk-byte test. Start with a smaller UDP
payload (for example 64 KiB or 1 MiB per round), verify correctness, then
increase it deliberately.

If the server exits with an error while the client is still waiting, the
runner now reports the server's diagnostic and terminates the blocked client
instead of waiting for the full client timeout. The JSON report retains both
process logs and exit statuses.


## Logging timestamps

All runner and C client/server log lines include the local calendar date and millisecond timestamp (`YYYY-MM-DD HH:MM:SS.mmm`). The runner JSON report retains its UTC ISO-8601 timestamp.


## End-of-run summary

At suite exit the runner prints a compact TCP/UDP summary with planned and
verified/echoed MiB, rounds, elapsed time, client/server exit codes, and
per-direction goodput. UDP also reports the datagram totals observed at both
ends. The JSON report stores the same per-transport metrics under `results`
and the overall duration/result under `summary`. Throughput is reported in
MiB/s; `aggregate_echo_mib_s` counts both the client-to-server and
server-to-client echo traffic.
