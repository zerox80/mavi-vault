//! Interface between the Flutter app and the vault core. Everything here is translated to Dart by
//! flutter_rust_bridge (`lib/src/rust/api/vault.dart`). Calls run in a Rust thread pool, so the
//! UI stays responsive even during Argon2 or with large files.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use flutter_rust_bridge::frb;
use mavinator_core::{
    transfer, Argon2Params, Error as CoreError, FsStorage, Header, RecoveryKey, SealError, Sealer, SlotKind, Storage,
    Unlock, Vault,
};
use mavinator_mount::{Drive, SharedVault};
use mavinator_tpm::{Tpm2, BACKEND as TPM};
use zeroize::Zeroizing;

#[frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
    remove_stale_temp_dirs();
    mavinator_mount::cleanup_stale_mounts();
}

/// Base folder for decrypted working copies (in RAM on Linux).
fn temp_base() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Deletes working folders of app runs that no longer exist (crash, kill), so that no decrypted
/// copies are left behind. Folder name: `mavinator-<pid>-<random>`.
fn remove_stale_temp_dirs() {
    let Ok(rd) = fs::read_dir(temp_base()) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("mavinator-").and_then(|r| r.split('-').next()).and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !process_alive(pid) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

fn process_alive(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        Path::new("/proc").join(pid.to_string()).exists()
    } else {
        // Without a reliable check, better not to delete anything.
        true
    }
}

// ---- Types for Dart ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Password or recovery key does not match.
    WrongKey,
    WrongPin,
    /// Too many wrong PINs; the TPM is temporarily blocking attempts.
    LockedOut,
    TpmUnavailable,
    InvalidRecoveryKey,
    NotAVault,
    AlreadyExists,
    NotFound,
    Exists,
    NotEmpty,
    /// The vault has been locked.
    Locked,
    /// Action not allowed (e.g. removing the last emergency access).
    Policy,
    Corrupt,
    InvalidName,
    Io,
    Other,
}

#[derive(Debug, Clone)]
pub struct BridgeError {
    pub kind: ErrorKind,
    pub message: String,
}

impl BridgeError {
    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
}

impl From<CoreError> for BridgeError {
    fn from(e: CoreError) -> Self {
        let kind = match &e {
            CoreError::NoMatchingSlot => ErrorKind::WrongKey,
            CoreError::InvalidRecoveryKey(_) => ErrorKind::InvalidRecoveryKey,
            CoreError::NotAVault | CoreError::UnsupportedVersion(_) => ErrorKind::NotAVault,
            CoreError::AlreadyExists => ErrorKind::AlreadyExists,
            CoreError::NotFound(_) => ErrorKind::NotFound,
            CoreError::Exists(_) => ErrorKind::Exists,
            CoreError::DirNotEmpty(_) => ErrorKind::NotEmpty,
            CoreError::Policy(_) => ErrorKind::Policy,
            CoreError::Decrypt | CoreError::Corrupt(_) => ErrorKind::Corrupt,
            CoreError::InvalidPath(_) | CoreError::IsDir(_) | CoreError::NotDir(_) => ErrorKind::InvalidName,
            CoreError::Io(_) => ErrorKind::Io,
            CoreError::Hardware(h) => return seal_to_bridge(h),
            CoreError::Crypto(_) => ErrorKind::Other,
        };
        BridgeError::new(kind, e.to_string())
    }
}

fn seal_to_bridge(e: &SealError) -> BridgeError {
    let kind = match e {
        SealError::WrongPin => ErrorKind::WrongPin,
        SealError::LockedOut => ErrorKind::LockedOut,
        SealError::WrongDevice => ErrorKind::WrongKey,
        SealError::Unavailable(_) => ErrorKind::TpmUnavailable,
        SealError::Other(_) => ErrorKind::Other,
    };
    BridgeError::new(kind, e.to_string())
}

impl From<SealError> for BridgeError {
    fn from(e: SealError) -> Self {
        seal_to_bridge(&e)
    }
}

impl From<std::io::Error> for BridgeError {
    fn from(e: std::io::Error) -> Self {
        BridgeError::new(ErrorKind::Io, e.to_string())
    }
}

