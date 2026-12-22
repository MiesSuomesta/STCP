use core::convert::TryFrom;
use core::fmt;
use core::ops::{Deref, DerefMut};

use super::common::*;
use super::edwards25519::{
    ge_scalarmult_base, is_identity, sc_muladd, sc_reduce, sc_reject_noncanonical,
    GeP2, GeP3,
};
use super::error::Error;
use super::sha512;

/// A public key.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct PublicKey([u8; PublicKey::BYTES]);

impl PublicKey {
    /// Number of raw bytes in a public key.
    pub const BYTES: usize = 32;

    /// Creates a public key from raw bytes.
    pub fn new(pk: [u8; PublicKey::BYTES]) -> Self {
        PublicKey(pk)
    }

    /// Creates a public key from a slice.
    pub fn from_slice(pk: &[u8]) -> Result<Self, Error> {
        let mut pk_ = [0u8; PublicKey::BYTES];
        if pk.len() != pk_.len() {
            return Err(Error::InvalidPublicKey);
        }
        pk_.copy_from_slice(pk);
        Ok(PublicKey::new(pk_))
    }
}

impl Deref for PublicKey {
    type Target = [u8; PublicKey::BYTES];

    /// Returns a public key as bytes.
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for PublicKey {
    /// Returns a public key as mutable bytes.
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// A secret key.
pub struct SecretKey([u8; SecretKey::BYTES]);

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey([REDACTED])")
    }
}

impl SecretKey {
    /// Number of bytes in a secret key.
    pub const BYTES: usize = 32 + PublicKey::BYTES;

    /// Creates a secret key from raw bytes.
    ///
    /// The local input is wiped after copying.
    /// The caller remains responsible for its own copies.
    pub fn new(mut sk: [u8; SecretKey::BYTES]) -> Self {
        let mut owned = Self([0u8; Self::BYTES]);
        owned.0.copy_from_slice(&sk);
        Mem::wipe(&mut sk);
        owned
    }

    /// Creates a secret key directly in owned storage.
    ///
    /// The borrowed input is not modified.
    pub fn from_slice(sk: &[u8]) -> Result<Self, Error> {
        if sk.len() != Self::BYTES {
            return Err(Error::InvalidSecretKey);
        }

        let mut owned = Self([0u8; Self::BYTES]);
        owned.0.copy_from_slice(sk);
        Ok(owned)
    }

    /// Returns the public counterpart of a secret key.
    pub fn public_key(&self) -> PublicKey {
        let mut pk = [0u8; PublicKey::BYTES];
        pk.copy_from_slice(&self.0[Seed::BYTES..]);
        PublicKey(pk)
    }



    /// Returns `Ok(())` if the given public key is the public counterpart of
    /// this secret key.
    /// Returns `Err(Error::InvalidPublicKey)` otherwise.
    /// The public key is recomputed (not just copied) from the secret key,
    /// so this will detect corruption of the secret key.
    pub fn validate_public_key(&self, pk: &PublicKey) -> Result<(), Error> {
        let seed: &[u8; 32] =
            core::convert::TryInto::try_into(&self.0[..32])
                .map_err(|_| Error::InvalidSecretKey)?;

        if seed.iter().fold(0, |acc, x| acc | x) == 0 {
            return Err(Error::InvalidSecretKey);
        }

        let derived = KeyPair::derive_public_key(seed);

        if derived != *pk {
            return Err(Error::InvalidPublicKey);
        }

        Ok(())
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        Mem::wipe(&mut self.0)
    }
}




/// A key pair.
pub struct KeyPair {
    /// Public key part of the key pair.
    pub pk: PublicKey,
    /// Secret key part of the key pair.
    pub sk: SecretKey,
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("pk", &self.pk)
            .field("sk", &"[REDACTED]")
            .finish()
    }
}

/// An Ed25519 signature.
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
pub struct Signature([u8; Signature::BYTES]);

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("{:x?}", &self.0))
    }
}

impl TryFrom<&[u8]> for Signature {
    type Error = Error;

    fn try_from(slice: &[u8]) -> Result<Self, Self::Error> {
        Signature::from_slice(slice)
    }
}

impl AsRef<[u8]> for Signature {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Signature {
    /// Number of raw bytes in a signature.
    pub const BYTES: usize = 64;

