//! Echtes FUSE-Laufwerk (wird übersprungen, wenn es kein FUSE gibt).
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

/// Sperren, während ein anderes Programm (z. B. Nautilus) das Laufwerk noch offen hält: Das
/// Aushängen darf nicht hängen, das Programm darf danach nichts mehr lesen, und alles vorher
/// Geschriebene muss im Tresor stehen.
#[test]
fn lock_while_another_program_holds_the_drive() {
    if !mavinator_mount::supported() {
        eprintln!("kein FUSE, übersprungen");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("tresor");
    fs::create_dir(&vault_dir).unwrap();
    let storage: Arc<dyn Storage> = Arc::new(FsStorage::new(&vault_dir));
    let (v, rk) = Vault::create(storage.clone()).unwrap();
    let words = rk.words().join(" ");
    let shared = Arc::new(Mutex::new(Some(v)));

    let drive = Drive::mount(shared.clone(), &vault_dir, &dir.path().join("mnt"), "T").unwrap();
    let mp = drive.mountpoint().to_path_buf();
    fs::create_dir(mp.join("Ordner")).unwrap();
    fs::write(mp.join("Ordner/a.txt"), b"hallo").unwrap();

    // Hält das Laufwerk fest, wie ein offenes Dateimanager-Fenster.
    let busy = fs::File::open(mp.join("Ordner")).unwrap();
    let held = fs::File::open(mp.join("Ordner/a.txt")).unwrap();
    assert!(busy.metadata().unwrap().is_dir());

    let t = Instant::now();
    drive.unmount().unwrap();
    let took = t.elapsed();
    *shared.lock().unwrap() = None; // wie OpenVault::lock
    assert!(took < Duration::from_secs(2), "Aushängen dauerte {took:?}");
    assert!(!mounted(&mp), "noch eingehängt");
    assert!(!mp.exists(), "Einhängeordner noch da");

    // Das festhaltende Programm kommt nicht mehr an Inhalte.
    let mut buf = [0u8; 5];
    use std::os::unix::fs::FileExt;
    assert!(held.read_at(&mut buf, 0).is_err() || buf != *b"hallo", "nach dem Sperren noch lesbar");
    let listing = fs::read_dir(format!("/proc/self/fd/{}", busy.as_raw_fd()));
    assert!(listing.is_err(), "Ordner nach dem Sperren noch auflistbar");
    drop((busy, held));

    let rk = RecoveryKey::parse(&words).unwrap();
    let v = Vault::unlock(storage, Unlock::Recovery(&rk)).unwrap();
    let mut out = Vec::new();
    v.read_file("Ordner/a.txt", &mut out).unwrap();
    assert_eq!(out, b"hallo");
}
