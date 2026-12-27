use std::fs;
use std::sync::Arc;

use mavinator_core::{
    Argon2Params, Error, FsStorage, RecoveryKey, SealError, Sealer, SlotKind, Storage, Unlock, Vault,
    crypto::{self, Key}, transfer,
};
use zeroize::Zeroizing;

const FAST: Argon2Params = Argon2Params { m_kib: 64, t: 1, p: 1 };

fn storage(dir: &tempfile::TempDir) -> Arc<dyn Storage> {
    Arc::new(FsStorage::new(dir.path()))
}

/// Stand-in for a hardware key store: "seals" with a device secret, checks the PIN.
struct FakeHw {
    device: [u8; 32],
}

impl Sealer for FakeHw {
    fn backend(&self) -> &str {
        "fake"
    }
    fn seal(&self, secret: &[u8; 32], pin: Option<&[u8]>) -> Result<Vec<u8>, SealError> {
        let k = crypto::hkdf(&self.device, pin.unwrap_or_default(), b"fake");
        crypto::seal(&k, b"", secret).map_err(|e| SealError::Other(e.to_string()))
    }
    fn unseal(&self, sealed: &[u8], pin: Option<&[u8]>) -> Result<Key, SealError> {
        // Distinguish "other device" from "wrong PIN" the way a TPM does (load vs. auth failure).
        let k = crypto::hkdf(&self.device, pin.unwrap_or_default(), b"fake");
        crypto::open_key(&k, b"", sealed).map_err(|_| {
            let right_pin = crypto::hkdf(&self.device, b"1234", b"fake");
            if crypto::open_key(&right_pin, b"", sealed).is_ok() { SealError::WrongPin } else { SealError::WrongDevice }
        })
    }
}

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

fn read(v: &Vault, p: &str) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    v.read_file(p, &mut out)?;
    Ok(out)
}

#[test]
fn create_write_reopen_with_recovery_key() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, rk) = Vault::create(storage(&dir)).unwrap();
    let words = rk.words().join(" ");
    assert_eq!(rk.words().len(), 24);

    let files = [("a.txt", 0usize), ("Photos/2025/b.jpg", 200_000), ("Photos/c.bin", 65_536)];
    for (i, (p, len)) in files.iter().enumerate() {
        v.write_file(p, &mut data(*len, i as u8).as_slice(), Some(1_700_000_000)).unwrap();
    }
    v.commit().unwrap();
    drop(v);

    // Words can be typed sloppily (case, numbering, line breaks).
    let messy = rk
        .words()
        .iter()
        .enumerate()
        .map(|(i, w)| format!("{}. {}", i + 1, w.to_uppercase()))
        .collect::<Vec<_>>()
        .join("\n");
    for input in [words.as_str(), messy.as_str()] {
        let rk2 = RecoveryKey::parse(input).unwrap();
        let v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk2)).unwrap();
        for (i, (p, len)) in files.iter().enumerate() {
            assert_eq!(read(&v, p).unwrap(), data(*len, i as u8), "{p}");
        }
        let root: Vec<_> = v.list("").unwrap().into_iter().map(|e| (e.name, e.is_dir)).collect();
        assert_eq!(root, vec![("Photos".into(), true), ("a.txt".into(), false)]);
        let photos: Vec<_> = v.list("Photos").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(photos, vec!["2025", "c.bin"]);
    }
}

#[test]
fn wrong_keys_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, _rk) = Vault::create(storage(&dir)).unwrap();
    v.add_passphrase_slot(b"correct", "pw", FAST).unwrap();
    drop(v);

    let other = RecoveryKey::generate().unwrap();
    assert!(matches!(Vault::unlock(storage(&dir), Unlock::Recovery(&other)), Err(Error::NoMatchingSlot)));
    assert!(matches!(Vault::unlock(storage(&dir), Unlock::Passphrase(b"wrong")), Err(Error::NoMatchingSlot)));
    assert!(Vault::unlock(storage(&dir), Unlock::Passphrase(b"correct")).is_ok());

    // A typo in the words is caught by the checksum.
    let mut words = other.words().to_vec();
    words[3] = if words[3] == "abandon" { "ability".into() } else { "abandon".into() };
    assert!(matches!(RecoveryKey::parse(&words.join(" ")), Err(Error::InvalidRecoveryKey(_))));
}