    /// Creates a signature from raw bytes.
    pub fn new(bytes: [u8; Signature::BYTES]) -> Self {
        Signature(bytes)
    }

    /// Creates a signature key from a slice.
    pub fn from_slice(signature: &[u8]) -> Result<Self, Error> {
        let mut signature_ = [0u8; Signature::BYTES];
        if signature.len() != signature_.len() {
            return Err(Error::InvalidSignature);
        }
        signature_.copy_from_slice(signature);
        Ok(Signature::new(signature_))
    }
}

impl Deref for Signature {
    type Target = [u8; Signature::BYTES];

    /// Returns a signture as bytes.
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Signature {
    /// Returns a signature as mutable bytes.
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// The state of a streaming verification operation.
pub struct VerifyingState {
    hasher: sha512::Hash,
    signature: Signature,
    a: GeP3,
}

impl Clone for VerifyingState {
    fn clone(&self) -> Self {
        Self {
            hasher: self.hasher.snapshot(),
            signature: self.signature,
            a: self.a,
        }
    }
}

impl Drop for VerifyingState {
    fn drop(&mut self) {
        Mem::wipe(&mut self.signature.0);
    }
}

// Public-point subgroup check: multiply by the unreduced integer L.
fn is_prime_subgroup_point(p: GeP3) -> bool {
    const L: [u8; 32] = [237, 211, 245, 92, 26, 99, 18, 88, 214, 156, 247, 162, 222, 249, 222, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16];
    // Top bit of L is bit 252. Start with P, then process bits 251..0.
    let mut q = p;
    for i in (0..252).rev() {
        q = q + q;
        if (L[i / 8] >> (i % 8)) & 1 != 0 {
            q = q + p;
        }
    }
    let mut identity = [0u8; 32];
    identity[0] = 1;
    q.to_bytes() == identity
}

fn is_torsion_point(p: GeP3) -> bool {
    let p2 = p + p;
    let p4 = p2 + p2;
    let p8 = p4 + p4;
    let mut identity = [0u8; 32];
    identity[0] = 1;
    p8.to_bytes() == identity
}

impl VerifyingState {
    fn new(pk: &PublicKey, signature: &Signature) -> Result<Self, Error> {
        let r = &signature[0..32];
        let s = &signature[32..64];
        sc_reject_noncanonical(s)?;
        if is_identity(pk) || pk.iter().fold(0, |acc, x| acc | x) == 0 {
            return Err(Error::WeakPublicKey);
        }
        let a = match GeP3::from_bytes_negate_vartime(pk) {
            Some(g) => g,
            None => {
                return Err(Error::InvalidPublicKey);
            }
        };
        if is_torsion_point(a) || !is_prime_subgroup_point(a) {
            return Err(Error::WeakPublicKey);
        }
        // The decoder already rejects noncanonical y and negative zero.
        let mut canonical_pk = a.to_bytes();
        canonical_pk[31] ^= 0x80;
        if &canonical_pk[..] != &pk[..] {
            return Err(Error::InvalidPublicKey);
        }
        let mut r_bytes = [0u8; 32];
        r_bytes.copy_from_slice(r);
        let r_point = GeP3::from_bytes_vartime(&r_bytes).ok_or(Error::InvalidSignature)?;
        if is_torsion_point(r_point) || r_point.to_bytes() != r_bytes
            || !is_prime_subgroup_point(r_point) {
            return Err(Error::InvalidSignature);
        }
        let mut hasher = sha512::Hash::new();
        hasher.update(r);
        hasher.update(&pk[..]);
        Ok(VerifyingState {
            hasher,
            signature: *signature,
            a,
        })
    }

    /// Appends data to the message being verified.
    pub fn absorb(&mut self, chunk: impl AsRef<[u8]>) {
        self.hasher.update(chunk)
    }

    /// Verifies the signature and return it.
    pub fn verify(&self) -> Result<(), Error> {
        let mut expected_r_bytes = [0u8; 32];
        expected_r_bytes.copy_from_slice(&self.signature[0..32]);
        let expected_r =
            GeP3::from_bytes_vartime(&expected_r_bytes).ok_or(Error::InvalidSignature)?;
        let s = &self.signature[32..64];

        let mut hash = self.hasher.finalize_ref();
        sc_reduce(&mut hash);

        let r = GeP2::double_scalarmult_vartime(hash.as_ref(), self.a, s);
        if (expected_r - GeP3::from(r)).has_small_order() {
            Ok(())
        } else {
            Err(Error::SignatureMismatch)
        }
    }
}

impl PublicKey {
    /// Verify the signature of a multi-part message (streaming).
    pub fn verify_incremental(&self, signature: &Signature) -> Result<VerifyingState, Error> {
        VerifyingState::new(self, signature)
    }

    /// Verifies that the signature `signature` is valid for the message
    /// `message`.
    pub fn verify(&self, message: impl AsRef<[u8]>, signature: &Signature) -> Result<(), Error> {
        let mut st = VerifyingState::new(self, signature)?;
        st.absorb(message);
        st.verify()
    }
}

/// The state of a streaming signature operation.
struct SigningState {
    hasher: sha512::Hash,
    az: [u8; 64],
    nonce: [u8; 64],
    r: [u8; 32],
}

impl Drop for SigningState {
    fn drop(&mut self) {
        Mem::wipe(&mut self.az);
        Mem::wipe(&mut self.nonce);
    }
}

impl SigningState {
    fn new(nonce: &[u8; 64], az: &[u8; 64], pk_: &[u8]) -> Self {
        let r = ge_scalarmult_base(&nonce[0..32]).to_bytes();

        let mut st = sha512::Hash::new();
        st.update(&r);
        st.update(pk_);

        let mut owned = SigningState {
            hasher: st,
            nonce: [0u8; 64],
            az: [0u8; 64],
            r,
        };

        owned.nonce.copy_from_slice(nonce);
        owned.az.copy_from_slice(az);

        owned
    }

    /// Appends data to the message being signed.
    fn absorb(&mut self, chunk: impl AsRef<[u8]>) {
        self.hasher.update(chunk)
    }

    /// Computes the signature and consumes the signing state.
    ///
    /// A signing state must never be reused for another message.
    fn sign(mut self) -> Signature {
        let mut signature: [u8; 64] = [0; 64];
        signature[0..32].copy_from_slice(&self.r);
        let mut hram =
            core::mem::take(&mut self.hasher).finalize();
        sc_reduce(&mut hram);
        sc_muladd(
            &mut signature[32..64],
            &hram[0..32],
            &self.az[0..32],
            &self.nonce[0..32],
        );
        Signature(signature)
    }
}

impl SecretKey {
    /// Computes a signature for the message `message` using the secret key.
    /// The noise parameter is optional, but recommended in order to mitigate
    /// fault attacks.
    pub fn sign(&self, message: impl AsRef<[u8]>, noise: Option<Noise>) -> Signature {
        self.try_sign(message, noise).expect("Newly created signature cannot be verified")
    }

    /// Signs a message, returning any self-verification error to the caller.
    pub fn try_sign(&self, message: impl AsRef<[u8]>, noise: Option<Noise>) -> Result<Signature, Error> {
        let message = message.as_ref();
        let seed = &self.0[0..32];
        let pk = &self.0[32..64];
        let mut az = sha512::Hash::hash(seed);
        az[0] &= 248;
        az[31] &= 63;
        az[31] |= 64;
        let mut nonce = {
            let mut hasher = sha512::Hash::new();
            if let Some(noise) = noise {
                hasher.update(&noise[..]);
                hasher.update(&az[..]);
            } else {
                hasher.update(&az[32..64]);
            }
            hasher.update(message);
            let mut hash_output = hasher.finalize();
            sc_reduce(&mut hash_output[0..64]);
            hash_output
        };
        let mut st = SigningState::new(&nonce, &az, pk);

        Mem::wipe(&mut nonce);
        Mem::wipe(&mut az);

        st.absorb(message);
        let signature = st.sign();

        #[cfg(feature = "self-verify")]
        {
            PublicKey::from_slice(pk)?.verify(message, &signature)?;
        }

        Ok(signature)
    }
}

impl KeyPair {
    /// Number of bytes in a key pair.
    pub const BYTES: usize = SecretKey::BYTES;


    /// Generates a new key pair using a secret seed.
    pub fn from_seed(mut seed: Seed) -> Result<KeyPair, Error> {
        let kp = Self::from_seed_ref(seed.as_bytes());
        seed.wipe_mut();
        kp
    }

    /// Derive a key pair without taking ownership of the seed.
    /// The caller remains responsible for wiping the seed.
    pub fn from_seed_ref(seed: &[u8; 32]) -> Result<KeyPair, Error> {
        if seed.iter().fold(0, |acc, x| acc | x) == 0 {
            return Err(Error::InvalidSecretKey);
        }
        let pk = Self::derive_public_key(seed);

        let mut sk = SecretKey([0u8; 64]);
        sk.0[..32].copy_from_slice(seed);
        sk.0[32..].copy_from_slice(&pk.0);

        Ok(KeyPair { pk, sk })
    }

    /// Derive only the public key from a borrowed seed.
    /// The caller validates and owns the seed.
    fn derive_public_key(seed: &[u8; 32]) -> PublicKey {
        let mut hash_output = sha512::Hash::hash(&seed[..]);

        let mut scalar = [0u8; 32];
        scalar.copy_from_slice(&hash_output[..32]);
        Self::clamp(&mut scalar);

        Mem::wipe(&mut hash_output);

        let pk = ge_scalarmult_base(&scalar).to_bytes();

        Mem::wipe(&mut scalar);

        PublicKey(pk)
    }

    /// Creates a key pair from a slice.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, Error> {
        let sk = SecretKey::from_slice(bytes)?;
        let pk = sk.public_key();
        Ok(KeyPair { pk, sk })
    }

    /// Clamp a scalar.
    pub fn clamp(scalar: &mut [u8]) {
        scalar[0] &= 248;
        scalar[31] &= 63;
        scalar[31] |= 64;
    }



    /// Check that the public key is valid for the secret key.
    pub fn validate(&self) -> Result<(), Error> {
        self.sk.validate_public_key(&self.pk)
    }
}





/// Noise, for non-deterministic signatures.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Noise([u8; Noise::BYTES]);

impl Noise {
    /// Number of raw bytes for a noise component.
    pub const BYTES: usize = 16;

