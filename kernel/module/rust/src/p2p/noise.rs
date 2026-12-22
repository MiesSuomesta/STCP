use alloc::vec::Vec;
use core::ffi::c_int;

use ed25519_compact::{KeyPair, PublicKey, Signature};

use crate::error::StcpError;
use crate::kdf::{hash, hmac_parts};

pub const NOISE_PROTOCOL_NAME: &[u8] = b"Noise_XX_25519_ChaChaPoly_SHA256";
pub const STATIC_KEY_PREFIX: &[u8] = b"noise-libp2p-static-key:";
pub const NOISE_MAX_FRAME: usize = 65535;
pub const ED25519_KEY_TYPE: u64 = 1;

const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;

#[inline(never)]
fn wipe_secret(secret: &mut [u8]) {
    for byte in secret.iter_mut() {
        unsafe { core::ptr::write_volatile(byte, 0); }
    }
    core::sync::atomic::compiler_fence(
        core::sync::atomic::Ordering::SeqCst
    );
}

unsafe extern "C" {
    fn stcp_kernel_x25519_keypair(secret: *mut u8, public_key: *mut u8) -> c_int;
    fn stcp_kernel_x25519_shared(shared: *mut u8, secret: *const u8, peer: *const u8) -> c_int;
    fn stcp_p2p_noise_chacha_encrypt(
        key: *const u8,
        nonce: u64,
        aad: *const u8,
        aad_len: usize,
        plain: *const u8,
        plain_len: usize,
        out: *mut u8,
        out_len: usize,
    ) -> c_int;
    fn stcp_p2p_noise_chacha_decrypt(
        key: *const u8,
        nonce: u64,
        aad: *const u8,
        aad_len: usize,
        cipher: *const u8,
        cipher_len: usize,
        out: *mut u8,
        out_len: usize,
    ) -> c_int;
}

// Secret-bearing state: intentionally not Clone or Copy.
struct CipherState {
    key: Option<[u8; KEY_LEN]>,
    nonce: u64,
}

impl CipherState {
    const fn new() -> Self { Self { key: None, nonce: 0 } }
    fn clear_key(&mut self) {
        if let Some(key) = self.key.as_mut() {
            wipe_secret(key);
        }
        self.key = None;
        self.nonce = 0;
    }

    fn initialize_key(&mut self, mut key: [u8; KEY_LEN]) {
        self.clear_key();
        self.key = Some(key);
        wipe_secret(&mut key);
    }
    fn has_key(&self) -> bool { self.key.is_some() }

    fn encrypt_with_ad(&mut self, ad: &[u8], plain: &[u8]) -> Result<Vec<u8>, StcpError> {
        if !self.has_key() { return try_copy_bytes(plain); }
        if self.nonce == u64::MAX { return Err(StcpError::Protocol); }
        let key = self.key.as_ref().ok_or(StcpError::InvalidState)?;
        let mut out = Vec::new();
        let output_len = plain.len()
            .checked_add(TAG_LEN)
            .ok_or(StcpError::NoMem)?;

        out.try_reserve_exact(output_len)
            .map_err(|_| StcpError::NoMem)?;

        out.resize(output_len, 0);
        let rc = unsafe {
            stcp_p2p_noise_chacha_encrypt(
                key.as_ptr(), self.nonce,
                if ad.is_empty() { core::ptr::null() } else { ad.as_ptr() }, ad.len(),
                if plain.is_empty() { core::ptr::null() } else { plain.as_ptr() }, plain.len(),
                out.as_mut_ptr(), out.len())
        };
        if rc != 0 {
            // Backend failure may leave partial output,
            // including unauthenticated plaintext.
            wipe_secret(out.as_mut_slice());
            return Err(StcpError::Kernel(rc));
        }
        self.nonce = self.nonce.wrapping_add(1);
        Ok(out)
    }

    fn decrypt_with_ad(&mut self, ad: &[u8], cipher: &[u8]) -> Result<Vec<u8>, StcpError> {
        if !self.has_key() { return try_copy_bytes(cipher); }
        if cipher.len() < TAG_LEN || self.nonce == u64::MAX { return Err(StcpError::Protocol); }
        let key = self.key.as_ref().ok_or(StcpError::InvalidState)?;
        let mut out = Vec::new();
        out.try_reserve_exact(cipher.len() - TAG_LEN).map_err(|_| StcpError::NoMem)?;
        out.resize(cipher.len() - TAG_LEN, 0);
        let rc = unsafe {
            stcp_p2p_noise_chacha_decrypt(
                key.as_ptr(), self.nonce,
                if ad.is_empty() { core::ptr::null() } else { ad.as_ptr() }, ad.len(),
                cipher.as_ptr(), cipher.len(), out.as_mut_ptr(), out.len())
        };
        if rc != 0 {
            // Backend failure may leave partial output,
            // including unauthenticated plaintext.
            wipe_secret(out.as_mut_slice());
            return Err(StcpError::Kernel(rc));
        }
        self.nonce = self.nonce.wrapping_add(1);
        Ok(out)
    }
}

impl Drop for CipherState {
    fn drop(&mut self) {
        self.clear_key();
    }
}

struct SymmetricState {
    split_done: bool,
    ck: [u8; 32],
    h: [u8; 32],
    cipher: CipherState,
}

impl SymmetricState {
    fn new() -> Self {
        let initial = if NOISE_PROTOCOL_NAME.len() <= 32 {
            let mut p = [0u8; 32]; p[..NOISE_PROTOCOL_NAME.len()].copy_from_slice(NOISE_PROTOCOL_NAME); p
        } else {
            hash(&[NOISE_PROTOCOL_NAME])
        };
        let mut state = Self {
            split_done: false,
            ck: initial,
            h: initial,
            cipher: CipherState::new(),
        };

        /* Noise handshake initialization always performs MixHash(prologue).
         * rust-libp2p's noise::Config::new() uses an empty prologue, but
         * MixHash("") is NOT a no-op: h = HASH(h || "").
         * Missing this step leaves ck correct while h differs from the
         * responder, causing the first encrypted static key in XX message 2
         * to fail ChaChaPoly authentication with -EBADMSG. */
        state.mix_hash(&[]);
        state
    }

    fn mix_hash(&mut self, data: &[u8]) { self.h = hash(&[&self.h, data]); }

    fn hkdf2(ck: &[u8;32], ikm: &[u8]) -> ([u8;32], [u8;32]) {
        let mut temp_key = hmac_parts(ck, &[ikm]);
        let out1 = hmac_parts(&temp_key, &[&[1u8]]);
        let out2 = hmac_parts(&temp_key, &[&out1, &[2u8]]);
        wipe_secret(&mut temp_key);
        (out1, out2)
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (mut ck, mut temp_k) = Self::hkdf2(&self.ck, ikm);
        wipe_secret(&mut self.ck);
        self.ck = ck;
        wipe_secret(&mut ck);
        self.cipher.initialize_key(temp_k);
        wipe_secret(&mut temp_k);
    }

    fn encrypt_and_hash(&mut self, plain: &[u8]) -> Result<Vec<u8>, StcpError> {
        let out = self.cipher.encrypt_with_ad(&self.h, plain)?;
        self.mix_hash(&out);
        Ok(out)
    }

    fn decrypt_and_hash(&mut self, cipher: &[u8]) -> Result<Vec<u8>, StcpError> {
        let plain = self.cipher.decrypt_with_ad(&self.h, cipher)?;
        self.mix_hash(cipher);
        Ok(plain)
    }

    fn split(&mut self) -> Result<(Secret32, Secret32), StcpError> {
        if self.split_done {
            return Err(StcpError::Protocol);
        }

        self.split_done = true;

        let (mut k1, mut k2) = Self::hkdf2(&self.ck, &[]);

        let tx = Secret32::from_bytes(k1);
        wipe_secret(&mut k1);

        let rx = Secret32::from_bytes(k2);
        wipe_secret(&mut k2);

        // Handshake secrets are no longer needed after Split.
        wipe_secret(&mut self.ck);
        self.cipher.clear_key();

        // Preserve the transcript hash for channel binding.
        Ok((tx, rx))
    }
}

impl Drop for SymmetricState {
    fn drop(&mut self) {
        wipe_secret(&mut self.ck);
        wipe_secret(&mut self.h);
        // CipherState performs its own Drop cleanup.
    }
}

// Secret owner: intentionally not Clone, Copy or Debug.
struct Secret32([u8; 32]);

impl Secret32 {
    fn zeroed() -> Self {
        Self([0u8; 32])
    }

    fn from_bytes(mut bytes: [u8; 32]) -> Self {
        let secret = Self(bytes);
        wipe_secret(&mut bytes);
        secret
    }

    fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    fn clear(&mut self) {
        wipe_secret(&mut self.0);
    }
}

impl Drop for Secret32 {
    fn drop(&mut self) {
        #[cfg(test)]
        let observed = h2a_seed_observer::before(&self.0);

        self.clear();

        #[cfg(test)]
        h2a_seed_observer::after(observed, &self.0);
    }
}

fn x25519_keypair() -> Result<(Secret32,[u8;32]), StcpError> {
    let mut secret = Secret32::zeroed();
    let mut public = [0u8;32];
    let rc = unsafe { stcp_kernel_x25519_keypair(secret.as_mut_ptr(), public.as_mut_ptr()) };
    if rc != 0 { return Err(StcpError::Kernel(rc)); }
    Ok((secret, public))
}

fn x25519(secret: &Secret32, public: &[u8;32]) -> Result<Secret32, StcpError> {
    let mut shared = Secret32::zeroed();
    let rc = unsafe { stcp_kernel_x25519_shared(shared.as_mut_ptr(), secret.as_bytes().as_ptr(), public.as_ptr()) };
    if rc != 0 { return Err(StcpError::Kernel(rc)); }
    Ok(shared)
}

// Copy bytes without an infallible allocation.
fn try_copy_bytes(input: &[u8]) -> Result<Vec<u8>, StcpError> {
    let mut out = Vec::new();

    out.try_reserve_exact(input.len())
        .map_err(|_| StcpError::NoMem)?;

    out.extend_from_slice(input);
    Ok(out)
}

fn put_varint(mut v: usize, out: &mut Vec<u8>) -> Result<(), StcpError> {
    loop {
        let mut b=(v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; }
        out.try_reserve(1).map_err(|_|StcpError::NoMem)?; out.push(b); if v==0 { return Ok(()); }
    }
}

