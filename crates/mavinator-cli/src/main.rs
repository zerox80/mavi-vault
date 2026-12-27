//! `mavinator` – command line for encrypted vaults.

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};
use mavinator_core::{
    Argon2Params, Entry, Error, FsStorage, Header, RecoveryKey, SealError, Sealer, SlotKind, Storage, Unlock, Vault,
};
use mavinator_core::transfer;
use mavinator_tpm::{BACKEND as TPM, Tpm2};
use zeroize::Zeroizing;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Minimum lengths. The password also protects backups against offline attacks; the PIN is
/// protected by the TPM against guessing and may therefore be shorter (see [`warn_weak_tpm`]).
const MIN_PASSWORD: usize = 10;
const MIN_PIN: usize = 6;

#[derive(Parser)]
#[command(name = "mavinator", version, about = "Encrypted vault – command line")]
struct Cli {
    /// Unlock method. "auto": TPM if this device has a TPM slot, otherwise password, otherwise recovery key.
    #[arg(long, global = true, value_enum, default_value_t = Method::Auto)]
    unlock: Method,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Method {
    Auto,
    Tpm,
    Recovery,
    #[value(alias = "passphrase")]
    Password,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a new vault: password + recovery key, optionally TPM
    Init {
        /// Folder for the vault (empty or not existing yet), e.g. on the external SSD
        dir: PathBuf,
        /// Also make the vault unlockable with this device's TPM (with PIN)
        #[arg(long)]
        tpm: bool,
        /// TPM slot without PIN (less secure: anyone with access to your user account can open it)
        #[arg(long, requires = "tpm")]
        no_pin: bool,
        /// Do not create a password (only TPM and/or recovery key)
        #[arg(long)]
        no_password: bool,
    },
    /// List contents
    Ls {
        dir: PathBuf,
        #[arg(default_value = "")]
        path: String,
        /// Also list all subfolders
        #[arg(short, long)]
        recursive: bool,
    },
    /// Copy files or folders into the vault, encrypted
    Add {
        dir: PathBuf,
        #[arg(required = true)]
        sources: Vec<PathBuf>,
        /// Target folder in the vault
        #[arg(long, default_value = "")]
        to: String,
    },
    /// Copy a file or folder out of the vault, decrypted
    Get {
        dir: PathBuf,
        path: String,
        out: PathBuf,
        /// Overwrite existing files
        #[arg(long)]
        force: bool,
    },
    /// Create a folder in the vault
    Mkdir { dir: PathBuf, path: String },
    /// Move or rename within the vault
    Mv { dir: PathBuf, from: String, to: String },
    /// Delete from the vault
    Rm {
        dir: PathBuf,
        path: String,
        #[arg(short, long)]
        recursive: bool,
    },
    /// Show key slots
    Slots { dir: PathBuf },
    /// Manage key slots
    #[command(subcommand)]
    Slot(SlotCmd),
    /// Mount the vault as a drive (until Ctrl+C): just copy files into it in the file manager
    Mount {
        dir: PathBuf,
        /// Folder in which the drive appears
        #[arg(long, default_value = "~/Vaults")]
        into: String,
        /// Name of the drive (default: name of the vault folder)
        #[arg(long)]
        name: Option<String>,
    },
    /// Test-decrypt all files and check them for damage
    Verify {
        dir: PathBuf,
        /// Delete orphaned data blocks
        #[arg(long)]
        gc: bool,
    },
}

#[derive(Subcommand)]
enum SlotCmd {
    /// Add this device via TPM (e.g. after a recovery)
    AddTpm {
        dir: PathBuf,
        #[arg(long)]
        no_pin: bool,
        #[arg(long)]
        label: Option<String>,
    },
    /// Add a password (multiple passwords are possible)
    #[command(alias = "add-passphrase")]
    AddPassword {
        dir: PathBuf,
        #[arg(long, default_value = "Password")]
        label: String,
    },
    /// Generate a new recovery key
    AddRecovery { dir: PathBuf },
    /// Remove a slot
    Remove { dir: PathBuf, id: String },
}

// ---- Input ------------------------------------------------------------------------------------

/// Reads a secret from the terminal without echoing it, or line by line from stdin (for scripts).
fn read_secret(prompt: &str) -> Res<Zeroizing<String>> {
    if io::stdin().is_terminal() {
        return Ok(Zeroizing::new(rpassword::prompt_password(prompt)?));
    }
    eprint!("{prompt}");
    let mut line = Zeroizing::new(String::new());
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Err("end of input".into());
    }
    eprintln!();
    let trimmed = line.trim_end_matches(['\r', '\n']).to_owned();
    Ok(Zeroizing::new(trimmed))
}

