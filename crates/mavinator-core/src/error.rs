use std::io;

/// Errors a hardware key backend (TPM, Android Keystore, Secure Enclave, ...) can report.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("Wrong PIN")]
    WrongPin,
    #[error("Hardware key is temporarily locked after too many failed attempts")]
    LockedOut,
    #[error("Slot belongs to another device, or the hardware key was reset")]
    WrongDevice,
    #[error("Hardware key not available: {0}")]
    Unavailable(String),
    #[error("Hardware error: {0}")]
    Other(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Decryption failed: wrong key or corrupted/tampered data")]
    Decrypt,
    #[error("No key slot matches this key")]
    NoMatchingSlot,
    #[error("Invalid recovery key: {0}")]
    InvalidRecoveryKey(String),
    #[error("No vault here (vault.json is missing or unreadable)")]
    NotAVault,
    #[error("There is already a vault here")]
    AlreadyExists,
    #[error("Unsupported vault version {0}")]
    UnsupportedVersion(u32),
    #[error("Corrupted data: {0}")]
    Corrupt(String),
    #[error("Invalid path: {0:?}")]
    InvalidPath(String),
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Is a folder: {0}")]
    IsDir(String),
    #[error("Not a folder: {0}")]
    NotDir(String),
    #[error("Already exists: {0}")]
    Exists(String),
    #[error("Folder is not empty: {0}")]
    DirNotEmpty(String),
    #[error(transparent)]
    Hardware(#[from] SealError),
    #[error("{0}")]
    Policy(String),
    #[error("Crypto error: {0}")]
    Crypto(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn corrupt(msg: impl Into<String>) -> Self {
        Error::Corrupt(msg.into())
    }
}
