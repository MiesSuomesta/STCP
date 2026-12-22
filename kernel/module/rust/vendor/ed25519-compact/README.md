# STCP-vendored ed25519-compact

Restricted vendor of ed25519-compact 2.4.2.
Upstream: https://github.com/jedisct1/rust-ed25519-compact
Original license, upstream manifest and repository metadata are retained.

Supports public-key derivation, one-shot signing, one-shot and incremental verification.
Secret APIs are restricted and explicit zeroization paths are provided.
The caller must obtain secure random seeds and protect caller-owned buffers.
An all-zero seed currently causes a panic.

## Example

Fixed seed for documentation only; never use it in production.

```rust
use ed25519_compact::KeyPair;
let seed = [42u8; 32];
let kp = KeyPair::from_seed_ref(&seed).unwrap();
let message = b"example message";
let signature = kp.sk.sign(message, None);
assert!(kp.pk.verify(message, &signature).is_ok());
let mut verifier = kp.pk.verify_incremental(&signature).unwrap();
verifier.absorb(b"example ");
verifier.absorb(b"message");
assert!(verifier.verify().is_ok());
```

## Features

Default: none. Supported: `std`, `opt_size`, `self-verify`.
Public streaming signing, random generation, key blinding, PEM, external signature traits and vendor X25519 are unsupported.
Inactive PEM and X25519 sources are retained for provenance. STCP uses separate X25519 code.

These modifications are not an independent security certification. Ed25519 is not post-quantum.
See LICENSE.
