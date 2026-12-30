use core::ptr;
use core::sync::atomic;

use super::error::Error;

/// A seed, which a key pair can be derived from.
pub struct Seed([u8; Seed::BYTES]);


impl Seed {
    /// Number of raw bytes in a seed.
    pub const BYTES: usize = 32;

    /// Borrow the seed internally without copying it.
    pub(crate) fn as_bytes(&self) -> &[u8; Self::BYTES] {
        &self.0
    }

    /// Creates a seed from raw bytes.
    pub fn new(mut seed: [u8; Seed::BYTES]) -> Self {
        let mut owned = Self([0u8; Self::BYTES]);
        owned.0.copy_from_slice(&seed);
        Mem::wipe(&mut seed);
        owned
    }

    /// Creates a seed from a slice.
    pub fn from_slice(seed: &[u8]) -> Result<Self, Error> {
        if seed.len() != Self::BYTES {
            return Err(Error::InvalidSeed);
        }

        let mut owned = Self([0u8; Self::BYTES]);
        owned.0.copy_from_slice(seed);
        Ok(owned)
    }

    /// Tentatively overwrite the content of the seed with zeros.
    pub fn wipe(mut self) {
        self.wipe_mut();
    }

    /// Overwrite the content of the seed with zeros in-place.
    pub fn wipe_mut(&mut self) {
        Mem::wipe(&mut self.0)
    }
}



impl Drop for Seed {
    fn drop(&mut self) {
        self.wipe_mut();
    }
}



pub(crate) struct Mem;

impl Mem {
    #[inline]
    pub fn wipe<T: Default>(x: &mut [T]) {
        for i in 0..x.len() {
            unsafe {
                ptr::write_volatile(x.as_mut_ptr().add(i), T::default());
            }
        }
        atomic::compiler_fence(atomic::Ordering::SeqCst);
        atomic::fence(atomic::Ordering::SeqCst);
    }
}
