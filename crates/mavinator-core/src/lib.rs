//! # mavinator-core
//!
//! Encrypted vault format: a plain folder of encrypted files that can be backed up by copying.
//!
//! ```text
//! <vault>/
//! ├── vault.json, vault.json.bak   format version, vault id, key slots (wrapped master key)
//! ├── index/<generation>.idx       encrypted folder tree (names, sizes, times, blob ids)
//! └── blobs/<xx>/<blob id>         encrypted file contents in 64 KiB chunks
//! ```
//!
//! See `docs/FORMAT.md` for the full specification.

mod blob;
pub mod crypto;
mod error;
mod file;
pub mod header;
mod index;
mod paths;
pub mod recovery;
pub mod storage;
pub mod transfer;
mod vault;

pub use crypto::Argon2Params;
pub use error::{Error, Result, SealError};
pub use file::{FileReader, FileWriter, NewBlob};
pub use header::{Header, Slot, SlotKind};
pub use index::Entry;
pub use recovery::RecoveryKey;
pub use storage::{FsStorage, RandomRead, Storage, StorageFile};
pub use vault::{DirEntry, Sealer, Unlock, Vault, VerifyReport};