type Res<T> = Result<T, BridgeError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotType {
    Recovery,
    Password,
    Tpm,
    OtherHardware,
}

#[derive(Debug, Clone)]
pub struct SlotInfo {
    pub id: String,
    pub slot_type: SlotType,
    pub label: String,
    /// Unix seconds.
    pub created: i64,
    pub needs_pin: bool,
    /// Hardware slot of this device (only detectable for TPM).
    pub this_device: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpmUnlock {
    /// No TPM slot for this device (or TPM not usable).
    Unavailable,
    WithoutPin,
    WithPin,
}

#[derive(Debug, Clone)]
pub struct VaultInfo {
    pub path: String,
    pub vault_id: String,
    pub created: i64,
    pub slots: Vec<SlotInfo>,
    pub has_password: bool,
    pub tpm_unlock: TpmUnlock,
}

#[derive(Debug, Clone)]
pub struct TpmStatus {
    pub present: bool,
    pub usable: bool,
    /// Not usable: the reason. Usable: a warning if this TPM does not protect a short PIN,
    /// otherwise empty.
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: i64,
}

#[derive(Debug, Clone)]
pub struct TransferResult {
    pub files: i64,
    pub bytes: i64,
    pub errors: Vec<String>,
}

/// State of the drive of an open vault.
#[derive(Debug, Clone)]
pub struct DriveStatus {
    pub mounted: bool,
    /// Folder in which the files can be seen.
    pub path: String,
    /// Counts changes made through the drive (reload the view when it changes).
    pub changes: i64,
    /// Seconds since the last access through the drive.
    pub idle_seconds: i64,
    pub open_files: i64,
}

#[derive(Debug, Clone)]
pub struct VerifyResult {
    pub files_ok: i64,
    pub damaged: Vec<String>,
    pub orphans: i64,
    pub skipped_index_generations: i64,
}

// ---- Helper functions -------------------------------------------------------------------------

/// Is this a document location (Android: folder on a USB drive or SD card) rather than a path?
fn is_document(path: &str) -> bool {
    path.starts_with("content://")
}

fn storage(path: &str) -> Arc<dyn Storage> {
    #[cfg(target_os = "android")]
    if is_document(path) {
        return Arc::new(crate::saf::SafStorage::new(path));
    }
    Arc::new(FsStorage::new(path))
}

/// Folder name of a vault, also for document locations (…/document/1A2B-3C4D%3AFolder%2FVault).
fn location_name(path: &str) -> String {
    let last = if is_document(path) {
        let id = percent_decode(path.rsplit('/').next().unwrap_or(""));
        let rel = id.split_once(':').map(|(_, r)| r.to_owned()).unwrap_or(id);
        rel.rsplit('/').next().unwrap_or("").to_owned()
    } else {
        Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    };
    if last.is_empty() { "Vault".into() } else { last }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sets up a new vault with the requested key slots.
fn init_vault(
    storage: Arc<dyn Storage>,
    password: Option<&Zeroizing<String>>,
    tpm: Option<&Tpm2>,
    tpm_pin: Option<&Zeroizing<String>>,
) -> Result<(Vault, RecoveryKey), CoreError> {
    let (mut v, rk) = Vault::create(storage)?;
    if let Some(pw) = password {
        v.add_passphrase_slot(pw.as_bytes(), "Password", Argon2Params::DEFAULT)?;
    }
    if let Some(t) = tpm {
        v.add_hardware_slot(t, tpm_pin.map(|p| p.as_bytes()), &hostname())?;
    }
    Ok((v, rk))
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "Device".into())
}

fn open_tpm() -> Option<Tpm2> {
    if Tpm2::is_present() {
        Tpm2::open().ok()
    } else {
        None
    }
}

fn slot_infos(header: &Header, tpm: Option<&Tpm2>) -> Vec<SlotInfo> {
    header
        .slots
        .iter()
        .map(|s| {
            let (slot_type, needs_pin, this_device) = match &s.kind {
                SlotKind::Recovery { .. } => (SlotType::Recovery, false, false),
                SlotKind::Passphrase { .. } => (SlotType::Password, false, false),
                SlotKind::Hardware { backend, pin, sealed } if backend == TPM => {
                    let own = tpm.and_then(|t| t.is_own(sealed)).unwrap_or(false);
                    (SlotType::Tpm, *pin, own)
                }
                SlotKind::Hardware { pin, .. } => (SlotType::OtherHardware, *pin, false),
            };
            SlotInfo { id: s.id.clone(), slot_type, label: s.label.clone(), created: s.created as i64, needs_pin, this_device }
        })
        .collect()
}

fn vault_info(path: &str, header: &Header) -> VaultInfo {
    let tpm = open_tpm();
    let slots = slot_infos(header, tpm.as_ref());
    let own: Vec<&SlotInfo> = slots.iter().filter(|s| s.slot_type == SlotType::Tpm && s.this_device).collect();
    let tpm_unlock = if own.iter().any(|s| !s.needs_pin) {
        TpmUnlock::WithoutPin
    } else if !own.is_empty() {
        TpmUnlock::WithPin
    } else {
        TpmUnlock::Unavailable
    };
    VaultInfo {
        path: path.to_owned(),
        vault_id: header.vault_id.clone(),
        created: header.created as i64,
        has_password: slots.iter().any(|s| s.slot_type == SlotType::Password),
        slots,
        tpm_unlock,
    }
}

fn check_name(name: &str) -> Res<&str> {
    let n = name.trim();
    if n.is_empty() || n == "." || n == ".." || n.contains(['/', '\\', '\0']) {
        return Err(BridgeError::new(ErrorKind::InvalidName, format!("Invalid name: {name:?}")));
    }
    Ok(n)
}

// ---- Functions without an open vault ----------------------------------------------------------

pub fn tpm_status() -> TpmStatus {
    if !Tpm2::is_present() {
        return TpmStatus { present: false, usable: false, message: "No TPM 2.0 found.".into() };
    }
    match Tpm2::open() {
        Ok(t) => TpmStatus { present: true, usable: true, message: t.pin_warning().unwrap_or_default() },
        Err(e) => TpmStatus { present: true, usable: false, message: e.to_string() },
    }
}

/// Can a vault be mounted as a drive on this device?
pub fn drive_supported() -> bool {
    mavinator_mount::supported()
}

/// Is there a vault in this folder?
pub fn is_vault(path: String) -> bool {
    Header::exists(&*storage(&path))
}

/// Reads the unencrypted header: which ways to unlock are available on this device?
pub fn inspect_vault(path: String) -> Res<VaultInfo> {
    let header = Vault::read_header(&*storage(&path))?;
    Ok(vault_info(&path, &header))
}

// ---- Open vault -------------------------------------------------------------------------------

/// An unlocked vault. Keeps the master key in memory until [`OpenVault::lock`] is called or
/// the object is released.
#[frb(opaque)]
pub struct OpenVault {
    path: String,
    /// Shared with the drive.
    inner: SharedVault,
    recovery_words: Mutex<Option<Vec<String>>>,
    temp_dir: Mutex<Option<PathBuf>>,
    drive: Mutex<Option<Drive>>,
}

impl OpenVault {
    fn wrap(path: String, vault: Vault, recovery: Option<&RecoveryKey>) -> Self {
        Self {
            path,
            inner: Arc::new(Mutex::new(Some(vault))),
            recovery_words: Mutex::new(recovery.map(|rk| rk.words().to_vec())),
            temp_dir: Mutex::new(None),
            drive: Mutex::new(None),
        }
    }