/// `what` e.g. "password" or "TPM PIN"; `new_label` e.g. "New password".
fn new_secret(new_label: &str, what: &str, min_len: usize) -> Res<Zeroizing<String>> {
    loop {
        let a = read_secret(&format!("{new_label} (at least {min_len} characters): "))?;
        if a.chars().count() < min_len {
            eprintln!("Too short.");
            if !io::stdin().is_terminal() {
                return Err(format!("{what} too short").into());
            }
            continue;
        }
        let b = read_secret(&format!("Repeat {what}: "))?;
        if *a == *b {
            return Ok(a);
        }
        eprintln!("Does not match.");
        if !io::stdin().is_terminal() {
            return Err(format!("{what} does not match").into());
        }
    }
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "Device".into())
}

// ---- Output -----------------------------------------------------------------------------------

fn print_recovery_key(rk: &RecoveryKey) {
    let words = rk.words();
    println!();
    println!("═══════════════════════ RECOVERY KEY ════════════════════════");
    for row in 0..6 {
        let line: Vec<String> = (0..4).map(|col| {
            let i = col * 6 + row;
            format!("{:>2}. {:<10}", i + 1, words[i])
        }).collect();
        println!("  {}", line.join("  "));
    }
    println!("═════════════════════════════════════════════════════════════");
    println!("Write these 24 words down on paper and keep them safe.");
    println!("Only with them can you get back to your data after a reset");
    println!("or on a new device. They will never be shown again.");
    println!();
}

fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

/// UTC time "YYYY-MM-DD HH:MM" without an external dependency.
fn format_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant, civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

// ---- Unlocking --------------------------------------------------------------------------------

fn storage_for(dir: &Path) -> Arc<dyn Storage> {
    Arc::new(FsStorage::new(dir))
}

fn tpm_slots(header: &Header) -> Vec<(bool, &[u8])> {
    header
        .slots
        .iter()
        .filter_map(|s| match &s.kind {
            SlotKind::Hardware { backend, pin, sealed } if backend == TPM => Some((*pin, sealed.as_slice())),
            _ => None,
        })
        .collect()
}

/// Tries this device's TPM slots. `Ok(None)`: this device has no slot.
fn unlock_tpm(storage: &Arc<dyn Storage>, header: &Header) -> Res<Option<Vault>> {
    let slots = tpm_slots(header);
    if slots.is_empty() {
        return Ok(None);
    }
    let tpm = Tpm2::open()?;
    let own: Vec<bool> = slots.iter().filter(|(_, s)| tpm.is_own(s).unwrap_or(true)).map(|(pin, _)| *pin).collect();
    if own.is_empty() {
        return Ok(None);
    }
    if own.contains(&false) {
        match Vault::unlock(storage.clone(), Unlock::Hardware { sealer: &tpm, pin: None }) {
            Ok(v) => return Ok(Some(v)),
            Err(Error::NoMatchingSlot) => {}
            Err(e) => return Err(e.into()),
        }
    }
    if own.contains(&true) {
        let pin = read_secret("TPM PIN: ")?;
        return Ok(Some(Vault::unlock(storage.clone(), Unlock::Hardware { sealer: &tpm, pin: Some(pin.as_bytes()) })?));
    }
    Ok(None)
}

fn unlock_recovery(storage: &Arc<dyn Storage>) -> Res<Vault> {
    let words = read_secret("Recovery key (24 words): ")?;
    let rk = RecoveryKey::parse(&words)?;
    Ok(Vault::unlock(storage.clone(), Unlock::Recovery(&rk))?)
}

fn unlock_password(storage: &Arc<dyn Storage>) -> Res<Vault> {
    let pass = read_secret("Password: ")?;
    Ok(Vault::unlock(storage.clone(), Unlock::Passphrase(pass.as_bytes()))?)
}

fn open(dir: &Path, method: Method) -> Res<Vault> {
    let storage = storage_for(dir);
    let header = Vault::read_header(&*storage)?;
    let has_pass = header.slots.iter().any(|s| matches!(s.kind, SlotKind::Passphrase { .. }));
    match method {
        Method::Tpm => unlock_tpm(&storage, &header)?.ok_or_else(|| "This device has no TPM slot in this vault.".into()),
        Method::Recovery => unlock_recovery(&storage),
        Method::Password => unlock_password(&storage),
        Method::Auto => {
            if !tpm_slots(&header).is_empty() && Tpm2::is_present() {
                match unlock_tpm(&storage, &header) {
                    Ok(Some(v)) => return Ok(v),
                    Ok(None) => {}
                    // TPM currently not usable (e.g. missing permissions): fall back to the password.
                    Err(e) if matches!(e.downcast_ref::<SealError>(), Some(SealError::Unavailable(_))) => {
                        eprintln!("TPM not usable ({e}) – continuing with password/recovery key.");
                    }
                    Err(e) => return Err(e),
                }
            }
            if has_pass { unlock_password(&storage) } else { unlock_recovery(&storage) }
        }
    }
}

