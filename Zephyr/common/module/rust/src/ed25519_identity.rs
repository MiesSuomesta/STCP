//! Ed25519 identity adapter. The caller retains ownership of the seed.
use crate::error::StcpError;
use ed25519_compact::{KeyPair, PublicKey, Signature};

pub(crate) struct Identity(KeyPair);

impl Identity {
    pub(crate) fn from_seed(seed: &[u8; 32]) -> Result<Self, StcpError> {
        KeyPair::from_seed_ref(seed).map(Self).map_err(|_| StcpError::Crypto)
    }

    pub(crate) fn public_key(&self) -> [u8; 32] {
        let mut out = [0; 32];
        out.copy_from_slice(self.0.pk.as_ref());
        out
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Result<[u8; 64], StcpError> {
        let sig = self.0.sk.try_sign(message, None)
            .map_err(|_| StcpError::Crypto)?;
        self.0.pk.verify(message, &sig).map_err(|_| StcpError::Crypto)?;
        let mut out = [0; 64];
        out.copy_from_slice(sig.as_ref());
        Ok(out)
    }
}

pub(crate) fn verify(pk: &[u8; 32], message: &[u8], sig: &[u8; 64]) -> Result<(), StcpError> {
    PublicKey::new(*pk).verify(message, &Signature::new(*sig))
        .map_err(|_| StcpError::Crypto)
}