#[test]
fn hardware_slot_device_binding_and_pin() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, rk) = Vault::create(storage(&dir)).unwrap();
    let laptop = FakeHw { device: [1; 32] };
    let phone = FakeHw { device: [2; 32] };
    v.add_hardware_slot(&laptop, Some(b"1234"), "laptop").unwrap();
    v.write_file("x", &mut &b"secret"[..], None).unwrap();
    v.commit().unwrap();
    drop(v);

    let v = Vault::unlock(storage(&dir), Unlock::Hardware { sealer: &laptop, pin: Some(b"1234") }).unwrap();
    assert_eq!(read(&v, "x").unwrap(), b"secret");
    drop(v);

    let wrong_pin = Vault::unlock(storage(&dir), Unlock::Hardware { sealer: &laptop, pin: Some(b"9999") });
    assert!(matches!(wrong_pin, Err(Error::Hardware(SealError::WrongPin))));
    // No PIN given: the PIN slot is not even tried.
    assert!(matches!(Vault::unlock(storage(&dir), Unlock::Hardware { sealer: &laptop, pin: None }), Err(Error::NoMatchingSlot)));
    // Restored on another device: hardware slot does not work there ...
    assert!(matches!(
        Vault::unlock(storage(&dir), Unlock::Hardware { sealer: &phone, pin: Some(b"1234") }),
        Err(Error::NoMatchingSlot)
    ));
    // ... so the recovery key opens it and the new device gets its own slot.
    let mut v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk)).unwrap();
    v.add_hardware_slot(&phone, Some(b"1234"), "phone").unwrap();
    drop(v);
    let v = Vault::unlock(storage(&dir), Unlock::Hardware { sealer: &phone, pin: Some(b"1234") }).unwrap();
    assert_eq!(read(&v, "x").unwrap(), b"secret");
}

#[test]
fn last_portable_slot_cannot_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, _rk) = Vault::create(storage(&dir)).unwrap();
    let hw = FakeHw { device: [1; 32] };
    v.add_hardware_slot(&hw, Some(b"1234"), "laptop").unwrap();
    let recovery_id = v.slots().iter().find(|s| matches!(s.kind, SlotKind::Recovery { .. })).unwrap().id.clone();
    assert!(matches!(v.remove_slot(&recovery_id), Err(Error::Policy(_))));

    let (_, rk2) = v.add_recovery_slot("new").unwrap();
    v.remove_slot(&recovery_id).unwrap();
    drop(v);
    assert!(Vault::unlock(storage(&dir), Unlock::Recovery(&rk2)).is_ok());
}

#[test]
fn tampering_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, rk) = Vault::create(storage(&dir)).unwrap();
    v.write_file("a", &mut data(150_000, 1).as_slice(), None).unwrap();
    v.write_file("b", &mut data(150_000, 2).as_slice(), None).unwrap();
    v.commit().unwrap();
    let blob_of = |v: &Vault, p: &str| match v.stat(p).unwrap().unwrap() {
        mavinator_core::Entry::File { blob, .. } => dir.path().join("blobs").join(hex::encode(&blob[..1])).join(hex::encode(blob)),
        _ => unreachable!(),
    };
    let (pa, pb) = (blob_of(&v, "a"), blob_of(&v, "b"));
    drop(v);

    // Swap two encrypted files.
    let (ba, bb) = (fs::read(&pa).unwrap(), fs::read(&pb).unwrap());
    fs::write(&pa, &bb).unwrap();
    fs::write(&pb, &ba).unwrap();
    let v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk)).unwrap();
    assert!(read(&v, "a").is_err());
    let report = v.verify(|_| {}).unwrap();
    assert_eq!(report.damaged.len(), 2);
    drop(v);

    // Flip one bit.
    fs::write(&pb, &bb).unwrap();
    let mut flipped = ba.clone();
    flipped[100_000] ^= 0x10;
    fs::write(&pa, &flipped).unwrap();
    let v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk)).unwrap();
    assert!(matches!(read(&v, "a"), Err(Error::Decrypt)));
    assert_eq!(read(&v, "b").unwrap(), data(150_000, 2));

    // Header slot manipulation: a changed salt invalidates that slot.
    drop(v);
    let hdr = dir.path().join("vault.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&hdr).unwrap()).unwrap();
    json["slots"][0]["salt"] = serde_json::Value::String("AAAAAAAAAAAAAAAAAAAAAA==".into());
    fs::write(&hdr, serde_json::to_vec(&json).unwrap()).unwrap();
    fs::write(dir.path().join("vault.json.bak"), serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(matches!(Vault::unlock(storage(&dir), Unlock::Recovery(&rk)), Err(Error::NoMatchingSlot)));
}

#[test]
fn survives_broken_header_and_broken_latest_index() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, rk) = Vault::create(storage(&dir)).unwrap();
    v.write_file("one", &mut &b"1"[..], None).unwrap();
    v.commit().unwrap();
    v.write_file("two", &mut &b"2"[..], None).unwrap();
    v.commit().unwrap();
    drop(v);

    // Half-written main header -> falls back to vault.json.bak.
    fs::write(dir.path().join("vault.json"), b"{\"format\": \"mavin").unwrap();
    // Newest index generation damaged -> falls back to the previous one.
    let mut idx: Vec<_> = fs::read_dir(dir.path().join("index")).unwrap().map(|e| e.unwrap().path()).collect();
    idx.sort();
    let newest = idx.last().unwrap();
    let mut bytes = fs::read(newest).unwrap();
    let n = bytes.len();
    bytes.truncate(n - 3);
    fs::write(newest, bytes).unwrap();

    let v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk)).unwrap();
    assert_eq!(read(&v, "one").unwrap(), b"1");
    assert!(matches!(read(&v, "two"), Err(Error::NotFound(_))));
    let report = v.verify(|_| {}).unwrap();
    assert_eq!(report.skipped_index_generations.len(), 1);
    // "two"'s data block exists but the readable index no longer points to it.
    assert_eq!(report.orphan_blobs.len(), 1);
}

