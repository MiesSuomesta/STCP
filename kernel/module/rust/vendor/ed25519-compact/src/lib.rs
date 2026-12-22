//! STCP-vendored Ed25519 implementation.
//!
//! Based on ed25519-compact 2.4.2.
//!
//! This vendor is restricted to the Ed25519 operations required
//! by STCP. Secret-bearing types have restricted public APIs
//! and explicit zeroization paths.
//!
//! Randomness must be provided by the caller using an
//! appropriate cryptographically secure random source.
//!
//! Example:
//!
//! ```rust
//! use ed25519_compact::KeyPair;
//!
//! // Synthetic seed for documentation only.
//! // Never use a fixed seed in production.
//! let seed = [42u8; 32];
//! let key_pair = KeyPair::from_seed_ref(&seed).unwrap();
//! let message = b"test";
//! let signature = key_pair.sk.sign(message, None);
//!
//! assert!(key_pair.pk.verify(message, &signature).is_ok());
//! assert!(key_pair.pk.verify(b"modified", &signature).is_err());
//! ```
//!
//! One-shot signing and incremental verification are supported.
//! Public streaming signing and secret-key byte export are
//! intentionally unavailable.
//!
//! Supported Cargo features:
//!
//! * `std`: standard-library error integration.
//! * `opt_size`: size-oriented compilation.
//! * `self-verify`: verify newly generated signatures.
//!
//! No optional features are enabled by default.
//!
//! X25519, PEM, key blinding, random generation and external
//! signature traits are not exposed by this vendor.
//! STCP provides its own separate X25519 implementation.

#![cfg_attr(not(feature = "std"), no_std)]
#![allow(
    clippy::needless_range_loop,
    clippy::many_single_char_names,
    clippy::unreadable_literal,
    clippy::let_and_return,
    clippy::needless_lifetimes,
    clippy::cast_lossless,
    clippy::suspicious_arithmetic_impl,
    clippy::identity_op
)]

mod common;
mod error;
mod field25519;
pub mod sha512;

pub use crate::common::*;
pub use crate::error::*;

mod ed25519;
mod edwards25519;

pub use crate::ed25519::*;

pub mod reexports {
    pub use crate::sha512;
}