    fn guard(&self) -> Res<MutexGuard<'_, Option<Vault>>> {
        let g = self.inner.lock().map_err(|_| BridgeError::new(ErrorKind::Other, "internal error"))?;
        if g.is_none() {
            return Err(BridgeError::new(ErrorKind::Locked, "The vault is locked."));
        }
        Ok(g)
    }

    fn with<R>(&self, f: impl FnOnce(&mut Vault) -> Result<R, CoreError>) -> Res<R> {
        let mut g = self.guard()?;
        f(g.as_mut().expect("checked in guard")).map_err(Into::into)
    }

    /// Creates `parent_dir/name` as a new vault. Without `password`, only with TPM or the
    /// recovery key. Fetch the 24 words afterwards with [`take_recovery_words`].
    pub fn create(
        parent_dir: String,
        name: String,
        password: Option<String>,
        use_tpm: bool,
        tpm_pin: Option<String>,
    ) -> Res<OpenVault> {
        let password = password.map(Zeroizing::new);
        let tpm_pin = tpm_pin.map(Zeroizing::new);
        let name = check_name(&name)?;
        #[cfg(target_os = "android")]
        if is_document(&parent_dir) {
            return Self::create_document(&parent_dir, name, password.as_ref(), tpm_pin.as_ref(), use_tpm);
        }
        let dir = Path::new(&parent_dir).join(name);
        let existed = dir.exists();
        if existed && fs::read_dir(&dir)?.next().is_some() {
            return Err(BridgeError::new(
                ErrorKind::AlreadyExists,
                format!("The folder \"{name}\" already exists and is not empty."),
            ));
        }
        let tpm = if use_tpm { Some(Tpm2::open()?) } else { None };
        fs::create_dir_all(&dir)?;
        let path = dir.to_string_lossy().into_owned();
        match init_vault(storage(&path), password.as_ref(), tpm.as_ref(), tpm_pin.as_ref()) {
            Ok((v, rk)) => Ok(Self::wrap(path, v, Some(&rk))),
            Err(e) => {
                // Remove the half-created vault again: nobody has seen its 24 words.
                if existed {
                    for n in ["vault.json", "vault.json.bak", "index", "blobs"] {
                        let p = dir.join(n);
                        let _ = fs::remove_file(&p);
                        let _ = fs::remove_dir_all(&p);
                    }
                } else {
                    let _ = fs::remove_dir_all(&dir);
                }
                Err(e.into())
            }
        }
    }

