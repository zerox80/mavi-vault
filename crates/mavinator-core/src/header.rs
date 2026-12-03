//! `vault.json`: the only unencrypted file. It holds the format version, the vault id and the
//! key slots. Every slot wraps the same random master key under a different key-encryption key.

use serde::{Deserialize, Serialize};

use crate::crypto::{self, Argon2Params, encode_parts};
use crate::error::{Error, Result};
use crate::storage::Storage;

pub const FORMAT_NAME: &str = "mavinator-vault";
pub const FORMAT_VERSION: u32 = 1;
pub const HEADER_FILE: &str = "vault.json";
/// Second copy: losing the header would make all data unrecoverable, even with the recovery key.
pub const HEADER_BACKUP: &str = "vault.json.bak";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Header {
    pub format: String,
    pub version: u32,
    /// 16 random bytes, hex.
    pub vault_id: String,
    /// Unix seconds.
    pub created: u64,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Slot {
    /// 8 hex chars, random.
    pub id: String,
    /// Free text, e.g. the device name. Not authenticated.
    pub label: String,
    pub created: u64,
    #[serde(flatten)]
    pub kind: SlotKind,
    /// Master key, encrypted with this slot's key-encryption key.
    #[serde(with = "b64")]
    pub wrapped_key: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SlotKind {
    /// 24-word recovery key, KEK = HKDF-SHA256(recovery entropy, salt).
    Recovery {
        #[serde(with = "b64")]
        salt: Vec<u8>,
    },
    /// Passphrase, KEK = Argon2id(passphrase, salt).
    Passphrase {
        #[serde(with = "b64")]
        salt: Vec<u8>,
        argon2: Argon2Params,
    },
    /// Random KEK sealed by a hardware key store (TPM 2.0, Android Keystore, Secure Enclave, ...).
    Hardware {
        /// e.g. `tpm2`
        backend: String,
        /// Whether unsealing needs a PIN.
        pin: bool,
        /// Opaque, backend-specific sealed blob.
        #[serde(with = "b64")]
        sealed: Vec<u8>,
    },
}

impl SlotKind {
    /// Recovery and passphrase slots work on any device; hardware slots only on one.
    pub fn is_portable(&self) -> bool {
        !matches!(self, SlotKind::Hardware { .. })
    }

    pub fn name(&self) -> &'static str {
        match self {
            SlotKind::Recovery { .. } => "recovery",
            SlotKind::Passphrase { .. } => "passphrase",
            SlotKind::Hardware { .. } => "hardware",
        }
    }
}

impl Slot {
    /// Associated data for the wrapped key: binds it to this vault, this slot and its parameters.
    pub(crate) fn aad(&self, vault_id: &[u8]) -> Vec<u8> {
        let mut owned: Vec<Vec<u8>> = vec![
            b"mavinator/v1/slot".to_vec(),
            vault_id.to_vec(),
            self.id.as_bytes().to_vec(),
            self.kind.name().as_bytes().to_vec(),
        ];
        match &self.kind {
            SlotKind::Recovery { salt } => owned.push(salt.clone()),
            SlotKind::Passphrase { salt, argon2 } => {
                owned.push(salt.clone());
                owned.push(argon2.m_kib.to_be_bytes().to_vec());
                owned.push(argon2.t.to_be_bytes().to_vec());
                owned.push(argon2.p.to_be_bytes().to_vec());
            }
            SlotKind::Hardware { backend, pin, sealed } => {
                owned.push(backend.as_bytes().to_vec());
                owned.push(vec![u8::from(*pin)]);
                owned.push(crypto::sha256(sealed).to_vec());
            }
        }
        let parts: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
        encode_parts(&parts)
    }
}

impl Header {
    pub fn vault_id_bytes(&self) -> Result<[u8; 16]> {
        let v = hex::decode(&self.vault_id).map_err(|_| Error::corrupt("vault_id"))?;
        v.try_into().map_err(|_| Error::corrupt("vault_id"))
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        let h: Header = serde_json::from_slice(bytes).map_err(|_| Error::NotAVault)?;
        if h.format != FORMAT_NAME {
            return Err(Error::NotAVault);
        }
        if h.version != FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(h.version));
        }
        h.vault_id_bytes()?;
        Ok(h)
    }

    /// Loads `vault.json`, falling back to `vault.json.bak` if the main copy is missing or broken.
    pub fn load(storage: &dyn Storage) -> Result<Self> {
        let mut last = Error::NotAVault;
        for name in [HEADER_FILE, HEADER_BACKUP] {
            match storage.read(name) {
                Ok(bytes) => match Self::parse(&bytes) {
                    Ok(h) => return Ok(h),
                    Err(e @ Error::UnsupportedVersion(_)) => return Err(e),
                    Err(e) => last = e,
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => last = e.into(),
            }
        }
        Err(last)
    }

    pub fn exists(storage: &dyn Storage) -> bool {
        [HEADER_FILE, HEADER_BACKUP].iter().any(|n| storage.read(n).is_ok())
    }

    pub(crate) fn save(&self, storage: &dyn Storage) -> Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| Error::corrupt(e.to_string()))?;
        storage.replace(HEADER_FILE, &json)?;
        storage.replace(HEADER_BACKUP, &json)?;
        Ok(())
    }
}

mod b64 {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}
