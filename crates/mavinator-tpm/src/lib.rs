//! TPM 2.0 hardware slot.
//!
//! The vault's per-slot key-encryption key is stored inside a TPM *sealed data object*:
//! - parent: the TPM's standard storage root key (ECC P-256, derived from the owner seed, so it
//!   is the same key on every boot but differs on every other TPM and after a TPM clear),
//! - attributes `fixedTPM | fixedParent | userWithAuth`, **not** `noDA`: every wrong PIN counts
//!   towards the TPM's dictionary-attack lockout,
//! - authValue = SHA-256 of the PIN (domain separated), so the PIN never leaves this process
//!   in clear text,
//! - all commands carrying secrets run in a salted HMAC session with parameter encryption
//!   (AES-128-CFB), so the PIN and the unsealed key are not readable on the LPC/SPI bus.
//!
//! Only the encrypted object (TPM2B_PUBLIC + TPM2B_PRIVATE) is stored in the vault header;
//! it is useless without this exact TPM.

use mavinator_core::SealError;

/// Backend name stored in hardware slots.
pub const BACKEND: &str = "tpm2";

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::Tpm2;

#[cfg(not(target_os = "linux"))]
mod unsupported {
    use super::*;
    use mavinator_core::{Sealer, crypto::Key};

    /// Placeholder until the Windows (NCrypt / Platform Crypto Provider) backend exists.
    pub struct Tpm2;

    impl Tpm2 {
        pub fn is_present() -> bool {
            false
        }
        pub fn open() -> Result<Self, SealError> {
            Err(SealError::Unavailable("TPM-Unterstützung gibt es bisher nur unter Linux".into()))
        }
    }

    impl Sealer for Tpm2 {
        fn backend(&self) -> &str {
            BACKEND
        }
        fn seal(&self, _: &[u8; 32], _: Option<&[u8]>) -> Result<Vec<u8>, SealError> {
            Err(SealError::Unavailable("nicht unterstützt".into()))
        }
        fn unseal(&self, _: &[u8], _: Option<&[u8]>) -> Result<Key, SealError> {
            Err(SealError::Unavailable("nicht unterstützt".into()))
        }
    }
}
#[cfg(not(target_os = "linux"))]
pub use unsupported::Tpm2;

/// TPM authValue derived from the PIN.
#[allow(dead_code)]
fn pin_auth_value(pin: &[u8]) -> zeroize::Zeroizing<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"mavinator/v1/tpm-pin\0");
    h.update(pin);
    zeroize::Zeroizing::new(h.finalize().to_vec())
}

/// Sealed blob layout: `"MVT2" || 1 || u16 len || TPM2B_PUBLIC (marshalled) || u16 len || TPM2B_PRIVATE`.
#[allow(dead_code)]
mod blob {
    use super::SealError;

    const MAGIC: &[u8; 4] = b"MVT2";
    const VERSION: u8 = 1;

    pub fn encode(public: &[u8], private: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 + public.len() + private.len());
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        for part in [public, private] {
            out.extend_from_slice(&(part.len() as u16).to_be_bytes());
            out.extend_from_slice(part);
        }
        out
    }

    pub fn decode(data: &[u8]) -> Result<(&[u8], &[u8]), SealError> {
        let bad = || SealError::Other("TPM-Slot-Daten beschädigt".into());
        if data.len() < 5 || &data[..4] != MAGIC || data[4] != VERSION {
            return Err(bad());
        }
        let mut rest = &data[5..];
        let mut parts = [&[][..]; 2];
        for p in &mut parts {
            if rest.len() < 2 {
                return Err(bad());
            }
            let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
            rest = &rest[2..];
            if rest.len() < len {
                return Err(bad());
            }
            *p = &rest[..len];
            rest = &rest[len..];
        }
        if !rest.is_empty() {
            return Err(bad());
        }
        Ok((parts[0], parts[1]))
    }
}
