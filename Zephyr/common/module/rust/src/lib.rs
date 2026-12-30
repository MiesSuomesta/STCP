#![no_std]

extern crate alloc;

mod allocator;
mod byte_queue;
mod rx_policy;
mod crypto;
#[allow(dead_code)]
mod ed25519_identity;
mod control;
#[allow(dead_code)]
#[cfg(feature = "compression")]
mod compression;
#[cfg(not(feature = "compression"))]
#[path = "compression_types.rs"]
mod compression;
mod error;
mod ffi;
mod kdf;
mod carrier;
mod frame;
mod spinlock;
mod state;
mod session;

pub use error::StcpError;
pub use state::StcpContext;
