use alloc::{sync::Arc, vec::Vec};
use core::ffi::c_void;
use core::ffi::c_int;
use core::sync::atomic::{AtomicUsize, Ordering};
use crate::error::StcpError;


/*
 * Silent crypto-path diagnostic.
 *
 * The RX/crypto execution context only stores stage numbers here.  It does
 * not printk/log.  A different Zephyr thread reads the value on connect
 * timeout, avoiding UART/debug I/O in the suspected blocking path.
 */
static STCP_CRYPTO_DIAG_STAGE: AtomicUsize = AtomicUsize::new(0);

#[inline(always)]
pub(crate) fn crypto_diag_stage_set(stage: usize) {
    STCP_CRYPTO_DIAG_STAGE.store(stage, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_crypto_diag_stage_set(stage: usize) {
    crypto_diag_stage_set(stage);
}

#[unsafe(no_mangle)]
pub extern "C" fn stcp_rust_crypto_diag_stage_get() -> usize {
    STCP_CRYPTO_DIAG_STAGE.load(Ordering::Relaxed)
}

pub const X25519_KEY_LEN:usize=32; pub const PUBLIC_KEY_WIRE_LEN:usize=32; pub const AES256_KEY_LEN:usize=32; pub const AES_GCM_TAG_LEN:usize=16; pub const NONCE_LEN:usize=8;
#[derive(Clone,Copy,PartialEq,Eq)] pub enum Role{Client,Server}
unsafe extern "C" {
 fn stcp_kernel_x25519_keypair(secret:*mut u8,public_key:*mut u8)->c_int;
 fn stcp_kernel_x25519_shared(shared:*mut u8,secret:*const u8,peer:*const u8)->c_int;
 fn stcp_kernel_derive_session_keys(
  shared:*const u8,
  client_pub:*const u8,
  server_pub:*const u8,
  client_to_server:*mut u8,
  server_to_client:*mut u8
 )->c_int;
 fn stcp_kernel_aes256_gcm_encrypt(key:*const u8,nonce:u64,aad:*const u8,aad_len:usize,plain:*const u8,plain_len:usize,out:*mut u8,out_len:usize)->c_int;
 fn stcp_kernel_aes256_gcm_decrypt(key:*const u8,nonce:u64,aad:*const u8,aad_len:usize,cipher:*const u8,cipher_len:usize,out:*mut u8,out_len:usize)->c_int;
 fn stcp_kernel_aes256_gcm_decrypt_in_place(key:*const u8,nonce:u64,aad:*const u8,aad_len:usize,cipher:*mut u8,cipher_len:usize)->c_int;
 fn stcp_prepared_gcm_create(key:*const u8)->*mut c_void;
 fn stcp_prepared_gcm_destroy(ctx:*mut c_void);
 fn stcp_prepared_gcm_encrypt(ctx:*const c_void,nonce:u64,aad:*const u8,aad_len:usize,plain:*const u8,plain_len:usize,out:*mut u8,out_len:usize)->c_int;
 fn stcp_prepared_gcm_decrypt_in_place(ctx:*const c_void,nonce:u64,aad:*const u8,aad_len:usize,cipher:*mut u8,cipher_len:usize)->c_int;
}
// Explicitly clear temporary key material, including on error paths.
// Volatile writes prevent the compiler from eliding these stores.
#[inline(never)]
fn wipe_secret<const N: usize>(secret: &mut [u8; N]) {
 for byte in secret.iter_mut() { unsafe { core::ptr::write_volatile(byte, 0); } }
 core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

// The C handles are immutable after creation. Each AEAD operation uses its own
// stack-local message state; Arc keeps the key schedules alive during TX/RX.
pub(crate) struct PreparedDataKeys { tx: *mut c_void, rx: *mut c_void }
// SAFETY: stcp_prepared_gcm_{encrypt,decrypt_in_place} only read the prepared
// key schedule. No mutable state is shared between operations.
unsafe impl Send for PreparedDataKeys {}
unsafe impl Sync for PreparedDataKeys {}
impl PreparedDataKeys {
 fn new(tx: &[u8;32], rx: &[u8;32]) -> Result<Arc<Self>, StcpError> {
  let tx_handle = unsafe { stcp_prepared_gcm_create(tx.as_ptr()) };
  if tx_handle.is_null() { return Err(StcpError::NoMem); }
  let rx_handle = unsafe { stcp_prepared_gcm_create(rx.as_ptr()) };
  if rx_handle.is_null() {
   unsafe { stcp_prepared_gcm_destroy(tx_handle); }
   return Err(StcpError::NoMem);
  }
  // Arc allocation is fallible. On failure, Drop releases
  // both owned C handles before returning NoMem.
  Arc::try_new(Self {
   tx: tx_handle,
   rx: rx_handle,
  }).map_err(|_| StcpError::NoMem)
 }
 pub(crate) fn encrypt_into(&self,nonce:u64,aad:&[u8],plain:&[u8],out:&mut[u8])->Result<usize,StcpError>{
  let required=plain.len().checked_add(AES_GCM_TAG_LEN).ok_or(StcpError::NoMem)?;
  if out.len()<required{return Err(StcpError::NoMem);}
  let r=unsafe{stcp_prepared_gcm_encrypt(self.tx,nonce,nc(aad),aad.len(),nc(plain),plain.len(),out.as_mut_ptr(),out.len())};
  if r!=0{out[..required].fill(0);return Err(StcpError::Crypto);}
  Ok(required)
 }
 pub(crate) fn decrypt_in_place(&self,nonce:u64,aad:&[u8],cipher_and_tag:&mut[u8])->Result<usize,StcpError>{
  if cipher_and_tag.len()<AES_GCM_TAG_LEN{return Err(StcpError::Crypto);}
  let required=cipher_and_tag.len()-AES_GCM_TAG_LEN;
  let r=unsafe{stcp_prepared_gcm_decrypt_in_place(self.rx,nonce,nc(aad),aad.len(),cipher_and_tag.as_mut_ptr(),cipher_and_tag.len())};
  if r!=0{cipher_and_tag[..required].fill(0);return Err(StcpError::Crypto);}
  Ok(required)
 }
}
impl Drop for PreparedDataKeys {
 fn drop(&mut self) {
  unsafe { stcp_prepared_gcm_destroy(self.tx); stcp_prepared_gcm_destroy(self.rx); }
 }
}
// Secret-bearing context: intentionally not Clone or Copy.
pub struct CryptoContext{secret_key:[u8;32],secret_key_live:bool,public_key:[u8;32],tx_key:Option<[u8;32]>,rx_key:Option<[u8;32]>,tx_control_key:Option<[u8;32]>,rx_control_key:Option<[u8;32]>,prepared_data:Option<Arc<PreparedDataKeys>>}
impl CryptoContext{
 pub fn new()->Result<Self,StcpError>{let mut secret=[0;32];let mut pub32=[0;32];let r=unsafe{stcp_kernel_x25519_keypair(secret.as_mut_ptr(),pub32.as_mut_ptr())};if r!=0{wipe_secret(&mut secret);pub32.fill(0);return Err(StcpError::Crypto);}let public=pub32;let context=Self{secret_key:secret,secret_key_live:true,public_key:public,tx_key:None,rx_key:None,tx_control_key:None,rx_control_key:None,prepared_data:None};
  wipe_secret(&mut secret);
  Ok(context)
 }
 // Call detach_prepared() before invalidate() when holding a spinlock.
 pub(crate) fn detach_prepared(&mut self) -> Option<Arc<PreparedDataKeys>> {
  self.prepared_data.take()
 }
 pub(crate) fn data_snapshot(&self) -> Result<Arc<PreparedDataKeys>, StcpError> {
  self.prepared_data.as_ref().cloned().ok_or(StcpError::InvalidState)
 }
 // Transfer the ephemeral handshake key exactly once.
 // The caller must hold the socket lock.
 // Keep the public key for handshake retransmissions.
 pub(crate) fn take_handshake_crypto(
  &mut self,
 ) -> Result<Self, StcpError> {
  if !self.secret_key_live ||
     self.tx_key.is_some() ||
     self.rx_key.is_some() ||
     self.tx_control_key.is_some() ||
     self.rx_control_key.is_some() {
   return Err(StcpError::InvalidState);
  }
  if self.prepared_data.is_some() {
   return Err(StcpError::InvalidState);
  }
  let next = Self {
   secret_key: self.secret_key,
   secret_key_live: true,
   public_key: self.public_key,
   tx_key: None,
   rx_key: None,
   tx_control_key: None,
   rx_control_key: None,
   prepared_data: None,
  };
  wipe_secret(&mut self.secret_key);
  self.secret_key_live = false;
  Ok(next)
 }

 pub fn invalidate(&mut self) {
  self.prepared_data.take();
  wipe_secret(&mut self.secret_key);
  self.secret_key_live = false;
  if let Some(key) = self.tx_key.as_mut() {
   wipe_secret(key);
  }
  self.tx_key = None;
  if let Some(key) = self.rx_key.as_mut() {
   wipe_secret(key);
  }
  self.rx_key = None;
  if let Some(key) = self.tx_control_key.as_mut() {
   wipe_secret(key);
  }
  self.tx_control_key = None;
  if let Some(key) = self.rx_control_key.as_mut() {
   wipe_secret(key);
  }
  self.rx_control_key = None;
 }
 pub const fn public_key(&self)->[u8;32]{self.public_key}
 pub fn derive_session_keys(&mut self,peer:&[u8;32],role:Role)->Result<(),StcpError>{
  if !self.secret_key_live {
   return Err(StcpError::InvalidState);
  }

  if self.tx_key.is_some() ||
     self.rx_key.is_some() ||
     self.tx_control_key.is_some() ||
     self.rx_control_key.is_some() ||
     self.prepared_data.is_some() {
   return Err(StcpError::InvalidState);
  }
  crypto_diag_stage_set(30);
  let mut shared=[0u8;32];
  crypto_diag_stage_set(40);
  let r=unsafe{stcp_kernel_x25519_shared(shared.as_mut_ptr(),self.secret_key.as_ptr(),peer.as_ptr())};
  wipe_secret(&mut self.secret_key);
  self.secret_key_live = false;

  crypto_diag_stage_set(90);
  if r!=0{wipe_secret(&mut shared);return Err(StcpError::Crypto);}

  let mut local=[0u8;32];
  local.copy_from_slice(&self.public_key);
  let mut remote=[0u8;32];
  remote.copy_from_slice(&peer[..]);

  let (client_pub,server_pub)=match role{
   Role::Client=>(&local,&remote),
   Role::Server=>(&remote,&local),
  };

  let mut c2s=[0u8;32];
  let mut s2c=[0u8;32];
  let r=unsafe{
   stcp_kernel_derive_session_keys(
    shared.as_ptr(),
    client_pub.as_ptr(),
    server_pub.as_ptr(),
    c2s.as_mut_ptr(),
    s2c.as_mut_ptr()
   )
  };
  wipe_secret(&mut shared);
  local.fill(0);
  remote.fill(0);

  if r!=0{
   wipe_secret(&mut c2s);
   wipe_secret(&mut s2c);
   return Err(StcpError::Crypto);
  }
  if c2s==s2c{
   wipe_secret(&mut c2s);
   wipe_secret(&mut s2c);
   return Err(StcpError::Crypto);
  }

  // Prepare both directional resources before publishing any keys.
  // A preparation failure must leave the context without session keys.
  let prepared_result = match role {
   Role::Client => PreparedDataKeys::new(&c2s, &s2c),
   Role::Server => PreparedDataKeys::new(&s2c, &c2s),
  };

  let prepared = match prepared_result {
   Ok(prepared) => prepared,
   Err(error) => {
    wipe_secret(&mut c2s);
    wipe_secret(&mut s2c);
    return Err(error);
   }
  };

  // All fallible preparation has completed.
  match role {
   Role::Client => {
    self.tx_key = Some(c2s);
    self.rx_key = Some(s2c);
   }
   Role::Server => {
    self.tx_key = Some(s2c);
    self.rx_key = Some(c2s);
   }
  }

  wipe_secret(&mut c2s);
  wipe_secret(&mut s2c);

  self.tx_control_key = self.tx_key.as_ref().map(crate::kdf::derive_control_key);
  self.rx_control_key = self.rx_key.as_ref().map(crate::kdf::derive_control_key);

  self.prepared_data = Some(prepared);
  crypto_diag_stage_set(100);
  Ok(())
 }
 pub fn control_tag(&self, nonce: u64, aad: &[u8]) -> Result<[u8; 16], StcpError> {
  let key = self.tx_control_key.as_ref().ok_or(StcpError::InvalidState)?;
  let mut tag = [0u8; 16];
  // Non-null empty plaintext also works with backends requiring a pointer.
  let empty = [0u8; 1];
  let rc = unsafe { stcp_kernel_aes256_gcm_encrypt(key.as_ptr(), nonce,
      aad.as_ptr(), aad.len(), empty.as_ptr(), 0, tag.as_mut_ptr(), tag.len()) };
  if rc != 0 { tag.fill(0); return Err(StcpError::Crypto); }
  Ok(tag)
 }
 pub fn verify_control_tag(&self, nonce: u64, aad: &[u8], tag: &[u8]) -> bool {
  if tag.len() != 16 { return false; }
  let Some(key) = self.rx_control_key.as_ref() else { return false; };
  let mut empty = [0u8; 1];
  unsafe { stcp_kernel_aes256_gcm_decrypt(key.as_ptr(), nonce,
      aad.as_ptr(), aad.len(), tag.as_ptr(), tag.len(), empty.as_mut_ptr(), 0) == 0 }
 }
 pub const fn ready(&self) -> bool {
  !self.secret_key_live &&
  self.tx_key.is_some() &&
  self.rx_key.is_some() &&
  self.tx_control_key.is_some() &&
  self.rx_control_key.is_some() &&
  self.prepared_data.is_some()
 }
 pub fn encrypt_into(&self,nonce:u64,aad:&[u8],plain:&[u8],out:&mut[u8])->Result<usize,StcpError>{
  let required=plain.len().checked_add(AES_GCM_TAG_LEN).ok_or(StcpError::NoMem)?;
  if out.len()<required{return Err(StcpError::NoMem);}
  if let Some(prepared)=&self.prepared_data { return prepared.encrypt_into(nonce,aad,plain,out); }
  let key=self.tx_key.as_ref().ok_or(StcpError::InvalidState)?;
  let r=unsafe{stcp_kernel_aes256_gcm_encrypt(key.as_ptr(),nonce,nc(aad),aad.len(),nc(plain),plain.len(),out.as_mut_ptr(),out.len())};
  if r!=0{out[..required].fill(0);return Err(StcpError::Crypto);}
  Ok(required)
 }
 pub fn decrypt_into(&self,nonce:u64,aad:&[u8],cipher:&[u8],out:&mut[u8])->Result<usize,StcpError>{
  if cipher.len()<AES_GCM_TAG_LEN{return Err(StcpError::Crypto);}
  let required=cipher.len()-AES_GCM_TAG_LEN;
  if out.len()<required{return Err(StcpError::NoMem);}
  let key=self.rx_key.as_ref().ok_or(StcpError::InvalidState)?;
  let r=unsafe{stcp_kernel_aes256_gcm_decrypt(key.as_ptr(),nonce,nc(aad),aad.len(),cipher.as_ptr(),cipher.len(),out.as_mut_ptr(),out.len())};
  if r!=0{out[..required].fill(0);return Err(StcpError::Crypto);}
  Ok(required)
 }
 pub fn decrypt_in_place(&self,nonce:u64,aad:&[u8],cipher_and_tag:&mut[u8])->Result<usize,StcpError>{
  if cipher_and_tag.len()<AES_GCM_TAG_LEN{return Err(StcpError::Crypto);}
  let required=cipher_and_tag.len()-AES_GCM_TAG_LEN;
  if let Some(prepared)=&self.prepared_data { return prepared.decrypt_in_place(nonce,aad,cipher_and_tag); }
  let key=self.rx_key.as_ref().ok_or(StcpError::InvalidState)?;
  let r=unsafe{stcp_kernel_aes256_gcm_decrypt_in_place(key.as_ptr(),nonce,nc(aad),aad.len(),cipher_and_tag.as_mut_ptr(),cipher_and_tag.len())};
  if r!=0{cipher_and_tag[..required].fill(0);return Err(StcpError::Crypto);}
  Ok(required)
 }
 pub fn encrypt(&self,nonce:u64,aad:&[u8],plain:&[u8])->Result<Vec<u8>,StcpError>{let mut out=Vec::new();out.try_reserve_exact(plain.len()+AES_GCM_TAG_LEN).map_err(|_|StcpError::NoMem)?;out.resize(plain.len()+AES_GCM_TAG_LEN,0);let n=self.encrypt_into(nonce,aad,plain,&mut out)?;out.truncate(n);Ok(out)}
 pub fn decrypt(&self,nonce:u64,aad:&[u8],cipher:&[u8])->Result<Vec<u8>,StcpError>{if cipher.len()<AES_GCM_TAG_LEN{return Err(StcpError::Crypto);}let mut out=Vec::new();out.try_reserve_exact(cipher.len()-AES_GCM_TAG_LEN).map_err(|_|StcpError::NoMem)?;out.resize(cipher.len()-AES_GCM_TAG_LEN,0);let n=self.decrypt_into(nonce,aad,cipher,&mut out)?;out.truncate(n);Ok(out)}
}
impl Drop for CryptoContext{fn drop(&mut self){self.invalidate();}}
fn nc(x:&[u8])->*const u8{if x.is_empty(){core::ptr::null()}else{x.as_ptr()}}fn nm(x:&mut[u8])->*mut u8{if x.is_empty(){core::ptr::null_mut()}else{x.as_mut_ptr()}}

pub fn selftest()->Result<(),StcpError>{let mut c=CryptoContext::new()?;let mut s=CryptoContext::new()?;let cp=c.public_key();let sp=s.public_key();c.derive_session_keys(&sp,Role::Client)?;s.derive_session_keys(&cp,Role::Server)?;if !matches!(c.derive_session_keys(&sp,Role::Client),Err(StcpError::InvalidState)){return Err(StcpError::Crypto);}if !matches!(s.derive_session_keys(&cp,Role::Server),Err(StcpError::InvalidState)){return Err(StcpError::Crypto);}let aad=b"STCP-selftest";let plain=b"directional session keys";let enc=c.encrypt(0,aad,plain)?;let dec=s.decrypt(0,aad,&enc)?;if dec.as_slice()!=plain{return Err(StcpError::Crypto);}let mut in_place=enc.clone();let n=s.decrypt_in_place(0,aad,&mut in_place)?;in_place.truncate(n);if in_place.as_slice()!=plain{return Err(StcpError::Crypto);}let mut bad=enc.clone();if let Some(x)=bad.last_mut(){*x^=1;}if s.decrypt(0,aad,&bad).is_ok(){return Err(StcpError::Crypto);}if s.decrypt(0,b"wrong-AAD",&enc).is_ok(){return Err(StcpError::Crypto);}if s.decrypt(1,aad,&enc).is_ok(){return Err(StcpError::Crypto);}let mut bad_in_place=bad.clone();if s.decrypt_in_place(0,aad,&mut bad_in_place).is_ok(){return Err(StcpError::Crypto);}if c.decrypt(0,aad,&enc).is_ok(){return Err(StcpError::Crypto);}Ok(())}

#[cfg(test)]
mod control_vectors {
    use super::*;
    #[test]
    fn empty_control_gcm_matches_independent_vector() {
        let mut context = CryptoContext::new().unwrap();
        let mut data = [0u8;32];
        for (i,b) in data.iter_mut().enumerate() { *b=i as u8; }
        let key = crate::kdf::derive_control_key(&data);
        context.tx_control_key = Some(key);
        context.rx_control_key = Some(key);
        let header = crate::frame::Header::with_numbers(crate::frame::PacketType::Ack,24,0,7,123).unwrap().encode();
        let expected = [125,246,5,174,252,26,106,170,193,161,9,229,242,125,253,66];
        assert_eq!(context.control_tag(1,&header).unwrap(), expected);
        assert!(context.verify_control_tag(1,&header,&expected));
        assert!(!context.verify_control_tag(2,&header,&expected));
    }
}