    /// Like [`OpenVault::create`], but in a folder on a USB drive or SD card (Android).
    #[cfg(target_os = "android")]
    fn create_document(
        parent: &str,
        name: &str,
        password: Option<&Zeroizing<String>>,
        tpm_pin: Option<&Zeroizing<String>>,
        use_tpm: bool,
    ) -> Res<OpenVault> {
        use crate::saf;
        let loc = saf::child(parent, name)?;
        let existed = saf::exists(&loc, "")?;
        if existed && !saf::list(&loc, "")?.is_empty() {
            return Err(BridgeError::new(
                ErrorKind::AlreadyExists,
                format!("The folder \"{name}\" already exists and is not empty."),
            ));
        }
        let tpm = if use_tpm { Some(Tpm2::open()?) } else { None };
        saf::mkdir(parent, name)?;
        match init_vault(storage(&loc), password, tpm.as_ref(), tpm_pin) {
            Ok((v, rk)) => Ok(Self::wrap(loc, v, Some(&rk))),
            Err(e) => {
                // Remove the half-created vault again: nobody has seen its 24 words.
                if existed {
                    for n in ["vault.json", "vault.json.bak", "index", "blobs"] {
                        let _ = saf::remove_all(&loc, n);
                    }
                } else {
                    let _ = saf::remove_all(parent, name);
                }
                Err(e.into())
            }
        }
    }

    pub fn unlock_password(path: String, password: String) -> Res<OpenVault> {
        let pw = Zeroizing::new(password);
        let v = Vault::unlock(storage(&path), Unlock::Passphrase(pw.as_bytes()))?;
        Ok(Self::wrap(path, v, None))
    }

    pub fn unlock_recovery(path: String, words: String) -> Res<OpenVault> {
        let words = Zeroizing::new(words);
        let rk = RecoveryKey::parse(&words)?;
        let v = Vault::unlock(storage(&path), Unlock::Recovery(&rk))?;
        Ok(Self::wrap(path, v, None))
    }

