#![cfg_attr(not(feature = "userspace"), no_std)]

extern crate alloc;

#[cfg(not(feature = "userspace"))]
mod allocator;

pub mod benchmark;
mod byte_queue;
mod rx_policy;
mod crypto;
mod control;
mod error;
mod ffi;
mod carrier;
#[cfg(feature = "compression")]
mod compression;
#[cfg(not(feature = "compression"))]
#[path = "compression_types.rs"]
mod compression;
mod frame;
mod kdf;
mod spinlock;
mod state;
mod session;
mod p2p;

// Build-only: these modules do not participate in the legacy socket path.
#[cfg(feature = "quantum-core")]
pub mod quantum_candidate;
#[cfg(feature = "quantum-core")]
pub mod quantum_handoff;
#[cfg(feature = "quantum-core")]
pub mod quantum_wire;
#[cfg(feature = "quantum-core")]
pub mod quantum_fragment;
#[cfg(feature = "quantum-core")]
pub mod quantum_exchange;
#[cfg(feature = "quantum-core")]
pub mod quantum_admission;
#[cfg(feature = "quantum-core")]
pub mod quantum_connect;

#[cfg(feature = "quantum-core")]
#[unsafe(no_mangle)]
pub extern "C" fn stcp_q_core_abi_version() -> u32 { 0x0002_0004 }


pub use error::StcpError;
pub use state::StcpContext;

#[cfg(feature = "userspace")]
pub use ffi::{
    stcp_rust_bind,
    stcp_rust_create,
    stcp_rust_create_external_tcp_child,
    stcp_rust_is_connected,
    stcp_rust_listen,
    stcp_rust_recv,
    stcp_rust_release,
    stcp_rust_send,
    stcp_rust_set_carrier,
    stcp_rust_start_handshake,
};
