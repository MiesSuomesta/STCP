# STCP Free Core — license scope

Copyright (c) Paxsudos IT, for contributions owned by Paxsudos IT.
Copyright notices and license terms for other contributions remain in effect.

## Free Core licenses

Unless a file or component carries a more specific applicable license:

- Original STCP Free Core code outside the Linux component, owned by
  Paxsudos IT and included in this repository, is licensed under the GNU
  General Public License, version 3 only (SPDX: GPL-3.0-only).
  The full text is in [LICENSE](LICENSE). This includes the project-owned
  MiniSDK, standalone tools and Zephyr Free Core.
- Original project-owned Linux kernel integration under `kernel/`, including
  the C and Rust kernel module, is licensed under GNU GPL version 2 only
  (SPDX: GPL-2.0-only). The full text is in
  [kernel/LICENSE](kernel/LICENSE). Upstream kernel components, patches,
  headers, configurations and other third-party material retain their
  original applicable terms and exceptions.
- Project-owned source shared between the Linux and Zephyr implementations
  is licensed according to the containing component above. This does not
  revoke previously granted licenses or change inherited third-party terms.

Do not infer a change to an existing file-specific license or a third-party
license from the top-level GPLv3 text. Applicable original notices prevail.
No SPDX headers or third-party source files have been rewritten.

## Third-party code and original notices

The vendored ed25519-compact library retains its MIT license and upstream
copyright notice under `Zephyr/common/module/rust/vendor/ed25519-compact/`.
Other dependencies and external build environments are governed by their
own applicable terms.

The original STCP licensing notice is retained verbatim in
`LICENSES/STCP-previous-LICENSE.txt`. The original SDK notices under
`Zephyr/original-sdk-notices/` are retained verbatim, including the
historical commercial agreement. That separate commercial agreement is
not an additional fee, restriction or prerequisite for exercising rights
granted under the GPL or any other applicable open-source license.

## Separate products

The separately packaged Compression, Quantum, full SDK, STCP-MQTT+ and
STCP-CoAP implementations are outside the Free Core source selection.
Packaging and pricing do not change the applicable copyright licenses.
Previously granted GPL rights, file-level GPL notices, third-party terms
and any applicable copyleft or source-distribution obligations remain in
effect. No paid product is required to use the Free Core.

Use, copying, modification and distribution are permitted under the
applicable licenses. The warranty disclaimers and other license conditions
are set out in those license texts.