#[test]
fn folders_remove_rename_and_garbage() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, rk) = Vault::create(storage(&dir)).unwrap();
    v.write_file("docs/a/1.txt", &mut &b"1"[..], None).unwrap();
    v.write_file("docs/a/2.txt", &mut &b"2"[..], None).unwrap();
    v.write_file("docs-x", &mut &b"x"[..], None).unwrap();
    v.mkdir("empty/deep").unwrap();
    assert!(matches!(v.write_file("docs-x/y", &mut &b""[..], None), Err(Error::NotDir(_))));
    assert!(matches!(v.remove("docs", false), Err(Error::DirNotEmpty(_))));
    v.rename("docs/a", "archive/2025").unwrap();
    assert_eq!(read(&v, "archive/2025/2.txt").unwrap(), b"2");
    v.write_file("archive/2025/2.txt", &mut &b"new"[..], None).unwrap(); // replace
    assert_eq!(v.remove("archive", true).unwrap(), 4); // archive, archive/2025, 1.txt, 2.txt
    v.commit().unwrap();
    assert_eq!(v.verify(|_| {}).unwrap().orphan_blobs.len(), 0);
    drop(v);

    let v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk)).unwrap();
    let all: Vec<_> = v.walk().map(|(p, _)| p.to_owned()).collect();
    assert_eq!(all, vec!["docs", "docs-x", "empty", "empty/deep"]);
    let blob_files = walkdir_count(&dir.path().join("blobs"));
    assert_eq!(blob_files, 1, "only docs-x's content should remain on disk");
}

#[test]
fn garbage_collection_leaves_foreign_files_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, _rk) = Vault::create(storage(&dir)).unwrap();
    v.write_file("a", &mut &b"1"[..], None).unwrap();
    v.commit().unwrap();
    let blobs = dir.path().join("blobs");
    let put = |shard: &str, name: &str| {
        fs::create_dir_all(blobs.join(shard)).unwrap();
        fs::write(blobs.join(shard).join(name), b"x").unwrap();
        blobs.join(shard).join(name)
    };
    let orphan = put("ab", "ab000000000000000000000000000001");
    let foreign = [
        put("ab", "notes.txt"),
        put("ab", "cd000000000000000000000000000001"), // wrong subfolder
        put("ab", "ab00000000000000000000000000000g"),
        put(".Trash-1000", "ab000000000000000000000000000001"),
        put("photos", "holiday.jpg"),
    ];
    fs::write(blobs.join("readme"), b"x").unwrap();

    assert_eq!(v.verify(|_| {}).unwrap().orphan_blobs, ["blobs/ab/ab000000000000000000000000000001"]);
    assert_eq!(v.collect_garbage().unwrap(), 1);
    assert!(!orphan.exists());
    for f in foreign {
        assert!(f.exists(), "{}", f.display());
    }
    assert_eq!(read(&v, "a").unwrap(), b"1");
}

#[test]
fn export_stays_inside_the_target_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, _rk) = Vault::create(storage(&dir)).unwrap();
    // Legal names on Linux, so a vault can contain them. On Windows, `C:…` leaves the target
    // folder, and `ok.txt:x` would write to a hidden stream of `ok.txt`.
    let odd = ["d/C:mavinator-test-evil.txt", "d/C:/mavinator-test-evil.txt", "d/ok.txt:x"];
    for p in odd.into_iter().chain(["d/ok.txt", "C:mavinator-test-evil.txt"]) {
        v.write_file(p, &mut p.as_bytes(), None).unwrap();
    }
    let out = tempfile::tempdir().unwrap();
    let export = |path: &str, root_name: &str| transfer::export_into(&v, path, out.path(), root_name, false, |_, _| {});

    let r = export("d", "vault").unwrap();
    assert_eq!(fs::read(out.path().join("d").join("ok.txt")).unwrap(), b"d/ok.txt");
    if cfg!(windows) {
        assert_eq!(r.files, 1);
        // The folder `d/C:` is reported as well.
        assert_eq!(r.errors.len(), 4, "{:?}", r.errors);
        assert!(matches!(export("C:mavinator-test-evil.txt", "vault"), Err(Error::InvalidPath(_))));
        assert_eq!(walkdir_count(out.path()), 1);
        assert!(!std::path::Path::new("C:mavinator-test-evil.txt").exists());
    } else {
        assert_eq!((r.files, r.errors.len()), (4, 0), "{:?}", r.errors);
    }
    assert!(matches!(export("", ".."), Err(Error::InvalidPath(_))));
}

