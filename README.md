# STCP Free Core

Secure TCP Protocol (STCP) — free core source for Linux/Raspberry Pi and
basic Zephyr networking, including the MiniSDK examples.

## Components

- Linux kernel integration: `kernel/module/`
- Zephyr module and ETH/LTE core smoke example: `Zephyr/common/`
- MiniSDK examples: `MiniSDK/`

Compression, Quantum, full SDK, MQTT and CoAP implementations are not part
of this Free Core source selection. Shared APIs, wire-format declarations
and disabled feature hooks are retained where needed for the core.

## Build prerequisites

Use a matching prepared Linux kernel build tree, Rust nightly with rust-src,
and appropriate cross compiler for the Linux module. Use a compatible
external Zephyr/NCS West workspace and Zephyr SDK for the Zephyr module.
Build the free configuration with `STCP_COMPRESSION=0` and, on Linux,
`STCP_QUANTUM_CORE=0`. See the component Makefile, CMakeLists.txt and
`MiniSDK/README.md`. Prepared Linux kernel trees, external SDKs and compiled
binaries are not part of this source distribution.

## License

Project-owned non-Linux Free Core code is licensed under GNU GPLv3
(GPL-3.0-only). Linux kernel integration remains GPLv2-compatible, with
GPL-2.0-only as the default for the project-owned Linux component.

See [LICENSE-SCOPE.md](LICENSE-SCOPE.md) for precise component scope,
original notices, and third-party exceptions.

The Free Core may be used for commercial and non-commercial purposes under
the applicable open-source terms.