    pub fn unlock_tpm(path: String, pin: Option<String>) -> Res<OpenVault> {
        let pin = pin.map(Zeroizing::new);
        let tpm = Tpm2::open()?;
        let v = Vault::unlock(storage(&path), Unlock::Hardware { sealer: &tpm, pin: pin.as_ref().map(|p| p.as_bytes()) })?;
        Ok(Self::wrap(path, v, None))
    }

    #[frb(sync)]
    pub fn path(&self) -> String {
        self.path.clone()
    }

    /// The 24 words of a newly created vault or key. Can only be fetched once.
    #[frb(sync)]
    pub fn take_recovery_words(&self) -> Vec<String> {
        self.recovery_words.lock().ok().and_then(|mut g| g.take()).unwrap_or_default()
    }

    pub fn info(&self) -> Res<VaultInfo> {
        let header = self.with(|v| Ok(v.header().clone()))?;
        Ok(vault_info(&self.path, &header))
    }

    pub fn list(&self, dir: String) -> Res<Vec<FileEntry>> {
        self.with(|v| {
            Ok(v.list(&dir)?
                .into_iter()
                .map(|e| FileEntry { name: e.name, path: e.path, is_dir: e.is_dir, size: e.size as i64, mtime: e.mtime as i64 })
                .collect())
        })
    }

    /// Copies files/folders from the computer, encrypted, into the folder `dest_dir` in the vault.
    pub fn import_paths(&self, sources: Vec<String>, dest_dir: String) -> Res<TransferResult> {
        let sources: Vec<PathBuf> = sources.into_iter().map(PathBuf::from).collect();
        let r = self.with(|v| transfer::import(v, &sources, &dest_dir, |_, _| {}))?;
        Ok(TransferResult { files: r.files as i64, bytes: r.bytes as i64, errors: r.errors })
    }

    /// Decrypts a file or folder to `target_dir/<name>`.
    pub fn export_to(&self, path: String, target_dir: String, overwrite: bool) -> Res<TransferResult> {
        let root_name = location_name(&self.path);
        let r = self.with(|v| transfer::export_into(v, &path, Path::new(&target_dir), &root_name, overwrite, |_, _| {}))?;
        Ok(TransferResult { files: r.files as i64, bytes: r.bytes as i64, errors: r.errors })
    }

    /// Decrypts a file for viewing into a private working folder (on Linux in the RAM file
    /// system `$XDG_RUNTIME_DIR`). Deleted when the vault is locked. Returns the path.
    pub fn open_temp(&self, path: String) -> Res<String> {
        let dir = {
            let mut g = self.temp_dir.lock().map_err(|_| BridgeError::new(ErrorKind::Other, "internal error"))?;
            if g.is_none() {
                let rnd: [u8; 8] = mavinator_core::crypto::random().map_err(BridgeError::from)?;
                let hex: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
                let d = temp_base().join(format!("mavinator-{}-{hex}", std::process::id()));
                fs::create_dir_all(&d)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
                }
                *g = Some(d);
            }
            g.clone().expect("set above")
        };
        // One subfolder per file, so that files with the same name do not overwrite each other.
        let sub: [u8; 4] = mavinator_core::crypto::random().map_err(BridgeError::from)?;
        let sub = dir.join(sub.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let target = transfer::local_target(&sub, path.rsplit('/').next().unwrap_or(&path))?;
        fs::create_dir_all(&sub)?;
        self.with(|v| transfer::export_file(v, &path, &target, true))?;
        Ok(target.to_string_lossy().into_owned())
    }

    pub fn create_folder(&self, path: String) -> Res<()> {
        self.with(|v| {
            if v.stat(&path)?.is_some() {
                return Err(CoreError::Exists(path.clone()));
            }
            v.mkdir(&path)?;
            v.commit()
        })
    }

    pub fn rename(&self, from: String, to: String) -> Res<()> {
        self.with(|v| {
            v.rename(&from, &to)?;
            v.commit()
        })
    }

    /// Deletes a file or folder (with its contents).
    pub fn delete(&self, path: String) -> Res<i64> {
        self.with(|v| {
            let n = v.remove(&path, true)?;
            v.commit()?;
            Ok(n as i64)
        })
    }