#[test]
fn export_does_not_write_through_planted_files() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, _rk) = Vault::create(storage(&dir)).unwrap();
    v.write_file("f", &mut &b"plaintext"[..], None).unwrap();
    let out = tempfile::tempdir().unwrap();
    let (outside, target) = (out.path().join("outside"), out.path().join("f"));
    fs::write(&outside, b"keep").unwrap();
    // Works like a symlink here, but needs no privileges on Windows.
    fs::hard_link(&outside, out.path().join(".f.mavinator-part")).unwrap();

    transfer::export_file(&v, "f", &target, false).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"plaintext");
    assert_eq!(fs::read(&outside).unwrap(), b"keep");
    assert_eq!(walkdir_count(out.path()), 2);
}

fn walkdir_count(p: &std::path::Path) -> usize {
    let mut n = 0;
    for e in fs::read_dir(p).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() { n += walkdir_count(&e.path()) } else { n += 1 }
    }
    n
}

#[test]
fn passphrase_kdf_is_bound_to_params() {
    // Same passphrase and salt with different cost parameters must give a different key.
    let a = crypto::argon2id(b"pw", b"saltsalt", &FAST).unwrap();
    let b = crypto::argon2id(b"pw", b"saltsalt", &Argon2Params { m_kib: 128, ..FAST }).unwrap();
    assert_ne!(*a, *b);
    let _: Zeroizing<[u8; 32]> = a;
}

#[test]
fn recovery_words_can_be_copied_row_by_row() {
    let rk = RecoveryKey::generate().unwrap();
    let w = rk.words();
    // The CLI prints 4 columns of 6 rows: 1 7 13 19 / 2 8 14 20 / …
    let mut rows = Vec::new();
    for row in 0..6 {
        for col in 0..4 {
            let i = col * 6 + row;
            rows.push(format!("{}. {}", i + 1, w[i]));
        }
    }
    let parsed = RecoveryKey::parse(&rows.join("  ")).unwrap();
    assert_eq!(*parsed.words(), *w);
}

#[test]
fn piecewise_write_and_random_reads() {
    let dir = tempfile::tempdir().unwrap();
    let (mut v, rk) = Vault::create(storage(&dir)).unwrap();
    let content = data(3 * 65536 + 1234, 9);

    // Write in pieces of uneven size, the way a drive does.
    let mut w = v.new_writer().unwrap();
    for piece in content.chunks(4096 + 17) {
        w.write(piece).unwrap();
    }
    assert_eq!(w.len(), content.len() as u64);
    let nb = w.finish().unwrap();
    v.put_file("Folder/café.bin", nb, Some(1_700_000_000)).unwrap();
    v.set_mtime("Folder", 1_600_000_000).unwrap();
    v.commit().unwrap();

    // Discarded content leaves nothing behind.
    let mut w = v.new_writer().unwrap();
    w.write(b"is discarded").unwrap();
    drop(w);
    let w = v.new_writer().unwrap();
    drop(w.finish().unwrap());
    drop(v);

    let v = Vault::unlock(storage(&dir), Unlock::Recovery(&rk)).unwrap();
    assert_eq!(read(&v, "Folder/café.bin").unwrap(), content);
    assert!(matches!(v.stat("Folder").unwrap(), Some(mavinator_core::Entry::Dir { mtime: 1_600_000_000 })));
    let mut r = v.open_reader("Folder/café.bin").unwrap();
    assert_eq!(r.size(), content.len() as u64);
    for (off, len) in [(0, 10), (65530, 20), (65536, 65536), (3 * 65536 + 1000, 5000), (100, 200_000)] {
        let mut buf = vec![0u8; len];
        let n = r.read_at(off as u64, &mut buf).unwrap();
        let end = (off + len).min(content.len());
        assert_eq!(n, end - off, "length at {off}");
        assert_eq!(&buf[..n], &content[off..end], "content at {off}");
    }
    let mut buf = [0u8; 4];
    assert_eq!(r.read_at(content.len() as u64 + 5, &mut buf).unwrap(), 0);
    assert!(v.verify(|_| {}).unwrap().orphan_blobs.is_empty());
}
