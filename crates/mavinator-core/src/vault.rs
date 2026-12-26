use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::blob::{self, BlobId};
use crate::crypto::{self, Argon2Params, KEY_LEN, Key};
use crate::error::{Error, Result, SealError};
use crate::file::{FileReader, FileWriter, NewBlob};
use crate::header::{FORMAT_NAME, FORMAT_VERSION, Header, Slot, SlotKind};
use crate::index::{Entry, Index};
use crate::paths;
use crate::recovery::RecoveryKey;
use crate::storage::Storage;

/// A hardware key store that can seal a 32-byte secret so that only this device can unseal it.
/// Implemented per platform: TPM 2.0 (Linux/Windows), Android Keystore, Apple Secure Enclave.
pub trait Sealer {
    /// Stable backend name stored in the slot, e.g. `tpm2`.
    fn backend(&self) -> &str;
    fn seal(&self, secret: &[u8; KEY_LEN], pin: Option<&[u8]>) -> std::result::Result<Vec<u8>, SealError>;
    fn unseal(&self, sealed: &[u8], pin: Option<&[u8]>) -> std::result::Result<Key, SealError>;
    /// Whether `sealed` belongs to this device, checked without using up a PIN attempt.
    /// `None` if the backend cannot tell.
    fn is_own(&self, _sealed: &[u8]) -> Option<bool> {
        None
    }
}

