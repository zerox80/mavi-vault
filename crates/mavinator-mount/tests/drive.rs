//! Real FUSE drive (skipped if FUSE is not available).
#![cfg(target_os = "linux")]

use std::fs;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mavinator_core::{FsStorage, RecoveryKey, Storage, Unlock, Vault};
use mavinator_mount::Drive;

fn mounted(mp: &std::path::Path) -> bool {
    let needle = format!(" {} ", mp.display());
    fs::read_to_string("/proc/self/mountinfo").unwrap().lines().any(|l| l.contains(&needle))
}

/// Locking while another program (e.g. Nautilus) still holds the drive open: unmounting must
/// not hang, the program must not be able to read anything afterwards, and everything written
/// before must be in the vault.
#[test]
fn lock_while_another_program_holds_the_drive() {
    if !mavinator_mount::supported() {
        eprintln!("no FUSE, skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("vault");
    fs::create_dir(&vault_dir).unwrap();
    let storage: Arc<dyn Storage> = Arc::new(FsStorage::new(&vault_dir));
    let (v, rk) = Vault::create(storage.clone()).unwrap();
    let words = rk.words().join(" ");
    let shared = Arc::new(Mutex::new(Some(v)));

    let drive = Drive::mount(shared.clone(), &vault_dir, &dir.path().join("mnt"), "T").unwrap();
    let mp = drive.mountpoint().to_path_buf();
    fs::create_dir(mp.join("Folder")).unwrap();
    fs::write(mp.join("Folder/a.txt"), b"hello").unwrap();

    // Holds the drive open, like an open file manager window.
    let busy = fs::File::open(mp.join("Folder")).unwrap();
    let held = fs::File::open(mp.join("Folder/a.txt")).unwrap();
    assert!(busy.metadata().unwrap().is_dir());

    let t = Instant::now();
    drive.unmount().unwrap();
    let took = t.elapsed();
    *shared.lock().unwrap() = None; // like OpenVault::lock
    assert!(took < Duration::from_secs(2), "unmounting took {took:?}");
    assert!(!mounted(&mp), "still mounted");
    assert!(!mp.exists(), "mount folder still exists");

    // The program holding the drive can no longer get at the contents.
    let mut buf = [0u8; 5];
    use std::os::unix::fs::FileExt;
    assert!(held.read_at(&mut buf, 0).is_err() || buf != *b"hello", "still readable after locking");
    let listing = fs::read_dir(format!("/proc/self/fd/{}", busy.as_raw_fd()));
    assert!(listing.is_err(), "folder still listable after locking");
    drop((busy, held));

    let rk = RecoveryKey::parse(&words).unwrap();
    let v = Vault::unlock(storage, Unlock::Recovery(&rk)).unwrap();
    let mut out = Vec::new();
    v.read_file("Folder/a.txt", &mut out).unwrap();
    assert_eq!(out, b"hello");
}