fn get_varint(input: &[u8], off: &mut usize) -> Result<usize, StcpError> {
    let mut v=0usize; let mut shift=0usize;
    loop {
        if *off >= input.len() || shift >= usize::BITS as usize { return Err(StcpError::Protocol); }
        let b=input[*off]; *off += 1; v |= ((b&0x7f) as usize) << shift;
        if b&0x80==0 { return Ok(v); } shift += 7;
    }
}

fn put_key(field: usize, wire: usize, out: &mut Vec<u8>) -> Result<(), StcpError> { put_varint((field<<3)|wire, out) }
fn put_bytes(field: usize, bytes: &[u8], out: &mut Vec<u8>) -> Result<(), StcpError> {
    put_key(field,2,out)?; put_varint(bytes.len(),out)?; out.try_reserve(bytes.len()).map_err(|_|StcpError::NoMem)?; out.extend_from_slice(bytes); Ok(())
}

pub fn encode_ed25519_public_key(pk: &[u8;32]) -> Result<Vec<u8>,StcpError> {
    let mut out=Vec::new(); put_key(1,0,&mut out)?; put_varint(ED25519_KEY_TYPE as usize,&mut out)?; put_bytes(2,pk,&mut out)?; Ok(out)
}

pub fn encode_handshake_payload(identity_key: &[u8], identity_sig: &[u8]) -> Result<Vec<u8>,StcpError> {
    let mut out=Vec::new(); put_bytes(1,identity_key,&mut out)?; put_bytes(2,identity_sig,&mut out)?; Ok(out)
}

pub fn decode_handshake_payload(input: &[u8]) -> Result<(Vec<u8>,Vec<u8>),StcpError> {
    let mut off=0usize; let mut key=None; let mut sig=None;
    while off<input.len() {
        let tag=get_varint(input,&mut off)?; let field=tag>>3; let wire=tag&7;
        if wire != 2 { return Err(StcpError::Protocol); }
        let len=get_varint(input,&mut off)?; let end=off.checked_add(len).ok_or(StcpError::Protocol)?; if end>input.len(){return Err(StcpError::Protocol);}
        match field {
            1 => key = Some(try_copy_bytes(&input[off..end])?),
            2 => sig = Some(try_copy_bytes(&input[off..end])?),
            _ => {}
        }
        off=end;
    }
    Ok((key.ok_or(StcpError::Protocol)?, sig.ok_or(StcpError::Protocol)?))
}

fn decode_ed25519_public_key(input:&[u8])->Result<[u8;32],StcpError>{
    let mut off=0usize; let mut ty=None; let mut data=None;
    while off<input.len(){let tag=get_varint(input,&mut off)?;let field=tag>>3;let wire=tag&7;match (field,wire){
        (1,0)=>ty=Some(get_varint(input,&mut off)? as u64),
        (2,2)=>{let n=get_varint(input,&mut off)?;let end=off.checked_add(n).ok_or(StcpError::Protocol)?;if end>input.len(){return Err(StcpError::Protocol);}data=Some(&input[off..end]);off=end;},
        (_,0)=>{let _=get_varint(input,&mut off)?;},
        (_,2)=>{let n=get_varint(input,&mut off)?;off=off.checked_add(n).ok_or(StcpError::Protocol)?;if off>input.len(){return Err(StcpError::Protocol);}},
        _=>return Err(StcpError::Protocol)}}
    if ty!=Some(ED25519_KEY_TYPE){return Err(StcpError::Protocol);}let d=data.ok_or(StcpError::Protocol)?;if d.len()!=32{return Err(StcpError::Protocol);}let mut pk=[0u8;32];pk.copy_from_slice(d);Ok(pk)
}


pub fn make_ed25519_identity(mut seed_bytes: [u8;32], static_public: &[u8;32]) -> Result<(Vec<u8>,Vec<u8>),StcpError> {
    let mut owned = Secret32::zeroed();
    owned.0.copy_from_slice(&seed_bytes);
    wipe_secret(&mut seed_bytes);
    make_ed25519_identity_ref(owned.as_bytes(), static_public)
}

fn make_ed25519_identity_ref(
    seed_bytes: &[u8;32],
    static_public: &[u8;32],
) -> Result<(Vec<u8>,Vec<u8>),StcpError> {
    if seed_bytes.iter().all(|b| *b == 0) { return Err(StcpError::Crypto); }
    let kp = KeyPair::from_seed_ref(seed_bytes)
        .map_err(|_| StcpError::Crypto)?;
    let identity_key = encode_ed25519_public_key(kp.pk.as_ref().try_into().map_err(|_|StcpError::Crypto)?)?;
    let mut signed=Vec::new(); signed.try_reserve_exact(STATIC_KEY_PREFIX.len()+32).map_err(|_|StcpError::NoMem)?;
    signed.extend_from_slice(STATIC_KEY_PREFIX); signed.extend_from_slice(static_public);
    let sig = kp.sk.try_sign(&signed, None)
        .map_err(|_| StcpError::Crypto)?;
    Ok((identity_key, try_copy_bytes(sig.as_ref())?))
}