/// How to unlock a vault.
pub enum Unlock<'a> {
    Recovery(&'a RecoveryKey),
    Passphrase(&'a [u8]),
    /// Tries every hardware slot of the sealer's backend whose PIN requirement matches `pin`.
    Hardware { sealer: &'a dyn Sealer, pin: Option<&'a [u8]> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Debug, Default)]
pub struct VerifyReport {
    pub files_ok: usize,
    /// (path, error) of files whose content cannot be decrypted.
    pub damaged: Vec<(String, String)>,
    /// Blob files no index entry points to (e.g. left over after a crash).
    pub orphan_blobs: Vec<String>,
    /// Newer index generations that could not be read when the vault was opened.
    pub skipped_index_generations: Vec<u64>,
}

/// An unlocked vault. Changes to files are collected in memory and written by [`Vault::commit`];
/// slot changes are written immediately.
pub struct Vault {
    storage: Arc<dyn Storage>,
    header: Header,
    vault_id: [u8; 16],
    master: Key,
    index_key: Key,
    blob_key: Key,
    index: Index,
    skipped_generations: Vec<u64>,
    dirty: bool,
    pending_delete: Vec<BlobId>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn derive_keys(master: &[u8; KEY_LEN], vault_id: &[u8]) -> (Key, Key) {
    (
        crypto::hkdf(master, vault_id, b"mavinator/v1/index-key"),
        crypto::hkdf(master, vault_id, b"mavinator/v1/blob-key"),
    )
}

fn new_slot_id(header: &Header) -> Result<String> {
    loop {
        let id = hex::encode(crypto::random::<4>()?);
        if !header.slots.iter().any(|s| s.id == id) {
            return Ok(id);
        }
    }
}

/// Builds a slot whose wrapped key is the master key encrypted under `kek`.
fn finish_slot(header: &Header, vault_id: &[u8], master: &[u8; KEY_LEN], kek: &[u8; KEY_LEN], label: &str, kind: SlotKind) -> Result<Slot> {
    let mut slot = Slot { id: new_slot_id(header)?, label: label.to_owned(), created: now(), kind, wrapped_key: Vec::new() };
    slot.wrapped_key = crypto::seal(kek, &slot.aad(vault_id), master)?;
    Ok(slot)
}

fn recovery_slot(header: &Header, vault_id: &[u8], master: &[u8; KEY_LEN], rk: &RecoveryKey, label: &str) -> Result<Slot> {
    let salt = crypto::random::<16>()?.to_vec();
    let kek = rk.kek(&salt);
    finish_slot(header, vault_id, master, &kek, label, SlotKind::Recovery { salt })
}

fn unlock_master(header: &Header, vault_id: &[u8], how: Unlock<'_>) -> Result<Key> {
    let try_slot = |slot: &Slot, kek: &[u8; KEY_LEN]| crypto::open_key(kek, &slot.aad(vault_id), &slot.wrapped_key);
    match how {
        Unlock::Recovery(rk) => {
            for slot in &header.slots {
                if let SlotKind::Recovery { salt } = &slot.kind
                    && let Ok(k) = try_slot(slot, &rk.kek(salt))
                {
                    return Ok(k);
                }
            }
            Err(Error::NoMatchingSlot)
        }
        Unlock::Passphrase(pass) => {
            for slot in &header.slots {
                if let SlotKind::Passphrase { salt, argon2 } = &slot.kind {
                    let kek = crypto::argon2id(pass, salt, argon2)?;
                    if let Ok(k) = try_slot(slot, &kek) {
                        return Ok(k);
                    }
                }
            }
            Err(Error::NoMatchingSlot)
        }
        Unlock::Hardware { sealer, pin } => {
            let mut result = Err(Error::NoMatchingSlot);
            for slot in &header.slots {
                let SlotKind::Hardware { backend, pin: needs_pin, sealed } = &slot.kind else { continue };
                // Never send a PIN-less request to a PIN slot: it would count as a failed attempt.
                if backend != sealer.backend() || *needs_pin != pin.is_some() {
                    continue;
                }
                match sealer.unseal(sealed, pin) {
                    Ok(kek) => match try_slot(slot, &kek) {
                        Ok(k) => return Ok(k),
                        Err(_) => result = Err(Error::corrupt("hardware slot unsealed, but the key does not match")),
                    },
                    // A slot from another device (e.g. after restoring a backup): try the next one.
                    Err(SealError::WrongDevice) => {}
                    // Wrong PIN / lockout: stop, so we do not use up more attempts.
                    Err(e) => return Err(e.into()),
                }
            }
            result
        }
    }
}

impl Vault {
    /// Creates a new, empty vault with a single recovery-key slot.
    /// Show the returned key to the user: it is the only way back in if all devices are lost.
    pub fn create(storage: Arc<dyn Storage>) -> Result<(Vault, RecoveryKey)> {
        if Header::exists(&*storage) || !storage.list("index")?.is_empty() || !storage.list("blobs")?.is_empty() {
            return Err(Error::AlreadyExists);
        }
        let vault_id = crypto::random::<16>()?;
        let master = crypto::random_key()?;
        let mut header = Header {
            format: FORMAT_NAME.into(),
            version: FORMAT_VERSION,
            vault_id: hex::encode(vault_id),
            created: now(),
            slots: Vec::new(),
        };
        let rk = RecoveryKey::generate()?;
        let slot = recovery_slot(&header, &vault_id, &master, &rk, "Recovery key")?;
        header.slots.push(slot);
        let (index_key, blob_key) = derive_keys(&master, &vault_id);
        let vault = Vault {
            storage,
            header,
            vault_id,
            master,
            index_key,
            blob_key,
            index: Index { generation: 1, entries: Default::default() },
            skipped_generations: Vec::new(),
            dirty: false,
            pending_delete: Vec::new(),
        };
        vault.index.save(&*vault.storage, &vault.index_key, &vault.vault_id)?;
        // The header goes last: its presence marks a complete vault.
        vault.header.save(&*vault.storage)?;
        Ok((vault, rk))
    }

    /// Reads the unencrypted header, e.g. to decide which unlock methods to offer.
    pub fn read_header(storage: &dyn Storage) -> Result<Header> {
        Header::load(storage)
    }

    pub fn unlock(storage: Arc<dyn Storage>, how: Unlock<'_>) -> Result<Vault> {
        let header = Header::load(&*storage)?;
        let vault_id = header.vault_id_bytes()?;
        let master = unlock_master(&header, &vault_id, how)?;
        let (index_key, blob_key) = derive_keys(&master, &vault_id);
        let loaded = Index::load(&*storage, &index_key, &vault_id)?;
        Ok(Vault {
            storage,
            header,
            vault_id,
            master,
            index_key,
            blob_key,
            index: loaded.index,
            skipped_generations: loaded.skipped,
            dirty: false,
            pending_delete: Vec::new(),
        })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn slots(&self) -> &[Slot] {
        &self.header.slots
    }

    // ---- key slots ---------------------------------------------------------------------------

    fn push_slot(&mut self, slot: Slot) -> Result<String> {
        let id = slot.id.clone();
        self.header.slots.push(slot);
        if let Err(e) = self.header.save(&*self.storage) {
            self.header.slots.pop();
            return Err(e);
        }
        Ok(id)
    }

    /// Adds a new recovery key (e.g. before removing an old one that may have leaked).
    pub fn add_recovery_slot(&mut self, label: &str) -> Result<(String, RecoveryKey)> {
        let rk = RecoveryKey::generate()?;
        let slot = recovery_slot(&self.header, &self.vault_id, &self.master, &rk, label)?;
        Ok((self.push_slot(slot)?, rk))
    }

    pub fn add_passphrase_slot(&mut self, passphrase: &[u8], label: &str, params: Argon2Params) -> Result<String> {
        let salt = crypto::random::<16>()?.to_vec();
        let kek = crypto::argon2id(passphrase, &salt, &params)?;
        let slot = finish_slot(&self.header, &self.vault_id, &self.master, &kek, label, SlotKind::Passphrase { salt, argon2: params })?;
        self.push_slot(slot)
    }

    /// Adds a slot bound to this device's hardware key store.
    pub fn add_hardware_slot(&mut self, sealer: &dyn Sealer, pin: Option<&[u8]>, label: &str) -> Result<String> {
        let kek = crypto::random_key()?;
        let sealed = sealer.seal(&kek, pin)?;
        let kind = SlotKind::Hardware { backend: sealer.backend().to_owned(), pin: pin.is_some(), sealed };
        let slot = finish_slot(&self.header, &self.vault_id, &self.master, &kek, label, kind)?;
        self.push_slot(slot)
    }

    /// Removes a slot. At least one recovery or passphrase slot must remain, otherwise a lost or
    /// reset device would make the vault unrecoverable.
    pub fn remove_slot(&mut self, id: &str) -> Result<()> {
        let pos = self.header.slots.iter().position(|s| s.id == id).ok_or_else(|| Error::NotFound(format!("Slot {id}")))?;
        let portable_left = self.header.slots.iter().enumerate().filter(|(i, s)| *i != pos && s.kind.is_portable()).count();
        if portable_left == 0 {
            return Err(Error::Policy(
                "This is the last recovery key or password. Without it, the vault would be lost after a device loss or reset. Create a new one first.".into(),
            ));
        }
        let removed = self.header.slots.remove(pos);
        if let Err(e) = self.header.save(&*self.storage) {
            self.header.slots.insert(pos, removed);
            return Err(e);
        }
        Ok(())
    }

    // ---- files -------------------------------------------------------------------------------

    /// Metadata of a path; the root (`""`) is always a folder.
    pub fn stat(&self, path: &str) -> Result<Option<Entry>> {
        let p = paths::normalize(path)?;
        if p.is_empty() {
            return Ok(Some(Entry::Dir { mtime: self.header.created }));
        }
        Ok(self.index.entries.get(&p).cloned())
    }

    /// Direct children of a folder, folders first, then by name.
    pub fn list(&self, dir: &str) -> Result<Vec<DirEntry>> {
        let dir = paths::normalize(dir)?;
        match self.stat(&dir)? {
            Some(Entry::Dir { .. }) => {}
            Some(Entry::File { .. }) => return Err(Error::NotDir(dir)),
            None => return Err(Error::NotFound(dir)),
        }
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let mut out = Vec::new();
        for (p, e) in self.index.entries.range(prefix.clone()..) {
            let Some(rest) = p.strip_prefix(&prefix) else { break };
            if rest.contains('/') {
                continue;
            }
            let (is_dir, size, mtime) = match e {
                Entry::Dir { mtime } => (true, 0, *mtime),
                Entry::File { size, mtime, .. } => (false, *size, *mtime),
            };
            out.push(DirEntry { name: rest.to_owned(), path: p.clone(), is_dir, size, mtime });
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    /// Every path in the vault, in sorted order.
    pub fn walk(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.index.entries.iter().map(|(p, e)| (p.as_str(), e))
    }

    fn ensure_dirs(&mut self, dir: &str) -> Result<()> {
        if dir.is_empty() {
            return Ok(());
        }
        let mut cur = String::new();
        for part in dir.split('/') {
            cur = paths::join(&cur, part);
            match self.index.entries.get(&cur) {
                Some(Entry::Dir { .. }) => {}
                Some(Entry::File { .. }) => return Err(Error::NotDir(cur)),
                None => {
                    self.index.entries.insert(cur.clone(), Entry::Dir { mtime: now() });
                    self.dirty = true;
                }
            }
        }
        Ok(())
    }

    /// Creates a folder and any missing parent folders.
    pub fn mkdir(&mut self, path: &str) -> Result<()> {
        let p = paths::normalize(path)?;
        self.ensure_dirs(&p)
    }

    /// Encrypts `src` into the vault at `path`, replacing an existing file. Returns the size.
    pub fn write_file(&mut self, path: &str, src: &mut dyn Read, mtime: Option<u64>) -> Result<u64> {
        let p = paths::normalize(path)?;
        self.check_file_target(&p)?;
        let mut w = self.new_writer()?;
        let mut buf = zeroize::Zeroizing::new(vec![0u8; blob::CHUNK]);
        loop {
            let n = match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            w.write(&buf[..n])?;
        }
        let nb = w.finish()?;
        let size = nb.size();
        self.put_file(&p, nb, mtime)?;
        Ok(size)
    }

    fn check_file_target(&self, p: &str) -> Result<()> {
        if p.is_empty() {
            return Err(Error::InvalidPath("/".into()));
        }
        if let Some(Entry::Dir { .. }) = self.index.entries.get(p) {
            return Err(Error::IsDir(p.to_owned()));
        }
        Ok(())
    }

    /// Starts writing new file content; see [`FileWriter`].
    pub fn new_writer(&self) -> Result<FileWriter> {
        let id: BlobId = crypto::random()?;
        let f = self.storage.create(&blob::storage_path(&id))?;
        Ok(FileWriter { enc: blob::Encryptor::new(&self.blob_key, &id, f)?, blob: id, storage: self.storage.clone() })
    }

    /// Makes finished content the file at `path` (replacing an existing file).
    pub fn put_file(&mut self, path: &str, mut content: NewBlob, mtime: Option<u64>) -> Result<()> {
        let p = paths::normalize(path)?;
        self.check_file_target(&p)?;
        self.ensure_dirs(paths::parent(&p).unwrap_or(""))?;
        let blob = content.blob.take().expect("unused content");
        let entry = Entry::File { size: content.size, mtime: mtime.unwrap_or_else(now), blob };
        if let Some(Entry::File { blob, .. }) = self.index.entries.insert(p, entry) {
            self.pending_delete.push(blob);
        }
        self.dirty = true;
        Ok(())
    }

    /// Sets the modification time of a file or folder.
    pub fn set_mtime(&mut self, path: &str, mtime: u64) -> Result<()> {
        let p = paths::normalize(path)?;
        if p.is_empty() {
            return Ok(());
        }
        match self.index.entries.get_mut(&p) {
            Some(Entry::Dir { mtime: m } | Entry::File { mtime: m, .. }) => {
                if *m != mtime {
                    *m = mtime;
                    self.dirty = true;
                }
                Ok(())
            }
            None => Err(Error::NotFound(p)),
        }
    }

    fn file_blob(&self, p: &str) -> Result<(u64, BlobId)> {
        match self.index.entries.get(p) {
            Some(Entry::File { size, blob, .. }) => Ok((*size, *blob)),
            Some(Entry::Dir { .. }) => Err(Error::IsDir(p.to_owned())),
            None if p.is_empty() => Err(Error::IsDir(p.to_owned())),
            None => Err(Error::NotFound(p.to_owned())),
        }
    }

    fn missing_blob(p: &str) -> impl Fn(io::Error) -> Error + '_ {
        move |e| match e.kind() {
            io::ErrorKind::NotFound => Error::corrupt(format!("data block for {p} is missing")),
            _ => e.into(),
        }
    }

    /// Decrypts the file at `path` into `dst`. Returns the size.
    pub fn read_file(&self, path: &str, dst: &mut dyn Write) -> Result<u64> {
        let p = paths::normalize(path)?;
        let (size, id) = self.file_blob(&p)?;
        let (mut src, len) = self.storage.open(&blob::storage_path(&id)).map_err(Self::missing_blob(&p))?;
        let n = blob::decrypt(&self.blob_key, &id, &mut src, len, dst)?;
        if n != size {
            return Err(Error::corrupt(format!("size of {p} does not match the index")));
        }
        Ok(n)
    }

    /// Opens the file at `path` for reads at arbitrary positions; see [`FileReader`].
    pub fn open_reader(&self, path: &str) -> Result<FileReader> {
        let p = paths::normalize(path)?;
        let (size, id) = self.file_blob(&p)?;
        let src = self.storage.open_random(&blob::storage_path(&id)).map_err(Self::missing_blob(&p))?;
        FileReader::open(src, self.blob_key.clone(), id, size)
    }

    /// Removes a file or folder. Folders with content need `recursive`. Returns the number of
    /// removed entries.
    pub fn remove(&mut self, path: &str, recursive: bool) -> Result<usize> {
        let p = paths::normalize(path)?;
        if p.is_empty() {
            return Err(Error::InvalidPath("/".into()));
        }
        let entry = self.index.entries.get(&p).ok_or_else(|| Error::NotFound(p.clone()))?;
        let mut victims = vec![p.clone()];
        if let Entry::Dir { .. } = entry {
            let children: Vec<String> = self.index.entries.keys().filter(|k| paths::is_inside(k, &p)).cloned().collect();
            if !children.is_empty() && !recursive {
                return Err(Error::DirNotEmpty(p));
            }
            victims.extend(children);
        }
        for v in &victims {
            if let Some(Entry::File { blob, .. }) = self.index.entries.remove(v) {
                self.pending_delete.push(blob);
            }
        }
        self.dirty = true;
        Ok(victims.len())
    }

    /// Moves or renames a file or folder.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let from = paths::normalize(from)?;
        let to = paths::normalize(to)?;
        if from.is_empty() || to.is_empty() || paths::is_inside(&to, &from) {
            return Err(Error::InvalidPath(to));
        }
        if !self.index.entries.contains_key(&from) {
            return Err(Error::NotFound(from));
        }
        if self.index.entries.contains_key(&to) {
            return Err(Error::Exists(to));
        }
        self.ensure_dirs(paths::parent(&to).unwrap_or(""))?;
        let moving: Vec<String> = self.index.entries.keys().filter(|k| **k == from || paths::is_inside(k, &from)).cloned().collect();
        for old in moving {
            let e = self.index.entries.remove(&old).expect("listed above");
            let new = format!("{to}{}", &old[from.len()..]);
            self.index.entries.insert(new, e);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn has_uncommitted_changes(&self) -> bool {
        self.dirty
    }

    /// Writes a new index generation, then deletes the contents of replaced or removed files.
    pub fn commit(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let mut next = self.index.clone();
        next.generation = self.index.next_generation(&*self.storage)?;
        next.save(&*self.storage, &self.index_key, &self.vault_id)?;
        self.index = next;
        self.dirty = false;
        for b in self.pending_delete.drain(..) {
            let _ = self.storage.remove(&blob::storage_path(&b));
        }
        Ok(())
    }

    fn referenced_blobs(&self) -> std::collections::HashSet<BlobId> {
        self.index
            .entries
            .values()
            .filter_map(|e| match e {
                Entry::File { blob, .. } => Some(*blob),
                Entry::Dir { .. } => None,
            })
            .chain(self.pending_delete.iter().copied())
            .collect()
    }

    /// Data blocks that no file refers to. Garbage collection deletes them, so only files count
    /// that this program could have stored itself; anything else in there is left alone.
    fn orphan_blobs(&self) -> Result<Vec<String>> {
        let referenced = self.referenced_blobs();
        let mut orphans = Vec::new();
        for shard in self.storage.list("blobs")? {
            if shard.len() != 2 || !shard.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                continue;
            }
            for name in self.storage.list(&format!("blobs/{shard}"))? {
                let Ok(id) = blob::parse_id(&name) else { continue };
                if name.starts_with(&shard) && !referenced.contains(&id) {
                    orphans.push(blob::storage_path(&id));
                }
            }
        }
        Ok(orphans)
    }

    /// Decrypts every file and looks for leftover data blocks. Does not change anything.
    pub fn verify(&self, mut progress: impl FnMut(&str)) -> Result<VerifyReport> {
        let mut report = VerifyReport { skipped_index_generations: self.skipped_generations.clone(), ..Default::default() };
        for (p, e) in &self.index.entries {
            if let Entry::File { .. } = e {
                progress(p);
                match self.read_file(p, &mut io::sink()) {
                    Ok(_) => report.files_ok += 1,
                    Err(err) => report.damaged.push((p.clone(), err.to_string())),
                }
            }
        }
        report.orphan_blobs = self.orphan_blobs()?;
        Ok(report)
    }

    /// Commits, then deletes data blocks that no file refers to. Returns how many were deleted.
    pub fn collect_garbage(&mut self) -> Result<usize> {
        self.commit()?;
        let orphans = self.orphan_blobs()?;
        for o in &orphans {
            self.storage.remove(o)?;
        }
        Ok(orphans.len())
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        // Keys are zeroized by `Zeroizing`. Uncommitted changes are intentionally discarded.
    }
}
