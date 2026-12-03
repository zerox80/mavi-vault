//! # mavinator-mount
//!
//! Hängt einen entsperrten Tresor als Laufwerk ein: Programme und der Dateimanager sehen die
//! Dateien ganz normal, alles Geschriebene landet sofort verschlüsselt im Tresor-Ordner.
//! Unverschlüsselte Daten liegen dabei nur im Arbeitsspeicher.
//!
//! Bisher nur Linux (FUSE). Windows (WinFsp) und die mobilen Plattformen folgen.

use std::sync::{Arc, Mutex};

use mavinator_core::Vault;

/// Der Tresor, geteilt zwischen Laufwerk und App. `None` heißt gesperrt.
pub type SharedVault = Arc<Mutex<Option<Vault>>>;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod thumbnails;

#[cfg(target_os = "linux")]
pub use linux::{Drive, cleanup_stale_mounts, supported};

#[cfg(not(target_os = "linux"))]
mod unsupported {
    use std::io;
    use std::path::Path;
    use std::time::Instant;

    use super::SharedVault;

    pub fn supported() -> bool {
        false
    }

    pub fn cleanup_stale_mounts() {}

    pub struct Drive(());

    impl Drive {
        pub fn mount(_vault: SharedVault, _storage_root: &Path, _base: &Path, _name: &str) -> io::Result<Drive> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "Laufwerke gibt es auf diesem System noch nicht."))
        }
        pub fn mountpoint(&self) -> &Path {
            Path::new("")
        }
        pub fn changes(&self) -> u64 {
            0
        }
        pub fn last_activity(&self) -> Instant {
            Instant::now()
        }
        pub fn open_files(&self) -> usize {
            0
        }
        pub fn is_mounted(&self) -> bool {
            false
        }
        pub fn unmount(self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub use unsupported::{Drive, cleanup_stale_mounts, supported};
