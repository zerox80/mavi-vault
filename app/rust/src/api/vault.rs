//! Schnittstelle der Flutter-App zum Tresor-Kern. Alles hier wird von flutter_rust_bridge nach
//! Dart übersetzt (`lib/src/rust/api/vault.dart`). Aufrufe laufen in einem Rust-Threadpool, die
//! Oberfläche bleibt also auch bei Argon2 oder großen Dateien flüssig.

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

/// Basisordner für entschlüsselte Arbeitskopien (unter Linux im RAM).
fn temp_base() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Löscht Arbeitsordner von App-Läufen, die nicht mehr existieren (Absturz, Kill), damit keine
/// entschlüsselten Kopien liegen bleiben. Ordnername: `mavinator-<pid>-<zufall>`.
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
        // Ohne verlässliche Prüfung lieber nichts löschen.
        true
    }
}

// ---- Typen für Dart ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Passwort oder Wiederherstellungsschlüssel passt nicht.
    WrongKey,
    WrongPin,
    /// Zu viele falsche PINs, das TPM blockiert vorübergehend.
    LockedOut,
    TpmUnavailable,
    InvalidRecoveryKey,
    NotAVault,
    AlreadyExists,
    NotFound,
    Exists,
    NotEmpty,
    /// Der Tresor wurde gesperrt.
    Locked,
    /// Aktion nicht erlaubt (z. B. letzten Notfall-Zugang entfernen).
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
    /// Unix-Sekunden.
    pub created: i64,
    pub needs_pin: bool,
    /// Hardware-Slot dieses Geräts (nur bei TPM feststellbar).
    pub this_device: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpmUnlock {
    /// Kein TPM-Slot für dieses Gerät (oder TPM nicht nutzbar).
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

/// Zustand des Laufwerks eines geöffneten Tresors.
#[derive(Debug, Clone)]
pub struct DriveStatus {
    pub mounted: bool,
    /// Ordner, unter dem die Dateien zu sehen sind.
    pub path: String,
    /// Zählt Änderungen über das Laufwerk (Anzeige neu laden, wenn er sich ändert).
    pub changes: i64,
    /// Sekunden seit dem letzten Zugriff über das Laufwerk.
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

// ---- Hilfsfunktionen --------------------------------------------------------------------------

/// Ist das ein Dokument-Ort (Android: Ordner auf USB-Laufwerk oder SD-Karte) statt eines Pfads?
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

/// Ordnername eines Tresors, auch bei Dokument-Orten (…/document/1A2B-3C4D%3AOrdner%2FTresor).
fn location_name(path: &str) -> String {
    let last = if is_document(path) {
        let id = percent_decode(path.rsplit('/').next().unwrap_or(""));
        let rel = id.split_once(':').map(|(_, r)| r.to_owned()).unwrap_or(id);
        rel.rsplit('/').next().unwrap_or("").to_owned()
    } else {
        Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    };
    if last.is_empty() { "Tresor".into() } else { last }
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

/// Neuen Tresor einrichten: Schlüssel-Slots wie gewünscht.
fn init_vault(
    storage: Arc<dyn Storage>,
    password: Option<&Zeroizing<String>>,
    tpm: Option<&Tpm2>,
    tpm_pin: Option<&Zeroizing<String>>,
) -> Result<(Vault, RecoveryKey), CoreError> {
    let (mut v, rk) = Vault::create(storage)?;
    if let Some(pw) = password {
        v.add_passphrase_slot(pw.as_bytes(), "Passwort", Argon2Params::DEFAULT)?;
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
        .unwrap_or_else(|| "Gerät".into())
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
        return Err(BridgeError::new(ErrorKind::InvalidName, format!("Ungültiger Name: {name:?}")));
    }
    Ok(n)
}

// ---- Funktionen ohne geöffneten Tresor --------------------------------------------------------

pub fn tpm_status() -> TpmStatus {
    if !Tpm2::is_present() {
        return TpmStatus { present: false, usable: false, message: "Kein TPM 2.0 gefunden.".into() };
    }
    match Tpm2::open() {
        Ok(_) => TpmStatus { present: true, usable: true, message: "TPM 2.0 bereit.".into() },
        Err(e) => TpmStatus { present: true, usable: false, message: e.to_string() },
    }
}

/// Kann ein Tresor auf diesem Gerät als Laufwerk eingehängt werden?
pub fn drive_supported() -> bool {
    mavinator_mount::supported()
}

/// Liegt in diesem Ordner ein Tresor?
pub fn is_vault(path: String) -> bool {
    Header::exists(&*storage(&path))
}

/// Liest den unverschlüsselten Kopf: welche Entsperr-Möglichkeiten gibt es auf diesem Gerät?
pub fn inspect_vault(path: String) -> Res<VaultInfo> {
    let header = Vault::read_header(&*storage(&path))?;
    Ok(vault_info(&path, &header))
}

// ---- Geöffneter Tresor ------------------------------------------------------------------------

/// Ein entsperrter Tresor. Hält den Hauptschlüssel im Speicher, bis [`OpenVault::lock`]
/// aufgerufen oder das Objekt freigegeben wird.
#[frb(opaque)]
pub struct OpenVault {
    path: String,
    /// Geteilt mit dem Laufwerk.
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
        let g = self.inner.lock().map_err(|_| BridgeError::new(ErrorKind::Other, "interner Fehler"))?;
        if g.is_none() {
            return Err(BridgeError::new(ErrorKind::Locked, "Der Tresor ist gesperrt."));
        }
        Ok(g)
    }

    fn with<R>(&self, f: impl FnOnce(&mut Vault) -> Result<R, CoreError>) -> Res<R> {
        let mut g = self.guard()?;
        f(g.as_mut().expect("checked in guard")).map_err(Into::into)
    }

    /// Legt `parent_dir/name` als neuen Tresor an. Ohne `password` nur mit TPM bzw.
    /// Wiederherstellungsschlüssel. Die 24 Wörter danach mit [`take_recovery_words`] abholen.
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
                format!("Der Ordner „{name}“ existiert bereits und ist nicht leer."),
            ));
        }
        let tpm = if use_tpm { Some(Tpm2::open()?) } else { None };
        fs::create_dir_all(&dir)?;
        let path = dir.to_string_lossy().into_owned();
        match init_vault(storage(&path), password.as_ref(), tpm.as_ref(), tpm_pin.as_ref()) {
            Ok((v, rk)) => Ok(Self::wrap(path, v, Some(&rk))),
            Err(e) => {
                // Halb angelegten Tresor wieder entfernen: niemand hat seine 24 Wörter gesehen.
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

    /// Wie [`OpenVault::create`], aber in einem Ordner auf USB-Laufwerk oder SD-Karte (Android).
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
                format!("Der Ordner „{name}“ existiert bereits und ist nicht leer."),
            ));
        }
        let tpm = if use_tpm { Some(Tpm2::open()?) } else { None };
        saf::mkdir(parent, name)?;
        match init_vault(storage(&loc), password, tpm.as_ref(), tpm_pin) {
            Ok((v, rk)) => Ok(Self::wrap(loc, v, Some(&rk))),
            Err(e) => {
                // Halb angelegten Tresor wieder entfernen: niemand hat seine 24 Wörter gesehen.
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

    /// Die 24 Wörter eines gerade angelegten Tresors bzw. Schlüssels. Nur einmal abrufbar.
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

    /// Kopiert Dateien/Ordner vom Rechner verschlüsselt in den Tresor-Ordner `dest_dir`.
    pub fn import_paths(&self, sources: Vec<String>, dest_dir: String) -> Res<TransferResult> {
        let sources: Vec<PathBuf> = sources.into_iter().map(PathBuf::from).collect();
        let r = self.with(|v| transfer::import(v, &sources, &dest_dir, |_, _| {}))?;
        Ok(TransferResult { files: r.files as i64, bytes: r.bytes as i64, errors: r.errors })
    }

    /// Entschlüsselt eine Datei oder einen Ordner nach `target_dir/<name>`.
    pub fn export_to(&self, path: String, target_dir: String, overwrite: bool) -> Res<TransferResult> {
        let root_name = location_name(&self.path);
        let r = self.with(|v| transfer::export_into(v, &path, Path::new(&target_dir), &root_name, overwrite, |_, _| {}))?;
        Ok(TransferResult { files: r.files as i64, bytes: r.bytes as i64, errors: r.errors })
    }

    /// Entschlüsselt eine Datei zum Ansehen in einen privaten Arbeitsordner (unter Linux im
    /// RAM-Dateisystem `$XDG_RUNTIME_DIR`). Wird beim Sperren gelöscht. Gibt den Pfad zurück.
    pub fn open_temp(&self, path: String) -> Res<String> {
        let dir = {
            let mut g = self.temp_dir.lock().map_err(|_| BridgeError::new(ErrorKind::Other, "interner Fehler"))?;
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
        // Eigener Unterordner pro Datei, damit gleichnamige Dateien sich nicht überschreiben.
        let sub: [u8; 4] = mavinator_core::crypto::random().map_err(BridgeError::from)?;
        let sub = dir.join(sub.iter().map(|b| format!("{b:02x}")).collect::<String>());
        fs::create_dir_all(&sub)?;
        let name = path.rsplit('/').next().unwrap_or("datei").to_owned();
        let target = sub.join(&name);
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

    /// Löscht Datei oder Ordner (mit Inhalt).
    pub fn delete(&self, path: String) -> Res<i64> {
        self.with(|v| {
            let n = v.remove(&path, true)?;
            v.commit()?;
            Ok(n as i64)
        })
    }

    pub fn add_password(&self, password: String) -> Res<()> {
        let pw = Zeroizing::new(password);
        self.with(|v| v.add_passphrase_slot(pw.as_bytes(), "Passwort", Argon2Params::DEFAULT).map(|_| ()))
    }

    pub fn add_tpm(&self, pin: Option<String>) -> Res<()> {
        let pin = pin.map(Zeroizing::new);
        let tpm = Tpm2::open()?;
        self.with(|v| v.add_hardware_slot(&tpm, pin.as_ref().map(|p| p.as_bytes()), &hostname()).map(|_| ()))
    }

    /// Erzeugt einen zusätzlichen Wiederherstellungsschlüssel und gibt seine 24 Wörter zurück.
    pub fn new_recovery_key(&self) -> Res<Vec<String>> {
        self.with(|v| {
            let (_, rk) = v.add_recovery_slot("Wiederherstellungsschlüssel")?;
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

    /// Löscht verwaiste Datenblöcke. Gibt die Anzahl zurück.
    pub fn clean_up(&self) -> Res<i64> {
        self.with(|v| v.collect_garbage().map(|n| n as i64))
    }

    /// Hängt den Tresor als Laufwerk `base_dir/name` ein (unter Linux sieht man es dann im
    /// Dateimanager). Gibt den Ordner zurück. Ist es schon eingehängt, bleibt es dabei.
    pub fn mount_drive(&self, base_dir: String, name: String) -> Res<String> {
        let mut d = self.drive.lock().map_err(|_| BridgeError::new(ErrorKind::Other, "interner Fehler"))?;
        if let Some(drive) = d.as_ref() {
            if drive.is_mounted() {
                return Ok(drive.mountpoint().to_string_lossy().into_owned());
            }
        }
        if let Some(old) = d.take() {
            let _ = old.unmount();
        }
        drop(self.guard()?); // nur prüfen, ob noch entsperrt
        let drive = Drive::mount(self.inner.clone(), Path::new(&self.path), Path::new(&base_dir), &name)
            .map_err(|e| BridgeError::new(ErrorKind::Io, format!("Laufwerk konnte nicht eingehängt werden: {e}")))?;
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

    /// `None`, wenn nie eingehängt.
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

    /// Hängt das Laufwerk aus, vergisst den Schlüssel und löscht entschlüsselte Arbeitskopien.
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