    pub fn add_password(&self, password: String) -> Res<()> {
        let pw = Zeroizing::new(password);
        self.with(|v| v.add_passphrase_slot(pw.as_bytes(), "Password", Argon2Params::DEFAULT).map(|_| ()))
    }

    pub fn add_tpm(&self, pin: Option<String>) -> Res<()> {
        let pin = pin.map(Zeroizing::new);
        let tpm = Tpm2::open()?;
        self.with(|v| v.add_hardware_slot(&tpm, pin.as_ref().map(|p| p.as_bytes()), &hostname()).map(|_| ()))
    }

    /// Creates an additional recovery key and returns its 24 words.
    pub fn new_recovery_key(&self) -> Res<Vec<String>> {
        self.with(|v| {
            let (_, rk) = v.add_recovery_slot("Recovery key")?;
            Ok(rk.words().to_vec())
        })
    }

    pub fn remove_slot(&self, id: String) -> Res<()> {
        self.with(|v| v.remove_slot(&id))
    }

    pub fn verify(&self) -> Res<VerifyResult> {
        self.with(|v| {
            let r = v.verify(|_| {})?;
            Ok(VerifyResult {
                files_ok: r.files_ok as i64,
                damaged: r.damaged.into_iter().map(|(p, e)| format!("{p}: {e}")).collect(),
                orphans: r.orphan_blobs.len() as i64,
                skipped_index_generations: r.skipped_index_generations.len() as i64,
            })
        })
    }

    /// Deletes orphaned data blocks. Returns how many.
    pub fn clean_up(&self) -> Res<i64> {
        self.with(|v| v.collect_garbage().map(|n| n as i64))
    }

    /// Mounts the vault as the drive `base_dir/name` (on Linux it then shows up in the file
    /// manager). Returns the folder. If it is already mounted, it stays mounted.
    pub fn mount_drive(&self, base_dir: String, name: String) -> Res<String> {
        let mut d = self.drive.lock().map_err(|_| BridgeError::new(ErrorKind::Other, "internal error"))?;
        if let Some(drive) = d.as_ref() {
            if drive.is_mounted() {
                return Ok(drive.mountpoint().to_string_lossy().into_owned());
            }
        }
        if let Some(old) = d.take() {
            let _ = old.unmount();
        }
        drop(self.guard()?); // only check that it is still unlocked
        let drive = Drive::mount(self.inner.clone(), Path::new(&self.path), Path::new(&base_dir), &name)
            .map_err(|e| BridgeError::new(ErrorKind::Io, format!("Could not mount the drive: {e}")))?;
        let path = drive.mountpoint().to_string_lossy().into_owned();
        *d = Some(drive);
        Ok(path)
    }

    pub fn unmount_drive(&self) -> Res<()> {
        let drive = self.drive.lock().ok().and_then(|mut d| d.take());
        if let Some(drive) = drive {
            drive.unmount()?;
        }
        Ok(())
    }

    /// `None` if never mounted.
    pub fn drive_status(&self) -> Option<DriveStatus> {
        let d = self.drive.lock().ok()?;
        let drive = d.as_ref()?;
        Some(DriveStatus {
            mounted: drive.is_mounted(),
            path: drive.mountpoint().to_string_lossy().into_owned(),
            changes: drive.changes() as i64,
            idle_seconds: drive.last_activity().elapsed().as_secs() as i64,
            open_files: drive.open_files() as i64,
        })
    }

    /// Unmounts the drive, forgets the key and deletes decrypted working copies.
    pub fn lock(&self) {
        let drive = self.drive.lock().ok().and_then(|mut d| d.take());
        if let Some(drive) = drive {
            let _ = drive.unmount();
        }
        if let Ok(mut g) = self.inner.lock() {
            *g = None;
        }
        if let Ok(mut t) = self.temp_dir.lock() {
            if let Some(d) = t.take() {
                let _ = fs::remove_dir_all(d);
            }
        }
    }

    #[frb(sync)]
    pub fn is_locked(&self) -> bool {
        self.inner.lock().map(|g| g.is_none()).unwrap_or(true)
    }
}

impl Drop for OpenVault {
    fn drop(&mut self) {
        self.lock();
    }
}