    /// Creates a new noise component from raw bytes.
    pub fn new(noise: [u8; Noise::BYTES]) -> Self {
        Noise(noise)
    }

    /// Creates noise from a slice.
    pub fn from_slice(noise: &[u8]) -> Result<Self, Error> {
        let mut noise_ = [0u8; Noise::BYTES];
        if noise.len() != noise_.len() {
            return Err(Error::InvalidNoise);
        }
        noise_.copy_from_slice(noise);
        Ok(Noise::new(noise_))
    }
}

impl Deref for Noise {
    type Target = [u8; Noise::BYTES];

    /// Returns the noise as bytes.
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Noise {
    /// Returns the noise as mutable bytes.
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}




#[test]
fn test_ed25519() {
    let kp = KeyPair::from_seed(Seed::new([42u8; 32])).unwrap();
    let message = b"Hello, World!";
    let signature = kp.sk.sign(message, None);
    assert!(kp.pk.verify(message, &signature).is_ok());
    assert!(kp.pk.verify(b"Hello, world!", &signature).is_err());
    assert_eq!(
        signature.as_ref(),
        [
            196, 182, 1, 15, 182, 182, 231, 166, 227, 62, 243, 85, 49, 174, 169, 9, 162, 196, 98,
            104, 30, 81, 22, 38, 184, 136, 253, 128, 10, 160, 128, 105, 127, 130, 138, 164, 57, 86,
            94, 160, 216, 85, 153, 139, 81, 100, 38, 124, 235, 210, 26, 95, 231, 90, 73, 206, 33,
            216, 171, 15, 188, 181, 136, 7,
        ]
    );
}






#[test]
fn test_reject_noncanonical_identity_forgery() {
    let mut noncanonical_identity = [0xff; PublicKey::BYTES];
    noncanonical_identity[0] = 0xee;
    noncanonical_identity[31] = 0x7f;
    let pk = PublicKey::new(noncanonical_identity);

    let mut forged = [0u8; Signature::BYTES];
    forged[0] = 1;
    let signature = Signature::new(forged);

    assert!(pk.verify(b"any message", &signature).is_err());
}
