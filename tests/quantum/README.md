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
- Loopback address `127.0.0.1`
- TCP port 19753; UDP port 19754

Example with larger transfers and repeated rounds:

```sh
./scripts/test-all.sh --tcp-bytes 16777216 --udp-bytes 262144 --rounds 5
```

The runner writes `stcp-local-report.json` in the current working directory.

## Manual server/client

Terminal 1:

```sh
./build/stcp-local server tcp 19753 1048576 1
```

Terminal 2:

```sh
./build/stcp-local client tcp 127.0.0.1 19753 1048576 1
```

UDP:

```sh
# Terminal 1
./build/stcp-local server udp 19754 65536 1

# Terminal 2
./build/stcp-local client udp 127.0.0.1 19754 65536 1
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