pub fn verify_identity_payload(payload:&[u8], remote_static:&[u8;32])->Result<Vec<u8>,StcpError>{
    let (identity_key,sig_bytes)=decode_handshake_payload(payload)?;
    let pk_bytes=decode_ed25519_public_key(&identity_key)?;
    if sig_bytes.len()!=64{return Err(StcpError::Protocol);}
    let pk=PublicKey::from_slice(&pk_bytes).map_err(|_|StcpError::Crypto)?;
    let sig=Signature::from_slice(&sig_bytes).map_err(|_|StcpError::Crypto)?;
    let mut signed=Vec::new(); signed.try_reserve_exact(STATIC_KEY_PREFIX.len()+32).map_err(|_|StcpError::NoMem)?;
    signed.extend_from_slice(STATIC_KEY_PREFIX); signed.extend_from_slice(remote_static);
    pk.verify(&signed,&sig).map_err(|_|StcpError::Crypto)?;
    Ok(identity_key)
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum NoiseStep { WaitMessage1, WaitMessage2, Complete, Failed }

pub struct NoiseInitiator {
    symmetric: SymmetricState,
    e_secret:Secret32,
    e_public:[u8;32],
    s_secret:Secret32,
    s_public:[u8;32],
    identity_key:Vec<u8>,
    identity_sig:Vec<u8>,
    step:NoiseStep,
    pub remote_identity_key:Option<Vec<u8>>,
    tx_key:Option<Secret32>,
    rx_key:Option<Secret32>,
}

impl NoiseInitiator {
    pub(super) fn fail_handshake(&mut self) {
        self.step = NoiseStep::Failed;

        self.e_secret.clear();
        self.s_secret.clear();

        self.symmetric.split_done = true;
        wipe_secret(&mut self.symmetric.ck);
        wipe_secret(&mut self.symmetric.h);
        self.symmetric.cipher.clear_key();

        if let Some(key) = self.tx_key.as_mut() {
            key.clear();
        }
        if let Some(key) = self.rx_key.as_mut() {
            key.clear();
        }

        self.tx_key = None;
        self.rx_key = None;
        self.remote_identity_key = None;
    }

    pub fn from_identity_seed(mut seed:[u8;32])->Result<Self,StcpError>{
        let mut owned = Secret32::zeroed();
        owned.0.copy_from_slice(&seed);
        wipe_secret(&mut seed);
        Self::from_identity_secret(&owned)
    }

    /// Caller must provide a readable 32-byte seed.
    pub(super) unsafe fn from_identity_seed_ptr(
        seed: *const u8,
    ) -> Result<Self, StcpError> {
        if seed.is_null() {
            return Err(StcpError::Protocol);
        }

        let mut owned = Secret32::zeroed();

        unsafe {
            core::ptr::copy_nonoverlapping(
                seed,
                owned.as_mut_ptr(),
                32,
            );
        }

        Self::from_identity_secret(&owned)
    }

    fn from_identity_secret(seed: &Secret32)->Result<Self,StcpError>{
        let (s_secret,s_public)=x25519_keypair()?;
        let (identity_key,identity_sig)=make_ed25519_identity_ref(
            seed.as_bytes(), &s_public
        )?;
        Self::new_owned(s_secret,s_public,identity_key,identity_sig)
    }

    pub fn new(mut s_secret:[u8;32],s_public:[u8;32],identity_key:Vec<u8>,identity_sig:Vec<u8>)->Result<Self,StcpError>{
        let owned = Secret32::from_bytes(s_secret);
        wipe_secret(&mut s_secret);
        Self::new_owned(owned,s_public,identity_key,identity_sig)
    }

    fn new_owned(s_secret:Secret32,s_public:[u8;32],identity_key:Vec<u8>,identity_sig:Vec<u8>)->Result<Self,StcpError>{
        let (e_secret,e_public)=x25519_keypair()?;
        Ok(Self{symmetric:SymmetricState::new(),e_secret,e_public,s_secret,s_public,identity_key,identity_sig,step:NoiseStep::WaitMessage1,remote_identity_key:None,tx_key:None,rx_key:None})
    }

    pub fn write_message1(&mut self)->Result<Vec<u8>,StcpError>{
        if self.step == NoiseStep::Failed
            || self.step == NoiseStep::Complete
        {
            return Err(StcpError::Protocol);
        }

        if self.step != NoiseStep::WaitMessage1 {
            self.fail_handshake();
            return Err(StcpError::Protocol);
        }

        let result = self.write_message1_inner();

        if result.is_err() {
            self.fail_handshake();
        }

        result
    }

    fn write_message1_inner(&mut self)->Result<Vec<u8>,StcpError>{
        let mut msg=Vec::new();
        msg.try_reserve_exact(32).map_err(|_|StcpError::NoMem)?;
        msg.extend_from_slice(&self.e_public);
        self.symmetric.mix_hash(&self.e_public);
        /* XX message 1 still processes the (empty) handshake payload.
         * With no cipher key yet this emits zero bytes but MUST MixHash(""). */
        let empty=self.symmetric.encrypt_and_hash(&[])?;
        debug_assert!(empty.is_empty());
        self.step = NoiseStep::WaitMessage2;
        Ok(msg)
    }

    pub fn read_message2_write_message3(&mut self,msg2:&[u8])->Result<Vec<u8>,StcpError>{
        if self.step == NoiseStep::Failed
            || self.step == NoiseStep::Complete
        {
            return Err(StcpError::Protocol);
        }

        if self.step != NoiseStep::WaitMessage2 {
            self.fail_handshake();
            return Err(StcpError::Protocol);
        }

        let result = self.read_message2_write_message3_inner(msg2);

        if result.is_err() {
            self.fail_handshake();
        }

        result
    }

    fn read_message2_write_message3_inner(&mut self,msg2:&[u8])->Result<Vec<u8>,StcpError>{
        if self.step!=NoiseStep::WaitMessage2 || msg2.len()<32+48+16{return Err(StcpError::Protocol);}
        let mut re=[0u8;32];re.copy_from_slice(&msg2[..32]);self.symmetric.mix_hash(&re);
        let ee=x25519(&self.e_secret,&re)?;self.symmetric.mix_key(ee.as_bytes());drop(ee);
        let rs_plain=self.symmetric.decrypt_and_hash(&msg2[32..80])?;if rs_plain.len()!=32{return Err(StcpError::Protocol);}let mut rs=[0u8;32];rs.copy_from_slice(&rs_plain);
        let es=x25519(&self.e_secret,&rs)?;self.symmetric.mix_key(es.as_bytes());drop(es);
        self.e_secret.clear();
        let remote_payload=self.symmetric.decrypt_and_hash(&msg2[80..])?;
        self.remote_identity_key=Some(verify_identity_payload(&remote_payload,&rs)?);

        let enc_s=self.symmetric.encrypt_and_hash(&self.s_public)?;
        let se=x25519(&self.s_secret,&re)?;self.symmetric.mix_key(se.as_bytes());drop(se);
        self.s_secret.clear();
        let payload=encode_handshake_payload(&self.identity_key,&self.identity_sig)?;
        let enc_payload=self.symmetric.encrypt_and_hash(&payload)?;

        let output_len = enc_s.len()
            .checked_add(enc_payload.len())
            .ok_or(StcpError::NoMem)?;

        let mut msg3 = Vec::new();

        msg3.try_reserve_exact(output_len)
            .map_err(|_| StcpError::NoMem)?;

        msg3.extend_from_slice(&enc_s);
        msg3.extend_from_slice(&enc_payload);
        let (k1,k2)=self.symmetric.split()?;self.tx_key=Some(k1);self.rx_key=Some(k2);self.step=NoiseStep::Complete;Ok(msg3)
    }

    pub fn complete(&self)->bool{self.step==NoiseStep::Complete}
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum ResponderStep { WaitMessage1, WaitMessage3, Complete, Failed }

pub struct NoiseResponder {
    symmetric: SymmetricState,
    e_secret:Option<Secret32>,
    s_secret:Secret32,
    s_public:[u8;32],
    identity_key:Vec<u8>,
    identity_sig:Vec<u8>,
    step:ResponderStep,
    pub remote_identity_key:Option<Vec<u8>>,
    tx_key:Option<Secret32>,
    rx_key:Option<Secret32>,
}

impl NoiseResponder {
    pub(super) fn fail_handshake(&mut self) {
        self.step = ResponderStep::Failed;

        if let Some(secret) = self.e_secret.as_mut() {
            secret.clear();
        }
        self.e_secret = None;
        self.s_secret.clear();

        self.symmetric.split_done = true;
        wipe_secret(&mut self.symmetric.ck);
        wipe_secret(&mut self.symmetric.h);
        self.symmetric.cipher.clear_key();

        if let Some(key) = self.tx_key.as_mut() {
            key.clear();
        }
        if let Some(key) = self.rx_key.as_mut() {
            key.clear();
        }

        self.tx_key = None;
        self.rx_key = None;
        self.remote_identity_key = None;
    }

    pub fn from_identity_seed(mut seed:[u8;32])->Result<Self,StcpError>{
        let mut owned = Secret32::zeroed();
        owned.0.copy_from_slice(&seed);
        wipe_secret(&mut seed);
        Self::from_identity_secret(&owned)
    }

    /// Caller must provide a readable 32-byte seed.
    pub(super) unsafe fn from_identity_seed_ptr(
        seed: *const u8,
    ) -> Result<Self, StcpError> {
        if seed.is_null() {
            return Err(StcpError::Protocol);
        }

        let mut owned = Secret32::zeroed();

        unsafe {
            core::ptr::copy_nonoverlapping(
                seed,
                owned.as_mut_ptr(),
                32,
            );
        }

        Self::from_identity_secret(&owned)
    }

    fn from_identity_secret(seed: &Secret32)->Result<Self,StcpError>{
        let (s_secret,s_public)=x25519_keypair()?;
        let (identity_key,identity_sig)=make_ed25519_identity_ref(
            seed.as_bytes(), &s_public
        )?;
        Ok(Self{
            symmetric:SymmetricState::new(),
            e_secret:None,
            s_secret,
            s_public,
            identity_key,
            identity_sig,
            step:ResponderStep::WaitMessage1,
            remote_identity_key:None,
            tx_key:None,
            rx_key:None,
        })
    }

    pub fn read_message1_write_message2(&mut self,msg1:&[u8])->Result<Vec<u8>,StcpError>{
        if self.step == ResponderStep::Failed
            || self.step == ResponderStep::Complete
        {
            return Err(StcpError::Protocol);
        }

        if self.step != ResponderStep::WaitMessage1 {
            self.fail_handshake();
            return Err(StcpError::Protocol);
        }

        let result = self.read_message1_write_message2_inner(msg1);

        if result.is_err() {
            self.fail_handshake();
        }

        result
    }

    fn read_message1_write_message2_inner(&mut self,msg1:&[u8])->Result<Vec<u8>,StcpError>{
        if self.step!=ResponderStep::WaitMessage1 || msg1.len()!=32{return Err(StcpError::Protocol);}

        let mut re=[0u8;32];
        re.copy_from_slice(msg1);
        self.symmetric.mix_hash(&re);
        let empty=self.symmetric.decrypt_and_hash(&[])?;
        debug_assert!(empty.is_empty());

        let (e_secret,e_public)=x25519_keypair()?;
        self.symmetric.mix_hash(&e_public);
        let ee=x25519(&e_secret,&re)?;
        self.symmetric.mix_key(ee.as_bytes());drop(ee);

        let enc_s=self.symmetric.encrypt_and_hash(&self.s_public)?;
        let es=x25519(&self.s_secret,&re)?;
        self.symmetric.mix_key(es.as_bytes());drop(es);
        self.s_secret.clear();
        let payload=encode_handshake_payload(&self.identity_key,&self.identity_sig)?;
        let enc_payload=self.symmetric.encrypt_and_hash(&payload)?;

        let mut msg2=Vec::new();
        let output_len = 32usize
            .checked_add(enc_s.len())
            .and_then(|n| n.checked_add(enc_payload.len()))
            .ok_or(StcpError::NoMem)?;

        msg2.try_reserve_exact(output_len)
            .map_err(|_| StcpError::NoMem)?;
        msg2.extend_from_slice(&e_public);
        msg2.extend_from_slice(&enc_s);
        msg2.extend_from_slice(&enc_payload);

        self.e_secret=Some(e_secret);
        self.step=ResponderStep::WaitMessage3;
        Ok(msg2)
    }

    pub fn read_message3(&mut self,msg3:&[u8])->Result<(),StcpError>{
        if self.step == ResponderStep::Failed
            || self.step == ResponderStep::Complete
        {
            return Err(StcpError::Protocol);
        }

        if self.step != ResponderStep::WaitMessage3 {
            self.fail_handshake();
            return Err(StcpError::Protocol);
        }

        let result = self.read_message3_inner(msg3);

        if result.is_err() {
            self.fail_handshake();
        }

        result
    }

    fn read_message3_inner(&mut self,msg3:&[u8])->Result<(),StcpError>{
        if self.step!=ResponderStep::WaitMessage3 || msg3.len()<48+16{return Err(StcpError::Protocol);}
        let e_secret=self.e_secret.as_ref().ok_or(StcpError::InvalidState)?;

        let rs_plain=self.symmetric.decrypt_and_hash(&msg3[..48])?;
        if rs_plain.len()!=32{return Err(StcpError::Protocol);}
        let mut rs=[0u8;32];
        rs.copy_from_slice(&rs_plain);

        let se=x25519(e_secret,&rs)?;
        self.symmetric.mix_key(se.as_bytes());drop(se);
        if let Some(secret) = self.e_secret.as_mut() {
            secret.clear();
        }
        self.e_secret = None;
        let remote_payload=self.symmetric.decrypt_and_hash(&msg3[48..])?;
        self.remote_identity_key=Some(verify_identity_payload(&remote_payload,&rs)?);

        let (k1,k2)=self.symmetric.split()?;
        /* Split is ordered initiator -> responder, responder -> initiator. */
        self.rx_key=Some(k1);
        self.tx_key=Some(k2);
        self.step=ResponderStep::Complete;
        Ok(())
    }

    pub fn complete(&self)->bool{self.step==ResponderStep::Complete}
}

pub fn encode_noise_frame(msg:&[u8],out:&mut Vec<u8>)->Result<(),StcpError>{
    if msg.len()>NOISE_MAX_FRAME{return Err(StcpError::Protocol);}out.try_reserve(msg.len()+2).map_err(|_|StcpError::NoMem)?;out.extend_from_slice(&(msg.len() as u16).to_be_bytes());out.extend_from_slice(msg);Ok(())
}

pub fn decode_noise_frame(input:&[u8])->Result<Option<(usize,usize)>,StcpError>{
    if input.len()<2{return Ok(None);}let n=u16::from_be_bytes([input[0],input[1]]) as usize;if input.len()<n+2{return Ok(None);}Ok(Some((2,n)))
}

pub fn selftest()->Result<(),StcpError>{
    if hash(&[b"abc"]) != [0xba,0x78,0x16,0xbf,0x8f,0x01,0xcf,0xea,0x41,0x41,0x40,0xde,0x5d,0xae,0x22,0x23,0xb0,0x03,0x61,0xa3,0x96,0x17,0x7a,0x9c,0xb4,0x10,0xff,0x61,0xf2,0x00,0x15,0xad]{return Err(StcpError::Crypto);}
    let pk=[0x11u8;32];let enc=encode_ed25519_public_key(&pk)?;if enc.len()!=36||enc[0]!=0x08||enc[1]!=0x01||enc[2]!=0x12||enc[3]!=0x20{return Err(StcpError::Protocol);}
    let payload=encode_handshake_payload(&enc,&[0x22u8;64])?;let (k,s)=decode_handshake_payload(&payload)?;if k!=enc||s!=[0x22u8;64]{return Err(StcpError::Protocol);}
    let static_pub=[0x33u8;32];let (ik,isig)=make_ed25519_identity([0x44u8;32],&static_pub)?;let ip=encode_handshake_payload(&ik,&isig)?;let verified=verify_identity_payload(&ip,&static_pub)?;if verified!=ik{return Err(StcpError::Crypto);}
    let mut f=Vec::new();encode_noise_frame(&[1,2,3],&mut f)?;if f!=[0,3,1,2,3]{return Err(StcpError::Protocol);}match decode_noise_frame(&f)?{Some((2,3))=>{},_=>return Err(StcpError::Protocol)}
    let st=SymmetricState::new();
    let mut expected = [0u8; 32];
    expected.copy_from_slice(NOISE_PROTOCOL_NAME);
    let expected_h = hash(&[expected.as_slice(), b""]);
    if st.ck != expected || st.h != expected_h { return Err(StcpError::Protocol); }

    /* Exercise the complete XX exchange in-kernel.  This catches responder
     * regressions on both Linux and Raspberry Pi because the shared Rust core
     * uses the platform's X25519 and ChaChaPoly implementations here. */
    let mut initiator=NoiseInitiator::from_identity_seed([0x51u8;32])?;
    let mut responder=NoiseResponder::from_identity_seed([0xa7u8;32])?;
    let msg1=initiator.write_message1()?;
    let msg2=responder.read_message1_write_message2(&msg1)?;
    let msg3=initiator.read_message2_write_message3(&msg2)?;
    responder.read_message3(&msg3)?;
    if !initiator.complete() || !responder.complete(){return Err(StcpError::Protocol);}
    if initiator.tx_key.as_ref().map(Secret32::as_bytes)
        != responder.rx_key.as_ref().map(Secret32::as_bytes)
        || initiator.rx_key.as_ref().map(Secret32::as_bytes)
        != responder.tx_key.as_ref().map(Secret32::as_bytes)
        || initiator.tx_key.is_none()
        || initiator.rx_key.is_none()
    {
        return Err(StcpError::Crypto);
    }
    if initiator.remote_identity_key.is_none() || responder.remote_identity_key.is_none() {
        return Err(StcpError::Crypto);
    }
    Ok(())
}


#[cfg(test)]
mod h2a_f07_noise_lifecycle_tests {
    use super::*;

    fn assert_symmetric_cleared(state: &SymmetricState) {
        assert_eq!(state.ck, [0u8; 32]);
        assert!(state.cipher.key.is_none());
        assert_eq!(state.cipher.nonce, 0);
    }


    fn new_pair() -> (NoiseInitiator, NoiseResponder) {
        (
            NoiseInitiator::from_identity_seed([0x51; 32])
                .unwrap(),
            NoiseResponder::from_identity_seed([0xA7; 32])
                .unwrap(),
        )
    }

    fn assert_initiator_failed(i: &mut NoiseInitiator) {
        assert!(i.step == NoiseStep::Failed);
        assert!(!i.complete());

        assert!(i.e_secret.as_bytes() == &[0u8; 32]);
        assert!(i.s_secret.as_bytes() == &[0u8; 32]);

        assert_symmetric_cleared(&i.symmetric);

        assert_eq!(i.symmetric.h, [0u8; 32]);
        assert!(i.symmetric.split_done);

        assert!(i.tx_key.is_none());
        assert!(i.rx_key.is_none());
        assert!(i.remote_identity_key.is_none());

        assert!(i.symmetric.split().is_err());
    }

    fn assert_responder_failed(r: &mut NoiseResponder) {
        assert!(r.step == ResponderStep::Failed);
        assert!(!r.complete());

        assert!(r.e_secret.is_none());
        assert!(r.s_secret.as_bytes() == &[0u8; 32]);

        assert_symmetric_cleared(&r.symmetric);

        assert_eq!(r.symmetric.h, [0u8; 32]);
        assert!(r.symmetric.split_done);

        assert!(r.tx_key.is_none());
        assert!(r.rx_key.is_none());
        assert!(r.remote_identity_key.is_none());

        assert!(r.symmetric.split().is_err());
    }


    unsafe extern "C" {
        fn stcp_test_rng_arm(fail_at: u32);
        fn stcp_test_rng_calls() -> u32;
        fn stcp_test_rng_hits() -> u32;
        fn stcp_test_rng_reset();
    }

    struct RngFault;

    impl RngFault {
        fn arm(fail_at: u32) -> Self {
            assert!(fail_at > 0);
            unsafe { stcp_test_rng_arm(fail_at); }
            Self
        }

        fn assert_hit(&self, expected_calls: u32) {
            unsafe {
                assert_eq!(
                    stcp_test_rng_calls(),
                    expected_calls
                );
                assert_eq!(stcp_test_rng_hits(), 1);
            }
        }
    }

    impl Drop for RngFault {
        fn drop(&mut self) {
            unsafe { stcp_test_rng_reset(); }
        }
    }

    fn assert_rng_recovery() {
        let (mut i, mut r) = new_pair();

        let m1 = i.write_message1().unwrap();
        let m2 = r.read_message1_write_message2(&m1).unwrap();
        let m3 = i.read_message2_write_message3(&m2).unwrap();

        r.read_message3(&m3).unwrap();

        assert!(i.complete());
        assert!(r.complete());
    }


    unsafe extern "C" {
        fn stcp_test_dh_arm(fail_at: u32);
        fn stcp_test_dh_calls() -> u32;
        fn stcp_test_dh_hits() -> u32;
        fn stcp_test_dh_reset();
    }

    struct DhFault;

    impl DhFault {
        fn arm(fail_at: u32) -> Self {
            assert!(fail_at > 0);
            unsafe { stcp_test_dh_arm(fail_at); }
            Self
        }

        fn assert_hit(&self, expected_calls: u32) {
            unsafe {
                assert_eq!(
                    stcp_test_dh_calls(),
                    expected_calls
                );

                assert_eq!(stcp_test_dh_hits(), 1);
            }
        }
    }

    impl Drop for DhFault {
        fn drop(&mut self) {
            unsafe { stcp_test_dh_reset(); }
        }
    }

    fn inject_initiator_dh_failure(fail_at: u32) {
        for _ in 0..32 {
            let (mut i, mut r) = new_pair();

            let m1 = i.write_message1().unwrap();

            let m2 = r
                .read_message1_write_message2(&m1)
                .unwrap();

            let fault = DhFault::arm(fail_at);

            assert!(matches!(
                i.read_message2_write_message3(&m2),
                Err(StcpError::Kernel(-129))
            ));

            fault.assert_hit(fail_at);

            assert_initiator_failed(&mut i);

            drop(fault);

            // A valid message cannot revive Failed.
            assert!(
                i.read_message2_write_message3(&m2)
                    .is_err()
            );

            assert!(i.write_message1().is_err());

            assert_initiator_failed(&mut i);

            // Fresh connections remain functional.
            assert_rng_recovery();
        }
    }

    fn inject_responder_message2_dh_failure(fail_at: u32) {
        for _ in 0..32 {
            let (mut i, mut r) = new_pair();

            let m1 = i.write_message1().unwrap();

            let fault = DhFault::arm(fail_at);

            assert!(matches!(
                r.read_message1_write_message2(&m1),
                Err(StcpError::Kernel(-129))
            ));

            fault.assert_hit(fail_at);

            assert_responder_failed(&mut r);

            drop(fault);

            assert!(
                r.read_message1_write_message2(&m1)
                    .is_err()
            );

            assert_responder_failed(&mut r);

            assert_rng_recovery();
        }
    }


    unsafe extern "C" {
        fn stcp_test_aead_arm(direction: u32, fail_at: u32);
        fn stcp_test_aead_calls() -> u32;
        fn stcp_test_aead_hits() -> u32;
        fn stcp_test_aead_reset();
        fn stcp_test_aead_wipe_checked() -> u32;
        fn stcp_test_aead_wipe_dirty() -> u32;
        fn stcp_test_aead_wipe_empty() -> u32;
        fn stcp_test_aead_wipe_invalid() -> u32;
        fn stcp_test_aead_wipe_pending() -> u32;

    }

    struct AeadFault;

    impl AeadFault {
        fn arm(direction: u32, fail_at: u32) -> Self {
            unsafe {
                stcp_test_aead_arm(direction, fail_at);
            }
            Self
        }

        fn assert_hit(&self, calls: u32) {
            unsafe {
                assert_eq!(stcp_test_aead_calls(), calls);
                assert_eq!(stcp_test_aead_hits(), 1);
                assert_eq!(stcp_test_aead_wipe_dirty(), 0);
                assert_eq!(stcp_test_aead_wipe_invalid(), 0);
                assert_eq!(stcp_test_aead_wipe_pending(), 0);
                assert_eq!(
                    stcp_test_aead_wipe_checked()
                        + stcp_test_aead_wipe_empty(),
                    1
                );
            }
        }
    }

    impl Drop for AeadFault {
        fn drop(&mut self) {
            unsafe { stcp_test_aead_reset(); }
        }
    }

    fn aead_nonce_failure(direction: u32) {
        for size in [0usize, 1, 16, 32, 255, 1024] {
            for _ in 0..32 {
                let mut tx = CipherState::new();
                let mut rx = CipherState::new();

                tx.initialize_key([0x51; 32]);
                rx.initialize_key([0x51; 32]);

                tx.nonce = 7;
                rx.nonce = 7;

                let mut plain = Vec::new();
                plain.resize(size, 0xA7);

                if direction == 1 {
                    let fault = AeadFault::arm(1, 1);

                    assert!(matches!(
                        tx.encrypt_with_ad(b"h2a", &plain),
                        Err(StcpError::Kernel(-74))
                    ));

                    fault.assert_hit(1);
                    unsafe {
                        let empty =
                            u32::from(direction == 2 && size == 0);

                        assert_eq!(
                            stcp_test_aead_wipe_empty(),
                            empty
                        );

                        assert_eq!(
                            stcp_test_aead_wipe_checked(),
                            1 - empty
                        );
                    }

                    assert_eq!(tx.nonce, 7);
                    drop(fault);

                    // Discard the failed cipher state.
                    // Recovery uses a different key.
                    tx.initialize_key([0xA7; 32]);
                    rx.initialize_key([0xA7; 32]);
                }

                let encrypted =
                    tx.encrypt_with_ad(b"h2a", &plain).unwrap();

                if direction == 2 {
                    let fault = AeadFault::arm(2, 1);

                    assert!(matches!(
                        rx.decrypt_with_ad(b"h2a", &encrypted),
                        Err(StcpError::Kernel(-74))
                    ));

                    fault.assert_hit(1);
                    unsafe {
                        let empty =
                            u32::from(direction == 2 && size == 0);

                        assert_eq!(
                            stcp_test_aead_wipe_empty(),
                            empty
                        );

                        assert_eq!(
                            stcp_test_aead_wipe_checked(),
                            1 - empty
                        );
                    }

                    assert_eq!(rx.nonce, 7);
                    drop(fault);
                }

                let decoded =
                    rx.decrypt_with_ad(b"h2a", &encrypted).unwrap();

                assert_eq!(decoded, plain);
                assert_eq!(tx.nonce, rx.nonce);
                assert_eq!(
                    rx.nonce,
                    if direction == 1 { 1 } else { 8 }
                );
            }
        }
    }

    #[test]
    fn h2a_noise_aead_encrypt_nonce_failure() {
        aead_nonce_failure(1);
    }

    #[test]
    fn h2a_noise_aead_decrypt_nonce_failure() {
        aead_nonce_failure(2);
    }

    fn aead_handshake_failure(stage: u32) {
        for fail_at in [1u32, 2] {
            for _ in 0..32 {
                let (mut i, mut r) = new_pair();
                let m1 = i.write_message1().unwrap();

                if stage == 1 {
                    let fault = AeadFault::arm(1, fail_at);

                    assert!(matches!(
                        r.read_message1_write_message2(&m1),
                        Err(StcpError::Kernel(-74))
                    ));

                    fault.assert_hit(fail_at);
                    unsafe {
                        assert_eq!(stcp_test_aead_wipe_checked(), 1);
                        assert_eq!(stcp_test_aead_wipe_empty(), 0);
                    }
                    assert_responder_failed(&mut r);
                    drop(fault);

                    assert!(
                        r.read_message1_write_message2(&m1)
                            .is_err()
                    );

                    assert_responder_failed(&mut r);
                } else {
                    let m2 = r
                        .read_message1_write_message2(&m1)
                        .unwrap();

                    if stage == 2 || stage == 3 {
                        let direction =
                            if stage == 2 { 2 } else { 1 };

                        let fault =
                            AeadFault::arm(direction, fail_at);

                        assert!(matches!(
                            i.read_message2_write_message3(&m2),
                            Err(StcpError::Kernel(-74))
                        ));

                        fault.assert_hit(fail_at);
                    unsafe {
                        assert_eq!(stcp_test_aead_wipe_checked(), 1);
                        assert_eq!(stcp_test_aead_wipe_empty(), 0);
                    }
                        assert_initiator_failed(&mut i);
                        drop(fault);

                        assert!(
                            i.read_message2_write_message3(&m2)
                                .is_err()
                        );

                        assert_initiator_failed(&mut i);
                    } else {
                        let m3 = i
                            .read_message2_write_message3(&m2)
                            .unwrap();

                        let fault =
                            AeadFault::arm(2, fail_at);

                        assert!(matches!(
                            r.read_message3(&m3),
                            Err(StcpError::Kernel(-74))
                        ));

                        fault.assert_hit(fail_at);
                    unsafe {
                        assert_eq!(stcp_test_aead_wipe_checked(), 1);
                        assert_eq!(stcp_test_aead_wipe_empty(), 0);
                    }
                        assert_responder_failed(&mut r);
                        drop(fault);

                        assert!(r.read_message3(&m3).is_err());
                        assert_responder_failed(&mut r);
                    }
                }

                assert_rng_recovery();
            }
        }
    }

    #[test]
    fn h2a_noise_aead_responder_message2_encrypt_failure() {
        aead_handshake_failure(1);
    }

    #[test]
    fn h2a_noise_aead_initiator_message2_decrypt_failure() {
        aead_handshake_failure(2);
    }

    #[test]
    fn h2a_noise_aead_initiator_message3_encrypt_failure() {
        aead_handshake_failure(3);
    }

    #[test]
    fn h2a_noise_aead_responder_message3_decrypt_failure() {
        aead_handshake_failure(4);
    }

    #[test]
    fn h2a_noise_dh_initiator_ee_failure() {
        inject_initiator_dh_failure(1);
    }

    #[test]
    fn h2a_noise_dh_initiator_es_failure() {
        inject_initiator_dh_failure(2);
    }

    #[test]
    fn h2a_noise_dh_initiator_se_failure() {
        inject_initiator_dh_failure(3);
    }

    #[test]
    fn h2a_noise_dh_responder_ee_failure() {
        inject_responder_message2_dh_failure(1);
    }

    #[test]
    fn h2a_noise_dh_responder_es_failure() {
        inject_responder_message2_dh_failure(2);
    }

    #[test]
    fn h2a_noise_dh_responder_se_failure() {
        for _ in 0..32 {
            let (mut i, mut r) = new_pair();

            let m1 = i.write_message1().unwrap();

            let m2 = r
                .read_message1_write_message2(&m1)
                .unwrap();

            let m3 = i
                .read_message2_write_message3(&m2)
                .unwrap();

            // Only se remains in responder message 3.
            let fault = DhFault::arm(1);

            assert!(matches!(
                r.read_message3(&m3),
                Err(StcpError::Kernel(-129))
            ));

            fault.assert_hit(1);

            assert_responder_failed(&mut r);

            drop(fault);

            assert!(r.read_message3(&m3).is_err());

            assert!(
                r.read_message1_write_message2(&m1)
                    .is_err()
            );

            assert_responder_failed(&mut r);

            assert_rng_recovery();
        }
    }

    #[test]
    fn h2a_noise_rng_initiator_static_failure() {
        for _ in 0..32 {
            let observer =
                super::h2a_seed_observer::Observer::arm(0x51);

            let fault = RngFault::arm(1);

            let result =
                NoiseInitiator::from_identity_seed([0x51; 32]);

            assert!(matches!(
                result,
                Err(StcpError::Kernel(-11))
            ));

            fault.assert_hit(1);
            drop(fault);

            observer.assert_clean(1);
            drop(observer);

            assert_rng_recovery();
        }
    }

    #[test]
    fn h2a_noise_rng_initiator_ephemeral_failure() {
        for _ in 0..32 {
            let observer =
                super::h2a_seed_observer::Observer::arm(0x51);

            let fault = RngFault::arm(2);

            let result =
                NoiseInitiator::from_identity_seed([0x51; 32]);

            assert!(matches!(
                result,
                Err(StcpError::Kernel(-11))
            ));

            fault.assert_hit(2);
            drop(fault);

            observer.assert_clean(1);
            drop(observer);

            assert_rng_recovery();
        }
    }

    #[test]
    fn h2a_noise_rng_responder_static_failure() {
        for _ in 0..32 {
            let observer =
                super::h2a_seed_observer::Observer::arm(0xA7);

            let fault = RngFault::arm(1);

            let result =
                NoiseResponder::from_identity_seed([0xA7; 32]);

            assert!(matches!(
                result,
                Err(StcpError::Kernel(-11))
            ));

            fault.assert_hit(1);
            drop(fault);

            observer.assert_clean(1);
            drop(observer);

            assert_rng_recovery();
        }
    }

    #[test]
    fn h2a_noise_rng_responder_ephemeral_failure() {
        for _ in 0..32 {
            let (mut i, mut r) = new_pair();

            let m1 = i.write_message1().unwrap();

            let fault = RngFault::arm(1);

            assert!(matches!(
                r.read_message1_write_message2(&m1),
                Err(StcpError::Kernel(-11))
            ));

            fault.assert_hit(1);
            assert_responder_failed(&mut r);

            drop(fault);

            // Removing the fault must not revive the
            // original failed handshake.
            assert!(
                r.read_message1_write_message2(&m1)
                    .is_err()
            );

            assert_responder_failed(&mut r);

            // A completely new connection must work.
            assert_rng_recovery();
        }
    }

    #[test]
    fn h2a_noise_initiator_wrong_order() {
        let (mut i, _) = new_pair();

        assert!(i.read_message2_write_message3(&[]).is_err());
        assert_initiator_failed(&mut i);

        for _ in 0..32 {
            assert!(i.write_message1().is_err());

            assert!(
                i.read_message2_write_message3(&[0u8; 128])
                    .is_err()
            );

            assert_initiator_failed(&mut i);
        }
    }

    #[test]
    fn h2a_noise_initiator_duplicate_message1() {
        let (mut i, mut r) = new_pair();

        let msg1 = i.write_message1().unwrap();

        let msg2 = r
            .read_message1_write_message2(&msg1)
            .unwrap();

        assert!(i.write_message1().is_err());
        assert_initiator_failed(&mut i);

        // Even a valid peer response cannot revive it.
        assert!(i.read_message2_write_message3(&msg2).is_err());
        assert_initiator_failed(&mut i);
    }

    #[test]
    fn h2a_noise_responder_wrong_order() {
        let (mut i, mut r) = new_pair();

        let msg1 = i.write_message1().unwrap();

        assert!(r.read_message3(&[]).is_err());
        assert_responder_failed(&mut r);

        for _ in 0..32 {
            assert!(
                r.read_message1_write_message2(&msg1)
                    .is_err()
            );

            assert!(r.read_message3(&[0u8; 128]).is_err());

            assert_responder_failed(&mut r);
        }

        // Duplicate message 1 after successful message 2.
        let (mut i, mut r) = new_pair();

        let msg1 = i.write_message1().unwrap();

        let msg2 = r
            .read_message1_write_message2(&msg1)
            .unwrap();

        let msg3 = i
            .read_message2_write_message3(&msg2)
            .unwrap();

        assert!(
            r.read_message1_write_message2(&msg1)
                .is_err()
        );

        assert_responder_failed(&mut r);

        assert!(r.read_message3(&msg3).is_err());
        assert_responder_failed(&mut r);
    }

    #[test]
    fn h2a_noise_message2_failure() {
        for mode in 0..6 {
            let (mut i, mut r) = new_pair();

            let msg1 = i.write_message1().unwrap();

            let msg2 = r
                .read_message1_write_message2(&msg1)
                .unwrap();

            let mut bad = msg2.clone();

            match mode {
                0 => bad.clear(),
                1 => bad.truncate(31),
                2 => bad.truncate(95),
                3 => {
                    let last = bad.len() - 1;
                    bad[last] ^= 0x80;
                }
                4 => bad[32] ^= 0x01,
                5 => bad[..32].fill(0),
                _ => unreachable!(),
            }

            assert!(
                i.read_message2_write_message3(&bad)
                    .is_err(),
                "Message 2 failure mode {}", mode
            );

            assert_initiator_failed(&mut i);

            // Retry with the original valid message.
            assert!(
                i.read_message2_write_message3(&msg2)
                    .is_err()
            );

            assert!(i.write_message1().is_err());
            assert_initiator_failed(&mut i);
        }
    }

    #[test]
    fn h2a_noise_message3_failure() {
        for mode in 0..5 {
            let (mut i, mut r) = new_pair();

            let msg1 = i.write_message1().unwrap();

            let msg2 = r
                .read_message1_write_message2(&msg1)
                .unwrap();

            let msg3 = i
                .read_message2_write_message3(&msg2)
                .unwrap();

            let mut bad = msg3.clone();

            match mode {
                0 => bad.clear(),
                1 => bad.truncate(47),
                2 => bad.truncate(63),
                3 => {
                    let last = bad.len() - 1;
                    bad[last] ^= 0x80;
                }
                4 => bad[0] ^= 0x01,
                _ => unreachable!(),
            }

            assert!(
                r.read_message3(&bad).is_err(),
                "Message 3 failure mode {}", mode
            );

            assert_responder_failed(&mut r);

            // Retry with the original valid message.
            assert!(r.read_message3(&msg3).is_err());

            assert!(
                r.read_message1_write_message2(&msg1)
                    .is_err()
            );

            assert_responder_failed(&mut r);
        }
    }

    #[test]
    fn h2a_noise_complete_is_preserved() {
        let (mut i, mut r) = new_pair();

        let msg1 = i.write_message1().unwrap();

        let msg2 = r
            .read_message1_write_message2(&msg1)
            .unwrap();

        let msg3 = i
            .read_message2_write_message3(&msg2)
            .unwrap();

        r.read_message3(&msg3).unwrap();

        assert!(i.complete());
        assert!(r.complete());

        let transcript = i.symmetric.h;

        // Test-only reference copies have RAII ownership.
        let itx = Secret32::from_bytes(
            *i.tx_key.as_ref().unwrap().as_bytes()
        );
        let irx = Secret32::from_bytes(
            *i.rx_key.as_ref().unwrap().as_bytes()
        );

        for _ in 0..32 {
            assert!(i.write_message1().is_err());

            assert!(
                i.read_message2_write_message3(&msg2)
                    .is_err()
            );

            assert!(
                r.read_message1_write_message2(&msg1)
                    .is_err()
            );

            assert!(r.read_message3(&msg3).is_err());

            assert!(i.complete());
            assert!(r.complete());

            assert_eq!(i.symmetric.h, transcript);
            assert_eq!(r.symmetric.h, transcript);

            assert_symmetric_cleared(&i.symmetric);
            assert_symmetric_cleared(&r.symmetric);

            assert!(i.symmetric.split_done);
            assert!(r.symmetric.split_done);

            assert!(
                i.tx_key.as_ref().unwrap().as_bytes()
                    == itx.as_bytes()
            );
            assert!(
                i.rx_key.as_ref().unwrap().as_bytes()
                    == irx.as_bytes()
            );
            assert!(
                r.tx_key.as_ref().unwrap().as_bytes()
                    == irx.as_bytes()
            );
            assert!(
                r.rx_key.as_ref().unwrap().as_bytes()
                    == itx.as_bytes()
            );

            assert!(i.remote_identity_key.is_some());
            assert!(r.remote_identity_key.is_some());
        }
    }

    #[test]
    fn h2a_noise_split_is_one_shot() {
        let mut state = SymmetricState::new();

        assert!(!state.split_done);

        state.mix_key(&[0xA7; 32]);
        state.mix_hash(b"H2A one-shot Split");

        let transcript = state.h;

        let (mut expected1, mut expected2) =
            SymmetricState::hkdf2(&state.ck, &[]);

        let (k1, k2) = state.split().unwrap();

        assert!(state.split_done);
        assert_symmetric_cleared(&state);

        for _ in 0..100 {
            assert!(matches!(
                state.split(),
                Err(StcpError::Protocol)
            ));

            assert!(state.split_done);
            assert_symmetric_cleared(&state);
            assert_eq!(state.h, transcript);

            assert!(k1.as_bytes() == &expected1);
            assert!(k2.as_bytes() == &expected2);
            assert!(k1.as_bytes() != k2.as_bytes());
        }

        wipe_secret(&mut expected1);
        wipe_secret(&mut expected2);
    }

    #[test]
    fn h2a_noise_split_preserves_transcript_and_keys() {
        let mut state = SymmetricState::new();

        state.mix_key(&[0xA5; 32]);
        state.mix_hash(b"H2A Noise Split regression");

        state.cipher.nonce = 7;

        assert_ne!(state.ck, [0u8; 32]);
        assert!(state.cipher.key.is_some());

        let transcript = state.h;

        let (mut expected1, mut expected2) =
            SymmetricState::hkdf2(&state.ck, &[]);

        let (mut k1, mut k2) = state.split().unwrap();

        assert_symmetric_cleared(&state);
        assert_eq!(state.h, transcript);

        assert!(k1.as_bytes() == &expected1);
        assert!(k2.as_bytes() == &expected2);

        assert!(k1.as_bytes() != k2.as_bytes());

        wipe_secret(&mut expected1);
        wipe_secret(&mut expected2);

        k1.clear();

        assert!(k1.as_bytes() == &[0u8; 32]);
        assert!(k2.as_bytes() != &[0u8; 32]);

        k2.clear();

        assert!(k2.as_bytes() == &[0u8; 32]);
    }

    #[test]
    fn h2a_noise_full_handshake_key_lifecycle() {
        for _ in 0..32 {
            let mut initiator =
                NoiseInitiator::from_identity_seed([0x51; 32])
                    .unwrap();

            let mut responder =
                NoiseResponder::from_identity_seed([0xA7; 32])
                    .unwrap();

            // Before the exchange, private keys are live.
            assert!(initiator.e_secret.as_bytes() != &[0; 32]);
            assert!(initiator.s_secret.as_bytes() != &[0; 32]);
            assert!(responder.s_secret.as_bytes() != &[0; 32]);
            assert!(responder.e_secret.is_none());

            assert!(initiator.tx_key.is_none());
            assert!(initiator.rx_key.is_none());
            assert!(responder.tx_key.is_none());
            assert!(responder.rx_key.is_none());

            let msg1 = initiator.write_message1().unwrap();

            let msg2 = responder
                .read_message1_write_message2(&msg1)
                .unwrap();

            // Responder static key has completed its last DH.
            assert!(responder.s_secret.as_bytes() == &[0; 32]);

            // Ephemeral key remains live until message 3.
            assert!(
                responder.e_secret.as_ref().unwrap().as_bytes()
                    != &[0; 32]
            );

            assert!(!responder.complete());
            assert!(responder.tx_key.is_none());
            assert!(responder.rx_key.is_none());

            let msg3 = initiator
                .read_message2_write_message3(&msg2)
                .unwrap();

            assert!(initiator.complete());

            // Initiator no longer needs either private key.
            assert!(initiator.e_secret.as_bytes() == &[0; 32]);
            assert!(initiator.s_secret.as_bytes() == &[0; 32]);

            assert_symmetric_cleared(&initiator.symmetric);

            responder.read_message3(&msg3).unwrap();

            assert!(responder.complete());
            assert!(responder.e_secret.is_none());
            assert!(responder.s_secret.as_bytes() == &[0; 32]);

            assert_symmetric_cleared(&responder.symmetric);

            // Both parties must agree on the final transcript.
            assert_eq!(
                initiator.symmetric.h,
                responder.symmetric.h
            );

            assert_ne!(initiator.symmetric.h, [0u8; 32]);

            let itx = initiator.tx_key.as_ref().unwrap();
            let irx = initiator.rx_key.as_ref().unwrap();
            let rtx = responder.tx_key.as_ref().unwrap();
            let rrx = responder.rx_key.as_ref().unwrap();

            // Correct direction and separation.
            assert!(itx.as_bytes() == rrx.as_bytes());
            assert!(irx.as_bytes() == rtx.as_bytes());
            assert!(itx.as_bytes() != irx.as_bytes());
            assert!(itx.as_bytes() != &[0u8; 32]);
            assert!(irx.as_bytes() != &[0u8; 32]);

            assert!(initiator.remote_identity_key.is_some());
            assert!(responder.remote_identity_key.is_some());

            // Secret32 Drop handles transport key destruction.
            drop(initiator);
            drop(responder);
        }
    }
}


#[cfg(test)]
mod h2a_oom_cipher_tests {
    use super::*;
    use crate::OomFault;

    const SIZES: [usize; 9] =
        [1, 15, 16, 17, 31, 32, 255, 1024, 4096];

    const AD: &[u8] = b"H2A F07 OOM";
    const KEY: [u8; 32] = [0xA7; 32];

    fn assert_oom<T>(result: Result<T, StcpError>) {
        assert!(matches!(result, Err(StcpError::NoMem)));
    }

    fn assert_state(
        cipher: &CipherState,
        keyed: bool,
        nonce: u64,
    ) {
        assert_eq!(cipher.nonce, nonce);

        if keyed {
            assert_eq!(cipher.key.as_ref(), Some(&KEY));
        } else {
            assert!(cipher.key.is_none());
        }
    }

    fn keyed_cipher(nonce: u64) -> CipherState {
        let mut cipher = CipherState::new();

        cipher.initialize_key(KEY);
        cipher.nonce = nonce;

        cipher
    }

    fn unkeyed_oom(encrypt: bool) {
        let input = [0x51u8; 4096];

        for size in SIZES {
            for _ in 0..32 {
                let mut cipher = CipherState::new();
                let plain = &input[..size];

                let fault = OomFault::arm(1);

                let result = if encrypt {
                    cipher.encrypt_with_ad(AD, plain)
                } else {
                    cipher.decrypt_with_ad(AD, plain)
                };

                // Disarm before assertions or formatting.
                let stats = fault.finish();

                assert_eq!(stats.calls, 1);
                assert_eq!(stats.hits, 1);

                assert_oom(result);
                assert_state(&cipher, false, 0);

                let recovered = if encrypt {
                    cipher.encrypt_with_ad(AD, plain)
                } else {
                    cipher.decrypt_with_ad(AD, plain)
                }.unwrap();

                assert_eq!(recovered.as_slice(), plain);
                assert_state(&cipher, false, 0);
            }
        }
    }

    #[test]
    fn h2a_oom_cipher_unkeyed_encrypt() {
        unkeyed_oom(true);
    }

    #[test]
    fn h2a_oom_cipher_unkeyed_decrypt() {
        unkeyed_oom(false);
    }

    #[test]
    fn h2a_oom_cipher_keyed_encrypt() {
        let input = [0x39u8; 4096];

        for size in SIZES.into_iter().chain([0]) {
            for _ in 0..32 {
                let plain = &input[..size];

                let mut tx = keyed_cipher(7);
                let mut rx = keyed_cipher(7);

                let fault = OomFault::arm(1);
                let result = tx.encrypt_with_ad(AD, plain);
                let stats = fault.finish();

                assert_eq!(stats.calls, 1);
                assert_eq!(stats.hits, 1);

                assert_oom(result);
                assert_state(&tx, true, 7);

                let encrypted =
                    tx.encrypt_with_ad(AD, plain).unwrap();

                assert_eq!(
                    encrypted.len(),
                    size + TAG_LEN
                );

                assert_state(&tx, true, 8);

                let decrypted = rx.decrypt_with_ad(
                    AD, &encrypted
                ).unwrap();

                assert_eq!(decrypted.as_slice(), plain);
                assert_state(&rx, true, 8);
            }
        }
    }

    #[test]
    fn h2a_oom_cipher_keyed_decrypt() {
        let input = [0xC3u8; 4096];

        for size in SIZES {
            for _ in 0..32 {
                let plain = &input[..size];

                let mut tx = keyed_cipher(7);
                let mut rx = keyed_cipher(7);

                // Prepare valid ciphertext before arming.
                let encrypted =
                    tx.encrypt_with_ad(AD, plain).unwrap();

                let fault = OomFault::arm(1);

                let result =
                    rx.decrypt_with_ad(AD, &encrypted);

                let stats = fault.finish();

                assert_eq!(stats.calls, 1);
                assert_eq!(stats.hits, 1);

                assert_oom(result);
                assert_state(&rx, true, 7);

                // Retry the same ciphertext and nonce.
                let recovered = rx.decrypt_with_ad(
                    AD, &encrypted
                ).unwrap();

                assert_eq!(recovered.as_slice(), plain);
                assert_state(&rx, true, 8);
            }
        }
    }

    #[test]
    fn h2a_oom_cipher_empty_inputs() {
        for _ in 0..128 {
            let mut cipher = CipherState::new();

            let fault = OomFault::arm(1);
            let result = cipher.encrypt_with_ad(AD, &[]);
            let stats = fault.finish();

            assert_eq!(stats.calls, 0);
            assert_eq!(stats.hits, 0);
            assert!(result.unwrap().is_empty());
            assert_state(&cipher, false, 0);

            let fault = OomFault::arm(1);
            let result = cipher.decrypt_with_ad(AD, &[]);
            let stats = fault.finish();

            assert_eq!(stats.calls, 0);
            assert_eq!(stats.hits, 0);
            assert!(result.unwrap().is_empty());
            assert_state(&cipher, false, 0);

            let mut tx = keyed_cipher(7);
            let mut rx = keyed_cipher(7);

            let encrypted =
                tx.encrypt_with_ad(AD, &[]).unwrap();

            assert_eq!(encrypted.len(), TAG_LEN);

            // Empty authenticated plaintext requires
            // no Rust output-buffer allocation.
            let fault = OomFault::arm(1);

            let result =
                rx.decrypt_with_ad(AD, &encrypted);

            let stats = fault.finish();

            assert_eq!(stats.calls, 0);
            assert_eq!(stats.hits, 0);

            assert!(result.unwrap().is_empty());
            assert_state(&rx, true, 8);
        }
    }

    #[test]
    fn h2a_oom_cipher_protocol_errors() {
        let input = [0x51u8; TAG_LEN + 1];

        for _ in 0..128 {
            let mut cipher = keyed_cipher(u64::MAX);

            let fault = OomFault::arm(1);
            let result = cipher.encrypt_with_ad(AD, &input);
            let stats = fault.finish();

            assert_eq!(stats.calls, 0);
            assert_eq!(stats.hits, 0);

            assert!(matches!(
                result, Err(StcpError::Protocol)
            ));

            assert_state(&cipher, true, u64::MAX);

            let fault = OomFault::arm(1);
            let result = cipher.decrypt_with_ad(AD, &input);
            let stats = fault.finish();

            assert_eq!(stats.calls, 0);
            assert_eq!(stats.hits, 0);

            assert!(matches!(
                result, Err(StcpError::Protocol)
            ));

            assert_state(&cipher, true, u64::MAX);

            let mut cipher = keyed_cipher(7);

            let fault = OomFault::arm(1);

            let result = cipher.decrypt_with_ad(
                AD, &input[..TAG_LEN - 1]
            );

            let stats = fault.finish();

            assert_eq!(stats.calls, 0);
            assert_eq!(stats.hits, 0);

            assert!(matches!(
                result, Err(StcpError::Protocol)
            ));

            assert_state(&cipher, true, 7);
        }
    }
}


#[cfg(test)]
mod h2a_oom_constructor_tests {
    use super::*;
    use crate::OomFault;

    #[test]
    fn h2a_oom_initiator_allocation_inventory() {
        let mut min = usize::MAX;
        let mut max = 0usize;

        for value in 1u8..=128 {
            let seed = [value; 32];

            let fault = OomFault::count_only();
            let result =
                NoiseInitiator::from_identity_seed(seed);
            let stats = fault.finish();

            assert_eq!(stats.hits, 0);

            let context = result.unwrap();

            assert!(!context.complete());

            min = min.min(stats.calls);
            max = max.max(stats.calls);

            drop(context);
        }

        println!(
            "[H2A OOM] Initiator constructors=128 min={} max={}",
            min, max
        );

        assert!(min > 0);
        assert_eq!(min, max);
    }

    #[test]
    fn h2a_oom_responder_allocation_inventory() {
        let mut min = usize::MAX;
        let mut max = 0usize;

        for value in 1u8..=128 {
            let seed = [value; 32];

            let fault = OomFault::count_only();
            let result =
                NoiseResponder::from_identity_seed(seed);
            let stats = fault.finish();

            assert_eq!(stats.hits, 0);

            let context = result.unwrap();

            assert!(!context.complete());

            min = min.min(stats.calls);
            max = max.max(stats.calls);

            drop(context);
        }

        println!(
            "[H2A OOM] Responder constructors=128 min={} max={}",
            min, max
        );

        assert!(min > 0);
        assert_eq!(min, max);
    }
}


#[cfg(test)]
mod h2a_oom_constructor_fault_tests {
    use super::*;
    use crate::OomFault;

    fn selected_points() -> core::ops::RangeInclusive<usize> {
        match std::env::var("H2A_CONSTRUCTOR_OOM_AT") {
            Ok(value) => {
                let point: usize = value.parse().unwrap();
                assert!((1..=4).contains(&point));
                point..=point
            }
            Err(std::env::VarError::NotPresent) => 1..=4,
            Err(error) => panic!("Invalid OOM selector: {error}"),
        }
    }

    fn assert_recovery() {
        let mut i =
            NoiseInitiator::from_identity_seed([0x51; 32])
                .unwrap();

        let mut r =
            NoiseResponder::from_identity_seed([0xA7; 32])
                .unwrap();

        let m1 = i.write_message1().unwrap();
        let m2 = r.read_message1_write_message2(&m1).unwrap();
        let m3 = i.read_message2_write_message3(&m2).unwrap();

        r.read_message3(&m3).unwrap();

        assert!(i.complete());
        assert!(r.complete());

        assert!(i.tx_key.is_some());
        assert!(i.rx_key.is_some());
        assert!(r.tx_key.is_some());
        assert!(r.rx_key.is_some());

        assert_eq!(
            i.tx_key.as_ref().map(Secret32::as_bytes),
            r.rx_key.as_ref().map(Secret32::as_bytes)
        );

        assert_eq!(
            i.rx_key.as_ref().map(Secret32::as_bytes),
            r.tx_key.as_ref().map(Secret32::as_bytes)
        );

        assert_eq!(i.symmetric.h, r.symmetric.h);

        assert!(i.remote_identity_key.is_some());
        assert!(r.remote_identity_key.is_some());
    }

    #[test]
    fn h2a_oom_constructor_initiator() {
        for point in selected_points() {
            for value in 1u8..=32 {
                let seed = [value; 32];

                let observer =
                    super::h2a_seed_observer::Observer::arm(value);

                let fault = OomFault::arm(point);

                let result =
                    NoiseInitiator::from_identity_seed(seed);

                let stats = fault.finish();

                assert_eq!(stats.calls, point);
                assert_eq!(stats.hits, 1);

                assert!(matches!(
                    result, Err(StcpError::NoMem)
                ));

                observer.assert_clean(1);
                drop(observer);

                assert_recovery();
            }

            println!(
                "[PASS] CONSTRUCTOR OOM initiator point={} cases=32",
                point
            );
        }
    }

    #[test]
    fn h2a_oom_constructor_responder() {
        for point in selected_points() {
            for value in 1u8..=32 {
                let seed = [value; 32];

                let observer =
                    super::h2a_seed_observer::Observer::arm(value);

                let fault = OomFault::arm(point);

                let result =
                    NoiseResponder::from_identity_seed(seed);

                let stats = fault.finish();

                assert_eq!(stats.calls, point);
                assert_eq!(stats.hits, 1);

                assert!(matches!(
                    result, Err(StcpError::NoMem)
                ));

                observer.assert_clean(1);
                drop(observer);

                assert_recovery();
            }

            println!(
                "[PASS] CONSTRUCTOR OOM responder point={} cases=32",
                point
            );
        }
    }
}


#[cfg(test)]
mod h2a_oom_handshake_tests {
    use super::*;
    use crate::OomFault;

    const ROUNDS: usize = 32;

    fn new_pair() -> (NoiseInitiator, NoiseResponder) {
        (
            NoiseInitiator::from_identity_seed([0x51; 32])
                .unwrap(),
            NoiseResponder::from_identity_seed([0xA7; 32])
                .unwrap(),
        )
    }

    fn assert_symmetric_failed(s: &SymmetricState) {
        assert_eq!(s.ck, [0; 32]);
        assert_eq!(s.h, [0; 32]);
        assert!(s.cipher.key.is_none());
        assert_eq!(s.cipher.nonce, 0);
        assert!(s.split_done);
    }

    fn assert_initiator_failed(i: &mut NoiseInitiator) {
        assert_eq!(i.step, NoiseStep::Failed);
        assert!(!i.complete());

        assert_eq!(i.e_secret.as_bytes(), &[0; 32]);
        assert_eq!(i.s_secret.as_bytes(), &[0; 32]);

        assert_symmetric_failed(&i.symmetric);

        assert!(i.tx_key.is_none());
        assert!(i.rx_key.is_none());
        assert!(i.remote_identity_key.is_none());

        assert!(matches!(
            i.symmetric.split(),
            Err(StcpError::Protocol)
        ));
    }

    fn assert_responder_failed(r: &mut NoiseResponder) {
        assert_eq!(r.step, ResponderStep::Failed);
        assert!(!r.complete());

        assert!(r.e_secret.is_none());
        assert_eq!(r.s_secret.as_bytes(), &[0; 32]);

        assert_symmetric_failed(&r.symmetric);

        assert!(r.tx_key.is_none());
        assert!(r.rx_key.is_none());
        assert!(r.remote_identity_key.is_none());

        assert!(matches!(
            r.symmetric.split(),
            Err(StcpError::Protocol)
        ));
    }

    fn assert_recovery() {
        let (mut i, mut r) = new_pair();

        let m1 = i.write_message1().unwrap();
        let m2 = r.read_message1_write_message2(&m1).unwrap();
        let m3 = i.read_message2_write_message3(&m2).unwrap();

        r.read_message3(&m3).unwrap();

        assert!(i.complete());
        assert!(r.complete());

        assert!(i.tx_key.is_some());
        assert!(i.rx_key.is_some());
        assert!(r.tx_key.is_some());
        assert!(r.rx_key.is_some());

        assert_eq!(
            i.tx_key.as_ref().map(Secret32::as_bytes),
            r.rx_key.as_ref().map(Secret32::as_bytes)
        );

        assert_eq!(
            i.rx_key.as_ref().map(Secret32::as_bytes),
            r.tx_key.as_ref().map(Secret32::as_bytes)
        );

        assert_ne!(
            i.tx_key.as_ref().map(Secret32::as_bytes),
            i.rx_key.as_ref().map(Secret32::as_bytes)
        );

        assert_eq!(i.symmetric.h, r.symmetric.h);
        assert!(i.remote_identity_key.is_some());
        assert!(r.remote_identity_key.is_some());
    }

    // Stage:
    // 1 = initiator writes message 1
    // 2 = responder reads message 1, writes message 2
    // 3 = initiator reads message 2, writes message 3
    // 4 = responder reads message 3
    //
    // All prerequisite operations execute before OOM is armed.

    fn exercise(stage: usize, point: Option<usize>) -> usize {
        let (mut i, mut r) = new_pair();

        let m1 = if stage > 1 {
            i.write_message1().unwrap()
        } else {
            Vec::new()
        };

        let m2 = if stage > 2 {
            r.read_message1_write_message2(&m1).unwrap()
        } else {
            Vec::new()
        };

        let m3 = if stage > 3 {
            i.read_message2_write_message3(&m2).unwrap()
        } else {
            Vec::new()
        };

        let fault = match point {
            Some(n) => OomFault::arm(n),
            None => OomFault::count_only(),
        };

        let result = match stage {
            1 => i.write_message1().map(|_| ()),
            2 => r.read_message1_write_message2(&m1).map(|_| ()),
            3 => i.read_message2_write_message3(&m2).map(|_| ()),
            4 => r.read_message3(&m3),
            _ => unreachable!(),
        };

        let stats = fault.finish();

        match point {
            None => {
                assert_eq!(stats.hits, 0);
                assert!(result.is_ok());
                assert!(stats.calls > 0);
            }

            Some(n) => {
                assert_eq!(stats.calls, n);
                assert_eq!(stats.hits, 1);

                assert!(
                    matches!(result, Err(StcpError::NoMem)),
                    "stage={stage} point={n}: expected NoMem"
                );

                // Verify the affected context is terminal.
                match stage {
                    1 | 3 => {
                        assert_initiator_failed(&mut i);

                        assert!(matches!(
                            i.write_message1(),
                            Err(StcpError::Protocol)
                        ));

                        assert!(matches!(
                            i.read_message2_write_message3(&m2),
                            Err(StcpError::Protocol)
                        ));

                        assert_initiator_failed(&mut i);
                    }

                    2 | 4 => {
                        assert_responder_failed(&mut r);

                        assert!(matches!(
                            r.read_message1_write_message2(&m1),
                            Err(StcpError::Protocol)
                        ));

                        assert!(matches!(
                            r.read_message3(&m3),
                            Err(StcpError::Protocol)
                        ));

                        assert_responder_failed(&mut r);
                    }

                    _ => unreachable!(),
                }

                drop(i);
                drop(r);

                assert_recovery();
            }
        }

        stats.calls
    }

    fn allocation_count(stage: usize) -> usize {
        let expected = exercise(stage, None);

        for _ in 1..ROUNDS {
            assert_eq!(exercise(stage, None), expected);
        }

        println!(
            "[H2A OOM] stage={} allocations={} samples={}",
            stage, expected, ROUNDS
        );

        expected
    }

    fn run_stage(stage: usize) {
        let count = allocation_count(stage);

        // Inventory-only mode does not inject failures.
        if std::env::var_os("H2A_HANDSHAKE_INVENTORY")
            .is_some()
        {
            return;
        }

        let points = match std::env::var("H2A_HANDSHAKE_OOM_AT") {
            Ok(value) => {
                let n: usize = value.parse().unwrap();
                assert!((1..=count).contains(&n));
                n..=n
            }

            Err(std::env::VarError::NotPresent) => 1..=count,

            Err(error) => panic!("Invalid OOM selector: {error}"),
        };

        for point in points {
            for _ in 0..ROUNDS {
                assert_eq!(
                    exercise(stage, Some(point)),
                    point
                );
            }

            println!(
                "[PASS] HANDSHAKE OOM stage={} point={} cases={}",
                stage, point, ROUNDS
            );
        }
    }

    #[test]
    fn h2a_oom_handshake_message1() {
        run_stage(1);
    }

    #[test]
    fn h2a_oom_handshake_message2() {
        run_stage(2);
    }

    #[test]
    fn h2a_oom_handshake_message3() {
        run_stage(3);
    }

    #[test]
    fn h2a_oom_handshake_responder_complete() {
        run_stage(4);
    }
}


#[cfg(test)]
pub(super) mod h2a_seed_observer {
    use core::cell::Cell;

    #[derive(Clone, Copy)]
    struct State {
        active: bool,
        marker: u8,
        seen: usize,
        checked: usize,
        dirty: usize,
    }

    impl State {
        const fn empty() -> Self {
            Self {
                active: false,
                marker: 0,
                seen: 0,
                checked: 0,
                dirty: 0,
            }
        }
    }

    std::thread_local! {
        static STATE: Cell<State> =
            const { Cell::new(State::empty()) };
    }

    pub(crate) struct Observer {
        _thread_bound:
            core::marker::PhantomData<*mut ()>,
    }

    impl Observer {
        pub(crate) fn arm(marker: u8) -> Self {
            assert_ne!(marker, 0);

            STATE.with(|slot| {
                assert!(!slot.get().active);

                slot.set(State {
                    active: true,
                    marker,
                    ..State::empty()
                });
            });

            Self {
                _thread_bound:
                    core::marker::PhantomData,
            }
        }

        pub(crate) fn assert_clean(
            &self,
            expected: usize,
        ) {
            STATE.with(|slot| {
                let state = slot.get();

                assert_eq!(
                    state.seen, expected,
                    "seed observer match count"
                );

                assert_eq!(
                    state.checked, expected,
                    "seed observer check count"
                );

                assert_eq!(
                    state.dirty, 0,
                    "seed was not zeroized"
                );
            });
        }
    }

    impl Drop for Observer {
        fn drop(&mut self) {
            STATE.with(|slot| {
                slot.set(State::empty());
            });
        }
    }

    pub(super) fn before(bytes: &[u8; 32]) -> bool {
        STATE.with(|slot| {
            let mut state = slot.get();

            if !state.active {
                return false;
            }

            let matched = bytes.iter().all(|byte| {
                (unsafe {
                    core::ptr::read_volatile(byte)
                }) == state.marker
            });

            if matched {
                state.seen += 1;
                slot.set(state);
            }

            matched
        })
    }

    pub(super) fn after(
        observed: bool,
        bytes: &[u8; 32],
    ) {
        if !observed {
            return;
        }

        let mut dirty = 0u8;

        for byte in bytes {
            dirty |= unsafe {
                core::ptr::read_volatile(byte)
            };
        }

        STATE.with(|slot| {
            let mut state = slot.get();

            state.checked += 1;

            if dirty != 0 {
                state.dirty += 1;
            }

            slot.set(state);
        });
    }
}


#[cfg(test)]
mod h2a_ed25519_seed_tests {
    use super::*;
    use super::h2a_seed_observer::Observer;

    #[test]
    fn h2a_seed_observer_control() {
        for marker in 1u8..=32 {
            let observer = Observer::arm(marker);

            let mut secret = Secret32::zeroed();
            secret.0.fill(marker);

            drop(secret);

            observer.assert_clean(1);
        }
    }

    #[test]
    fn h2a_seed_initiator_success() {
        for marker in 1u8..=32 {
            let observer = Observer::arm(marker);

            let result =
                NoiseInitiator::from_identity_seed(
                    [marker; 32]
                );

            assert!(result.is_ok());

            // The context remains alive here.
            // The identity seed must already be gone.
            observer.assert_clean(1);

            drop(observer);
            drop(result);
        }
    }

    #[test]
    fn h2a_seed_responder_success() {
        for marker in 1u8..=32 {
            let observer = Observer::arm(marker);

            let result =
                NoiseResponder::from_identity_seed(
                    [marker; 32]
                );

            assert!(result.is_ok());
            observer.assert_clean(1);

            drop(observer);
            drop(result);
        }
    }

    #[test]
    fn h2a_seed_initiator_pointer_success() {
        for marker in 1u8..=32 {
            let seed = [marker; 32];
            let observer = Observer::arm(marker);

            let result = unsafe {
                NoiseInitiator::from_identity_seed_ptr(
                    seed.as_ptr()
                )
            };

            assert!(result.is_ok());
            observer.assert_clean(1);

            // Caller-owned seed must remain unchanged.
            assert_eq!(seed, [marker; 32]);

            drop(observer);
            drop(result);
        }
    }

    #[test]
    fn h2a_seed_responder_pointer_success() {
        for marker in 1u8..=32 {
            let seed = [marker; 32];
            let observer = Observer::arm(marker);

            let result = unsafe {
                NoiseResponder::from_identity_seed_ptr(
                    seed.as_ptr()
                )
            };

            assert!(result.is_ok());
            observer.assert_clean(1);

            assert_eq!(seed, [marker; 32]);

            drop(observer);
            drop(result);
        }
    }

    #[test]
    fn h2a_seed_identity_derivation_success() {
        for marker in 1u8..=32 {
            let observer = Observer::arm(marker);

            let result = make_ed25519_identity(
                [marker; 32],
                &[0xA7; 32],
            );

            assert!(result.is_ok());
            observer.assert_clean(1);
        }
    }
}