// ---- Commands ---------------------------------------------------------------------------------

/// Says so if the TPM does not limit guessing of the PIN. Call before the PIN is entered, so
/// that a longer one can still be chosen.
fn warn_weak_tpm(tpm: &Tpm2) {
    if let Some(w) = tpm.pin_warning() {
        eprintln!("Warning: {w}");
    }
}

fn cmd_init(dir: &Path, tpm: bool, no_pin: bool, no_password: bool) -> Res<()> {
    if dir.exists() && fs::read_dir(dir)?.next().is_some() {
        return Err(format!("{} is not empty", dir.display()).into());
    }
    if tpm {
        // Fail early, before anything is created.
        let t = Tpm2::open()?;
        if !no_pin {
            warn_weak_tpm(&t);
        }
    }
    // All input first, then create: a typo does not leave a half-created vault behind.
    let password = if no_password { None } else { Some(new_secret("New password", "password", MIN_PASSWORD)?) };
    let pin = if tpm && !no_pin { Some(new_secret("New TPM PIN", "TPM PIN", MIN_PIN)?) } else { None };

    fs::create_dir_all(dir)?;
    let (mut v, rk) = Vault::create(storage_for(dir))?;
    if let Some(pw) = &password {
        eprintln!("Deriving key from the password (Argon2id, 256 MiB) …");
        v.add_passphrase_slot(pw.as_bytes(), "Password", Argon2Params::DEFAULT)?;
    }
    if tpm {
        let t = Tpm2::open()?;
        v.add_hardware_slot(&t, pin.as_ref().map(|p| p.as_bytes()), &hostname())?;
    }
    print_recovery_key(&rk);
    drop(rk);
    let mut how = Vec::new();
    if password.is_some() {
        how.push("password".to_owned());
    }
    if tpm {
        how.push(format!("TPM of \"{}\"{}", hostname(), if no_pin { " (without PIN)" } else { " + PIN" }));
    }
    how.push("recovery key".into());
    println!("Vault created: {}", dir.display());
    println!("Unlock with: {}", how.join(", "));
    Ok(())
}

fn add_tpm_slot(v: &mut Vault, no_pin: bool, label: Option<String>) -> Res<()> {
    let tpm = Tpm2::open()?;
    if !no_pin {
        warn_weak_tpm(&tpm);
    }
    let pin = if no_pin { None } else { Some(new_secret("New TPM PIN", "TPM PIN", MIN_PIN)?) };
    let label = label.unwrap_or_else(hostname);
    let id = v.add_hardware_slot(&tpm, pin.as_ref().map(|p| p.as_bytes()), &label)?;
    println!("TPM slot {id} for \"{label}\" created{}.", if no_pin { " (without PIN)" } else { "" });
    Ok(())
}

fn add_password(v: &mut Vault, label: &str) -> Res<()> {
    let pass = new_secret("New password", "password", MIN_PASSWORD)?;
    eprintln!("Deriving key (Argon2id, 256 MiB) …");
    let id = v.add_passphrase_slot(pass.as_bytes(), label, Argon2Params::DEFAULT)?;
    println!("Password slot {id} created.");
    Ok(())
}

/// Text from a vault for display. It can come from someone else, so control characters (which can
/// make a terminal hide or fake output) and those that reverse the text direction become visible.
fn shown(s: &str) -> String {
    let misleading = |c: char| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.replace(misleading, "\u{fffd}")
}

fn cmd_ls(v: &Vault, path: &str, recursive: bool) -> Res<()> {
    let print = |path: &str, is_dir: bool, size: u64, mtime: u64| {
        let size = if is_dir { "-".to_owned() } else { human_size(size) };
        println!("{:>10}  {}  {}{}", size, format_time(mtime), shown(path), if is_dir { "/" } else { "" });
    };
    if recursive {
        let base = path.trim_matches('/');
        for (p, e) in v.walk() {
            if base.is_empty() || p == base || p.starts_with(&format!("{base}/")) {
                match e {
                    Entry::Dir { mtime } => print(p, true, 0, *mtime),
                    Entry::File { size, mtime, .. } => print(p, false, *size, *mtime),
                }
            }
        }
    } else {
        for e in v.list(path)? {
            print(&e.name, e.is_dir, e.size, e.mtime);
        }
    }
    Ok(())
}

