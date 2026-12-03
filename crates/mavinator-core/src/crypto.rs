//! Thin wrappers around audited primitives (RustCrypto):
//! XChaCha20-Poly1305 for all encryption, HKDF-SHA256 for key derivation,
//! Argon2id for passphrases.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{Error, Result};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 24;
pub const TAG_LEN: usize = 16;
/// Bytes added by [`seal`]: random nonce + Poly1305 tag.
pub const SEAL_OVERHEAD: usize = NONCE_LEN + TAG_LEN;

/// A 256-bit secret key that is wiped from memory when dropped.
pub type Key = Zeroizing<[u8; KEY_LEN]>;

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|_| Error::Crypto("Zufallsquelle nicht verfügbar"))?;
    Ok(buf)
}

pub fn random_key() -> Result<Key> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(key.as_mut()).map_err(|_| Error::Crypto("Zufallsquelle nicht verfügbar"))?;
    Ok(key)
}

fn cipher(key: &[u8; KEY_LEN]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new_from_slice(key).expect("key has the correct length")
}

/// Encrypts `plaintext` with a fresh random 192-bit nonce. Output: `nonce || ciphertext || tag`.
pub fn seal(key: &[u8; KEY_LEN], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce_bytes = random::<NONCE_LEN>()?;
    let nonce = XNonce::from(nonce_bytes);
    let ct = cipher(key)
        .encrypt(&nonce, Payload { msg: plaintext, aad })
        .map_err(|_| Error::Crypto("Verschlüsselung fehlgeschlagen"))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Reverses [`seal`]. Fails with [`Error::Decrypt`] if the key, the AAD or the data do not match.
pub fn open(key: &[u8; KEY_LEN], aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if data.len() < SEAL_OVERHEAD {
        return Err(Error::Decrypt);
    }
    let (nonce, ct) = data.split_at(NONCE_LEN);
    let nonce = XNonce::try_from(nonce).map_err(|_| Error::Decrypt)?;
    cipher(key)
        .decrypt(&nonce, Payload { msg: ct, aad })
        .map(Zeroizing::new)
        .map_err(|_| Error::Decrypt)
}

/// Like [`open`], for data that must decrypt to exactly one key.
pub fn open_key(key: &[u8; KEY_LEN], aad: &[u8], data: &[u8]) -> Result<Key> {
    let pt = open(key, aad, data)?;
    let arr: [u8; KEY_LEN] = pt.as_slice().try_into().map_err(|_| Error::Decrypt)?;
    Ok(Zeroizing::new(arr))
}

pub fn hkdf(ikm: &[u8], salt: &[u8], info: &[u8]) -> Key {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut okm = Zeroizing::new([0u8; KEY_LEN]);
    hk.expand(info, okm.as_mut())
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    okm
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Argon2id cost parameters, stored per passphrase slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Argon2Params {
    /// Memory in KiB.
    pub m_kib: u32,
    /// Iterations.
    pub t: u32,
    /// Parallelism.
    pub p: u32,
}

impl Argon2Params {
    /// 256 MiB, 3 passes, 4 lanes: about a second on a current laptop or phone.
    pub const DEFAULT: Self = Self { m_kib: 256 * 1024, t: 3, p: 4 };

    /// Upper bounds, so that a manipulated header cannot make unlocking hang or exhaust memory.
    const MAX_M_KIB: u32 = 4 * 1024 * 1024;
    const MAX_T: u32 = 64;
    const MAX_P: u32 = 64;

    fn check(&self) -> Result<()> {
        if self.m_kib > Self::MAX_M_KIB || self.t > Self::MAX_T || self.p > Self::MAX_P {
            return Err(Error::corrupt("Argon2-Parameter außerhalb des erlaubten Bereichs"));
        }
        Ok(())
    }
}

pub fn argon2id(password: &[u8], salt: &[u8], params: &Argon2Params) -> Result<Key> {
    params.check()?;
    let p = argon2::Params::new(params.m_kib, params.t, params.p, Some(KEY_LEN))
        .map_err(|_| Error::corrupt("ungültige Argon2-Parameter"))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, p);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    a.hash_password_into(password, salt, out.as_mut())
        .map_err(|_| Error::Crypto("Argon2 fehlgeschlagen"))?;
    Ok(out)
}

/// Unambiguous encoding of several byte strings (each prefixed with its u32 length),
/// used for associated data and key-derivation contexts.
pub fn encode_parts(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.len() + 4).sum());
    for p in parts {
        out.extend_from_slice(&(p.len() as u32).to_be_bytes());
        out.extend_from_slice(p);
    }
    out
}
