use std::io;

/// Errors a hardware key backend (TPM, Android Keystore, Secure Enclave, ...) can report.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("falsche PIN")]
    WrongPin,
    #[error("Hardware-Schlüssel ist wegen zu vieler Fehlversuche vorübergehend gesperrt")]
    LockedOut,
    #[error("Slot gehört zu einem anderen Gerät, oder der Hardware-Schlüssel wurde zurückgesetzt")]
    WrongDevice,
    #[error("Hardware-Schlüssel nicht verfügbar: {0}")]
    Unavailable(String),
    #[error("Hardware-Fehler: {0}")]
    Other(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Ein-/Ausgabefehler: {0}")]
    Io(#[from] io::Error),
    #[error("Entschlüsselung fehlgeschlagen: falscher Schlüssel oder beschädigte/manipulierte Daten")]
    Decrypt,
    #[error("Kein Schlüssel-Slot passt zu diesem Schlüssel")]
    NoMatchingSlot,
    #[error("Ungültiger Wiederherstellungsschlüssel: {0}")]
    InvalidRecoveryKey(String),
    #[error("Hier liegt kein Tresor (vault.json fehlt oder ist unlesbar)")]
    NotAVault,
    #[error("Hier liegt bereits ein Tresor")]
    AlreadyExists,
    #[error("Nicht unterstützte Tresor-Version {0}")]
    UnsupportedVersion(u32),
    #[error("Beschädigte Daten: {0}")]
    Corrupt(String),
    #[error("Ungültiger Pfad: {0:?}")]
    InvalidPath(String),
    #[error("Nicht gefunden: {0}")]
    NotFound(String),
    #[error("Ist ein Ordner: {0}")]
    IsDir(String),
    #[error("Ist kein Ordner: {0}")]
    NotDir(String),
    #[error("Existiert bereits: {0}")]
    Exists(String),
    #[error("Ordner ist nicht leer: {0}")]
    DirNotEmpty(String),
    #[error(transparent)]
    Hardware(#[from] SealError),
    #[error("{0}")]
    Policy(String),
    #[error("Kryptofehler: {0}")]
    Crypto(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn corrupt(msg: impl Into<String>) -> Self {
        Error::Corrupt(msg.into())
    }
}