fn report(r: &transfer::TransferReport, verb: &str) -> Res<()> {
    for s in &r.skipped {
        eprintln!("skipped (symlink/special file): {}", shown(s));
    }
    for e in &r.errors {
        eprintln!("Error: {}", shown(e));
    }
    println!("{} file(s), {} {verb}.", r.files, human_size(r.bytes));
    if r.errors.is_empty() { Ok(()) } else { Err(format!("{} problem(s)", r.errors.len()).into()) }
}

fn cmd_add(v: &mut Vault, sources: &[PathBuf], to: &str) -> Res<()> {
    let r = transfer::import(v, sources, to, |p, n| println!("+ {}  ({})", shown(p), human_size(n)))?;
    report(&r, "encrypted")
}

fn cmd_get(v: &Vault, path: &str, out: &Path, force: bool) -> Res<()> {
    let progress = |p: &str, n: u64| println!("- {}  ({})", shown(p), human_size(n));
    let path = path.trim_matches('/');
    let r = if out.is_dir() {
        transfer::export_into(v, path, out, "vault", force, progress)?
    } else {
        // Target name given: a file goes straight there, a folder is created as `out`.
        match v.stat(path)? {
            Some(Entry::File { .. }) => {
                let n = transfer::export_file(v, path, out, force)?;
                progress(path, n);
                transfer::TransferReport { files: 1, bytes: n, ..Default::default() }
            }
            Some(Entry::Dir { .. }) => {
                fs::create_dir_all(out)?;
                // Export the folder's contents into `out`.
                let mut total = transfer::TransferReport::default();
                for e in v.list(path)? {
                    let r = transfer::export_into(v, &e.path, out, "vault", force, progress)?;
                    total.files += r.files;
                    total.bytes += r.bytes;
                    total.errors.extend(r.errors);
                }
                total
            }
            None => return Err(format!("{path}: not in the vault").into()),
        }
    };
    report(&r, "decrypted")
}

fn cmd_slots(dir: &Path) -> Res<()> {
    let header = Vault::read_header(&*storage_for(dir))?;
    let tpm = if Tpm2::is_present() { Tpm2::open().ok() } else { None };
    let mut own_pin = false;
    println!("Vault {}  (created {} UTC)", shown(&header.vault_id), format_time(header.created));
    for s in &header.slots {
        let detail = match &s.kind {
            SlotKind::Recovery { .. } => "Recovery key (24 words)".to_owned(),
            SlotKind::Passphrase { argon2, .. } => format!("Password (Argon2id, {} MiB)", argon2.m_kib / 1024),
            SlotKind::Hardware { backend, pin, sealed } => {
                let own = match (backend.as_str(), &tpm) {
                    (b, Some(t)) if b == TPM => match t.is_own(sealed) {
                        Some(true) => {
                            own_pin |= *pin;
                            ", this device"
                        }
                        Some(false) => ", other device",
                        None => "",
                    },
                    _ => "",
                };
                format!("Hardware {backend}{}{own}", if *pin { " + PIN" } else { " without PIN" })
            }
        };
        let line = format!("  {}  {:<28} {}  [{}]", s.id, detail, format_time(s.created), s.label);
        println!("{}", shown(&line));
    }
    if let (true, Some(t)) = (own_pin, &tpm) {
        warn_weak_tpm(t);
    }
    Ok(())
}

fn cmd_verify(v: &mut Vault, gc: bool) -> Res<()> {
    let r = v.verify(|p| eprint!("\rchecking {:<60.60}", shown(p)))?;
    eprint!("\r{:<70}\r", "");
    println!("{} file(s) OK.", r.files_ok);
    if !r.skipped_index_generations.is_empty() {
        println!("Note: {} newer index version(s) were unreadable (e.g. an interrupted save); the last readable one was used.", r.skipped_index_generations.len());
    }
    for (p, e) in &r.damaged {
        println!("DAMAGED: {}", shown(&format!("{p}: {e}")));
    }
    if !r.orphan_blobs.is_empty() {
        if gc {
            let n = v.collect_garbage()?;
            println!("{n} orphaned data block(s) deleted.");
        } else {
            println!("{} orphaned data block(s) (delete with --gc).", r.orphan_blobs.len());
        }
    }
    if r.damaged.is_empty() { Ok(()) } else { Err(format!("{} damaged file(s)", r.damaged.len()).into()) }
}

