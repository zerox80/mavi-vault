//! TPM 2.0 hardware slot.
//!
//! The vault's per-slot key-encryption key is stored inside a TPM *sealed data object*:
//! - parent: the TPM's standard storage root key (ECC P-256, derived from the owner seed, so it
//!   is the same key on every boot but differs on every other TPM and after a TPM clear),
//! - attributes `fixedTPM | fixedParent | userWithAuth`, **not** `noDA`: every wrong PIN counts
//!   towards the TPM's dictionary-attack lockout,
//! - authValue = SHA-256 of the PIN (domain separated), so the PIN never leaves this process
//!   in clear text,
//! - that lockout only helps if nobody can reset it at will, see [`Lockout`],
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
            Err(SealError::Unavailable("TPM support is only available on Linux so far".into()))
        }
        pub fn lockout(&self) -> Result<Lockout, SealError> {
            Err(SealError::Unavailable("not supported".into()))
        }
    }

    impl Sealer for Tpm2 {
        fn backend(&self) -> &str {
            BACKEND
        }
        fn seal(&self, _: &[u8; 32], _: Option<&[u8]>) -> Result<Vec<u8>, SealError> {
            Err(SealError::Unavailable("not supported".into()))
        }
        fn unseal(&self, _: &[u8], _: Option<&[u8]>) -> Result<Key, SealError> {
            Err(SealError::Unavailable("not supported".into()))
        }
    }
}
#[cfg(not(target_os = "linux"))]
pub use unsupported::Tpm2;

/// How the TPM limits guessing of the PIN (its dictionary-attack protection). Only this limit
/// makes a short PIN acceptable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lockout {
    /// Is there a password (`lockoutAuth`) on resetting the count of wrong PINs? Without one,
    /// anybody who can talk to the TPM can reset it before the TPM ever blocks.
    pub reset_protected: bool,
    /// Wrong PINs until the TPM blocks.
    pub max_tries: u32,
    /// Seconds until the TPM forgets one wrong PIN. 0: the protection is switched off.
    pub recovery_secs: u32,
}

impl Lockout {
    /// From the TPM properties `TPM_PT_PERMANENT`, `TPM_PT_MAX_AUTH_FAIL` and
    /// `TPM_PT_LOCKOUT_INTERVAL`.
    #[cfg(any(target_os = "linux", test))]
    fn from_properties(permanent: u32, max_auth_fail: u32, lockout_interval: u32) -> Self {
        const LOCKOUT_AUTH_SET: u32 = 1 << 2; // TPMA_PERMANENT.lockoutAuthSet
        Self {
            reset_protected: permanent & LOCKOUT_AUTH_SET != 0,
            max_tries: max_auth_fail,
            recovery_secs: lockout_interval,
        }
    }

    /// PINs that can be tried within a year without resetting the count.
    fn tries_per_year(&self) -> u64 {
        const YEAR: u64 = 365 * 24 * 60 * 60;
        match self.recovery_secs {
            0 => u64::MAX,
            s => u64::from(self.max_tries) + YEAR / u64::from(s),
        }
    }

    /// What the user should know before relying on a short PIN; `None` if the limit is sound.
    pub fn warning(&self) -> Option<&'static str> {
        // One in ten PINs of six digits, the shortest that the CLI and the app accept.
        if self.tries_per_year() >= 100_000 {
            Some(
                "This TPM hardly limits how often a PIN can be tried, so a short PIN can be guessed. \
                 Use a long PIN with letters and digits.",
            )
        } else if !self.reset_protected {
            Some(
                "This TPM has no lockout password. Anyone who has this device can reset the count of wrong PINs \
                 and keep guessing. Use a long PIN with letters and digits, or set a lockout password (see the README).",
            )
        } else {
            None
        }
    }
}

impl Tpm2 {
    /// Warning to show before a PIN is set for this TPM, if there is reason for one. Also warns
    /// if the TPM does not tell.
    pub fn pin_warning(&self) -> Option<String> {
        match self.lockout() {
            Ok(l) => l.warning().map(str::to_owned),
            Err(e) => Some(format!("Could not check whether this TPM limits guessing of the PIN ({e}). Use a long PIN to be safe.")),
        }
    }
}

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
        let bad = || SealError::Other("TPM slot data is corrupted".into());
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

#[cfg(test)]
mod tests {
    use super::*;

    const AUTH_SET: u32 = 0b100;

    #[test]
    fn reads_the_lockout_auth_bit() {
        // The neighbouring bits (ownerAuthSet, endorsementAuthSet, inLockout, …) say nothing about it.
        assert!(!Lockout::from_properties(0b111_0000_0011, 32, 7200).reset_protected);
        let l = Lockout::from_properties(AUTH_SET, 32, 7200);
        assert_eq!(l, Lockout { reset_protected: true, max_tries: 32, recovery_secs: 7200 });
    }

    #[test]
    fn warns_if_the_pin_can_be_guessed() {
        let warning = |permanent, max, interval| Lockout::from_properties(permanent, max, interval).warning();
        // Usual settings: 32 tries, then one every 2 h or (Windows) every 10 min.
        assert_eq!(warning(AUTH_SET, 32, 7200), None);
        assert_eq!(warning(AUTH_SET, 32, 600), None);
        assert!(warning(0, 32, 7200).unwrap().contains("no lockout password"));
        // Switched off, or on in name only: a lockout password does not help then.
        for (max, interval) in [(32, 0), (32, 1), (u32::MAX, 7200)] {
            for permanent in [0, AUTH_SET] {
                assert!(warning(permanent, max, interval).unwrap().contains("hardly limits"), "{max} {interval}");
            }
        }
    }
}