fn cmd_mount(dir: &Path, vault: Vault, into: &str, name: Option<String>) -> Res<()> {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    let base = match into.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?).join(rest),
        None => PathBuf::from(into),
    };
    let root = std::fs::canonicalize(dir)?;
    let name = name.unwrap_or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Vault".into()));
    let shared: mavinator_mount::SharedVault = Arc::new(Mutex::new(Some(vault)));
    let drive = mavinator_mount::Drive::mount(shared.clone(), &root, &base, &name)?;
    println!("Mounted at {}", drive.mountpoint().display());
    println!("Everything you put there is encrypted. Ctrl+C locks the vault again.");
    let (tx, rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })?;
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if !drive.is_mounted() => {
                println!("The drive was unmounted.");
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    println!("Locking …");
    let r = drive.unmount();
    shared.lock().map_err(|_| "internal error")?.take();
    r?;
    println!("Locked.");
    Ok(())
}

fn run(cli: Cli) -> Res<()> {
    let m = cli.unlock;
    match cli.cmd {
        Cmd::Init { dir, tpm, no_pin, no_password } => cmd_init(&dir, tpm, no_pin, no_password),
        Cmd::Ls { dir, path, recursive } => cmd_ls(&open(&dir, m)?, &path, recursive),
        Cmd::Add { dir, sources, to } => cmd_add(&mut open(&dir, m)?, &sources, &to),
        Cmd::Get { dir, path, out, force } => cmd_get(&open(&dir, m)?, &path, &out, force),
        Cmd::Mkdir { dir, path } => {
            let mut v = open(&dir, m)?;
            v.mkdir(&path)?;
            Ok(v.commit()?)
        }
        Cmd::Mv { dir, from, to } => {
            let mut v = open(&dir, m)?;
            v.rename(&from, &to)?;
            Ok(v.commit()?)
        }
        Cmd::Rm { dir, path, recursive } => {
            let mut v = open(&dir, m)?;
            let n = v.remove(&path, recursive)?;
            v.commit()?;
            println!("{n} item(s) deleted.");
            Ok(())
        }
        Cmd::Slots { dir } => cmd_slots(&dir),
        Cmd::Slot(SlotCmd::AddTpm { dir, no_pin, label }) => add_tpm_slot(&mut open(&dir, m)?, no_pin, label),
        Cmd::Slot(SlotCmd::AddPassword { dir, label }) => add_password(&mut open(&dir, m)?, &label),
        Cmd::Slot(SlotCmd::AddRecovery { dir }) => {
            let mut v = open(&dir, m)?;
            let (id, rk) = v.add_recovery_slot("Recovery key")?;
            print_recovery_key(&rk);
            println!("Slot {id} created. Old keys remain valid until you remove them with `slot remove`.");
            Ok(())
        }
        Cmd::Slot(SlotCmd::Remove { dir, id }) => {
            let mut v = open(&dir, m)?;
            v.remove_slot(&id)?;
            println!("Slot {id} removed.");
            println!("Warning: older copies of the vault (backups) still contain the slot.");
            Ok(())
        }
        Cmd::Verify { dir, gc } => cmd_verify(&mut open(&dir, m)?, gc),
        Cmd::Mount { dir, into, name } => cmd_mount(&dir, open(&dir, m)?, &into, name),
    }
}

fn main() -> ExitCode {
    // Otherwise tpm2-tss writes internal warnings (e.g. on a wrong PIN) to stderr.
    if std::env::var_os("TSS2_LOG").is_none() {
        // SAFETY: at program start, before any other threads exist.
        unsafe { std::env::set_var("TSS2_LOG", "all+NONE") };
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = io::stdout().flush();
            eprintln!("Error: {}", shown(&e.to_string()));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_time() {
        assert_eq!(format_time(0), "1970-01-01 00:00");
        assert_eq!(format_time(1_764_723_600), "2025-12-03 01:00");
        assert_eq!(format_time(951_782_400), "2000-02-29 00:00");
    }

    #[test]
    fn formats_size() {
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(1536), "1.5 KiB");
    }

    #[test]
    fn shows_misleading_characters() {
        assert_eq!(shown("a\u{1b}[2Jb\r\n"), "a\u{fffd}[2Jb\u{fffd}\u{fffd}");
        assert_eq!(shown("Invoice\u{202e}fdp.exe"), "Invoice\u{fffd}fdp.exe");
        assert_eq!(shown("Übersicht – 2026 (שלום) 📄.pdf"), "Übersicht – 2026 (שלום) 📄.pdf");
    }
}
