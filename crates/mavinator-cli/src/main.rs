//! `mavinator` – Kommandozeile für verschlüsselte Tresore.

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

/// Mindestlängen. Das Passwort schützt auch Backups gegen Offline-Angriffe, die PIN wird vom
/// TPM gegen Durchprobieren geschützt und darf daher kürzer sein.
const MIN_PASSWORD: usize = 10;
const MIN_PIN: usize = 6;

#[derive(Parser)]
#[command(name = "mavinator", version, about = "Verschlüsselter Tresor – Kommandozeile")]
struct Cli {
    /// Entsperr-Methode. "auto": TPM, falls dieses Gerät einen TPM-Slot hat, sonst Passwort, sonst Wiederherstellungsschlüssel.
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
    /// Neuen Tresor anlegen: Passwort + Wiederherstellungsschlüssel, optional TPM
    Init {
        /// Ordner für den Tresor (leer oder nicht vorhanden), z. B. auf der externen SSD
        dir: PathBuf,
        /// Zusätzlich mit dem TPM dieses Geräts entsperrbar machen (mit PIN)
        #[arg(long)]
        tpm: bool,
        /// TPM-Slot ohne PIN (unsicherer: jeder mit Zugriff auf dein Benutzerkonto kann öffnen)
        #[arg(long, requires = "tpm")]
        no_pin: bool,
        /// Kein Passwort anlegen (nur TPM und/oder Wiederherstellungsschlüssel)
        #[arg(long)]
        no_password: bool,
    },
    /// Inhalt auflisten
    Ls {
        dir: PathBuf,
        #[arg(default_value = "")]
        path: String,
        /// Alle Unterordner mit auflisten
        #[arg(short, long)]
        recursive: bool,
    },
    /// Dateien oder Ordner verschlüsselt in den Tresor kopieren
    Add {
        dir: PathBuf,
        #[arg(required = true)]
        sources: Vec<PathBuf>,
        /// Zielordner im Tresor
        #[arg(long, default_value = "")]
        to: String,
    },
    /// Datei oder Ordner entschlüsselt aus dem Tresor kopieren
    Get {
        dir: PathBuf,
        path: String,
        out: PathBuf,
        /// Vorhandene Dateien überschreiben
        #[arg(long)]
        force: bool,
    },
    /// Ordner im Tresor anlegen
    Mkdir { dir: PathBuf, path: String },
    /// Im Tresor verschieben oder umbenennen
    Mv { dir: PathBuf, from: String, to: String },
    /// Im Tresor löschen
    Rm {
        dir: PathBuf,
        path: String,
        #[arg(short, long)]
        recursive: bool,
    },
    /// Schlüssel-Slots anzeigen
    Slots { dir: PathBuf },
    /// Schlüssel-Slots verwalten
    #[command(subcommand)]
    Slot(SlotCmd),
    /// Tresor als Laufwerk einhängen (bis Strg+C): Dateien einfach im Dateimanager hineinkopieren
    Mount {
        dir: PathBuf,
        /// Ordner, in dem das Laufwerk erscheint
        #[arg(long, default_value = "~/Tresore")]
        into: String,
        /// Name des Laufwerks (Standard: Name des Tresor-Ordners)
        #[arg(long)]
        name: Option<String>,
    },
    /// Alle Dateien testweise entschlüsseln und auf Schäden prüfen
    Verify {
        dir: PathBuf,
        /// Verwaiste Datenblöcke löschen
        #[arg(long)]
        gc: bool,
    },
}

#[derive(Subcommand)]
enum SlotCmd {
    /// Dieses Gerät per TPM hinzufügen (z. B. nach einer Wiederherstellung)
    AddTpm {
        dir: PathBuf,
        #[arg(long)]
        no_pin: bool,
        #[arg(long)]
        label: Option<String>,
    },
    /// Passwort hinzufügen (mehrere Passwörter sind möglich)
    #[command(alias = "add-passphrase")]
    AddPassword {
        dir: PathBuf,
        #[arg(long, default_value = "Passwort")]
        label: String,
    },
    /// Neuen Wiederherstellungsschlüssel erzeugen
    AddRecovery { dir: PathBuf },
    /// Slot entfernen
    Remove { dir: PathBuf, id: String },
}

// ---- Eingabe ----------------------------------------------------------------------------------

/// Liest ein Geheimnis verdeckt vom Terminal, oder zeilenweise von stdin (für Skripte).
fn read_secret(prompt: &str) -> Res<Zeroizing<String>> {
    if io::stdin().is_terminal() {
        return Ok(Zeroizing::new(rpassword::prompt_password(prompt)?));
    }
    eprint!("{prompt}");
    let mut line = Zeroizing::new(String::new());
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Err("Eingabe beendet".into());
    }
    eprintln!();
    let trimmed = line.trim_end_matches(['\r', '\n']).to_owned();
    Ok(Zeroizing::new(trimmed))
}

/// `what` z. B. "Passwort" oder "TPM-PIN"; `new_label` z. B. "Neues Passwort".
fn new_secret(new_label: &str, what: &str, min_len: usize) -> Res<Zeroizing<String>> {
    loop {
        let a = read_secret(&format!("{new_label} (mind. {min_len} Zeichen): "))?;
        if a.chars().count() < min_len {
            eprintln!("Zu kurz.");
            if !io::stdin().is_terminal() {
                return Err(format!("{what} zu kurz").into());
            }
            continue;
        }
        let b = read_secret(&format!("{what} wiederholen: "))?;
        if *a == *b {
            return Ok(a);
        }
        eprintln!("Stimmt nicht überein.");
        if !io::stdin().is_terminal() {
            return Err(format!("{what} stimmt nicht überein").into());
        }
    }
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "Gerät".into())
}

// ---- Ausgabe ----------------------------------------------------------------------------------

fn print_recovery_key(rk: &RecoveryKey) {
    let words = rk.words();
    println!();
    println!("════════════════ WIEDERHERSTELLUNGSSCHLÜSSEL ════════════════");
    for row in 0..6 {
        let line: Vec<String> = (0..4).map(|col| {
            let i = col * 6 + row;
            format!("{:>2}. {:<10}", i + 1, words[i])
        }).collect();
        println!("  {}", line.join("  "));
    }
    println!("═════════════════════════════════════════════════════════════");
    println!("Schreib diese 24 Wörter auf Papier und bewahre sie sicher auf.");
    println!("Nur damit kommst du nach einem Reset oder auf einem neuen Gerät");
    println!("wieder an deine Daten. Er wird nie wieder angezeigt.");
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

/// UTC-Zeit "JJJJ-MM-TT HH:MM" ohne externe Abhängigkeit.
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

// ---- Entsperren -------------------------------------------------------------------------------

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

/// Versucht die TPM-Slots dieses Geräts. `Ok(None)`: dieses Gerät hat keinen Slot.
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
        let pin = read_secret("TPM-PIN: ")?;
        return Ok(Some(Vault::unlock(storage.clone(), Unlock::Hardware { sealer: &tpm, pin: Some(pin.as_bytes()) })?));
    }
    Ok(None)
}

fn unlock_recovery(storage: &Arc<dyn Storage>) -> Res<Vault> {
    let words = read_secret("Wiederherstellungsschlüssel (24 Wörter): ")?;
    let rk = RecoveryKey::parse(&words)?;
    Ok(Vault::unlock(storage.clone(), Unlock::Recovery(&rk))?)
}

fn unlock_password(storage: &Arc<dyn Storage>) -> Res<Vault> {
    let pass = read_secret("Passwort: ")?;
    Ok(Vault::unlock(storage.clone(), Unlock::Passphrase(pass.as_bytes()))?)
}

fn open(dir: &Path, method: Method) -> Res<Vault> {
    let storage = storage_for(dir);
    let header = Vault::read_header(&*storage)?;
    let has_pass = header.slots.iter().any(|s| matches!(s.kind, SlotKind::Passphrase { .. }));
    match method {
        Method::Tpm => unlock_tpm(&storage, &header)?.ok_or_else(|| "Dieses Gerät hat keinen TPM-Slot in diesem Tresor.".into()),
        Method::Recovery => unlock_recovery(&storage),
        Method::Password => unlock_password(&storage),
        Method::Auto => {
            if !tpm_slots(&header).is_empty() && Tpm2::is_present() {
                match unlock_tpm(&storage, &header) {
                    Ok(Some(v)) => return Ok(v),
                    Ok(None) => {}
                    // TPM gerade nicht nutzbar (z. B. fehlende Rechte): auf Passwort ausweichen.
                    Err(e) if matches!(e.downcast_ref::<SealError>(), Some(SealError::Unavailable(_))) => {
                        eprintln!("TPM nicht nutzbar ({e}) – weiter mit Passwort/Wiederherstellungsschlüssel.");
                    }
                    Err(e) => return Err(e),
                }
            }
            if has_pass { unlock_password(&storage) } else { unlock_recovery(&storage) }
        }
    }
}

// ---- Befehle ----------------------------------------------------------------------------------

fn cmd_init(dir: &Path, tpm: bool, no_pin: bool, no_password: bool) -> Res<()> {
    if dir.exists() && fs::read_dir(dir)?.next().is_some() {
        return Err(format!("{} ist nicht leer", dir.display()).into());
    }
    if tpm {
        // Früh scheitern, bevor irgendetwas angelegt wird.
        Tpm2::open()?;
    }
    // Erst alle Eingaben, dann anlegen: ein Tippfehler hinterlässt keinen halben Tresor.
    let password = if no_password { None } else { Some(new_secret("Neues Passwort", "Passwort", MIN_PASSWORD)?) };
    let pin = if tpm && !no_pin { Some(new_secret("Neue TPM-PIN", "TPM-PIN", MIN_PIN)?) } else { None };

    fs::create_dir_all(dir)?;
    let (mut v, rk) = Vault::create(storage_for(dir))?;
    if let Some(pw) = &password {
        eprintln!("Leite Schlüssel aus dem Passwort ab (Argon2id, 256 MiB) …");
        v.add_passphrase_slot(pw.as_bytes(), "Passwort", Argon2Params::DEFAULT)?;
    }
    if tpm {
        let t = Tpm2::open()?;
        v.add_hardware_slot(&t, pin.as_ref().map(|p| p.as_bytes()), &hostname())?;
    }
    print_recovery_key(&rk);
    drop(rk);
    let mut how = Vec::new();
    if password.is_some() {
        how.push("Passwort".to_owned());
    }
    if tpm {
        how.push(format!("TPM von „{}“{}", hostname(), if no_pin { " (ohne PIN)" } else { " + PIN" }));
    }
    how.push("Wiederherstellungsschlüssel".into());
    println!("Tresor angelegt: {}", dir.display());
    println!("Entsperren mit: {}", how.join(", "));
    Ok(())
}

fn add_tpm_slot(v: &mut Vault, no_pin: bool, label: Option<String>) -> Res<()> {
    let tpm = Tpm2::open()?;
    let pin = if no_pin { None } else { Some(new_secret("Neue TPM-PIN", "TPM-PIN", MIN_PIN)?) };
    let label = label.unwrap_or_else(hostname);
    let id = v.add_hardware_slot(&tpm, pin.as_ref().map(|p| p.as_bytes()), &label)?;
    println!("TPM-Slot {id} für „{label}“ angelegt{}.", if no_pin { " (ohne PIN)" } else { "" });
    Ok(())
}

fn add_password(v: &mut Vault, label: &str) -> Res<()> {
    let pass = new_secret("Neues Passwort", "Passwort", MIN_PASSWORD)?;
    eprintln!("Leite Schlüssel ab (Argon2id, 256 MiB) …");
    let id = v.add_passphrase_slot(pass.as_bytes(), label, Argon2Params::DEFAULT)?;
    println!("Passwort-Slot {id} angelegt.");
    Ok(())
}

fn cmd_ls(v: &Vault, path: &str, recursive: bool) -> Res<()> {
    let print = |path: &str, is_dir: bool, size: u64, mtime: u64| {
        let size = if is_dir { "-".to_owned() } else { human_size(size) };
        println!("{:>10}  {}  {}{}", size, format_time(mtime), path, if is_dir { "/" } else { "" });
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
        eprintln!("übersprungen (Verknüpfung/Sonderdatei): {s}");
    }
    for e in &r.errors {
        eprintln!("Fehler: {e}");
    }
    println!("{} Datei(en), {} {verb}.", r.files, human_size(r.bytes));
    if r.errors.is_empty() { Ok(()) } else { Err(format!("{} Problem(e)", r.errors.len()).into()) }
}

fn cmd_add(v: &mut Vault, sources: &[PathBuf], to: &str) -> Res<()> {
    let r = transfer::import(v, sources, to, |p, n| println!("+ {p}  ({})", human_size(n)))?;
    report(&r, "verschlüsselt")
}

fn cmd_get(v: &Vault, path: &str, out: &Path, force: bool) -> Res<()> {
    let progress = |p: &str, n: u64| println!("- {p}  ({})", human_size(n));
    let path = path.trim_matches('/');
    let r = if out.is_dir() {
        transfer::export_into(v, path, out, "tresor", force, progress)?
    } else {
        // Zielname angegeben: Datei direkt dorthin, Ordner als `out` anlegen.
        match v.stat(path)? {
            Some(Entry::File { .. }) => {
                let n = transfer::export_file(v, path, out, force)?;
                progress(path, n);
                transfer::TransferReport { files: 1, bytes: n, ..Default::default() }
            }
            Some(Entry::Dir { .. }) => {
                fs::create_dir_all(out)?;
                // Inhalt des Ordners nach `out` exportieren.
                let mut total = transfer::TransferReport::default();
                for e in v.list(path)? {
                    let r = transfer::export_into(v, &e.path, out, "tresor", force, progress)?;
                    total.files += r.files;
                    total.bytes += r.bytes;
                    total.errors.extend(r.errors);
                }
                total
            }
            None => return Err(format!("{path}: nicht im Tresor").into()),
        }
    };
    report(&r, "entschlüsselt")
}

fn cmd_slots(dir: &Path) -> Res<()> {
    let header = Vault::read_header(&*storage_for(dir))?;
    let tpm = if Tpm2::is_present() { Tpm2::open().ok() } else { None };
    println!("Tresor {}  (angelegt {} UTC)", header.vault_id, format_time(header.created));
    for s in &header.slots {
        let detail = match &s.kind {
            SlotKind::Recovery { .. } => "Wiederherstellungsschlüssel (24 Wörter)".to_owned(),
            SlotKind::Passphrase { argon2, .. } => format!("Passwort (Argon2id, {} MiB)", argon2.m_kib / 1024),
            SlotKind::Hardware { backend, pin, sealed } => {
                let own = match (backend.as_str(), &tpm) {
                    (b, Some(t)) if b == TPM => match t.is_own(sealed) {
                        Some(true) => ", dieses Gerät",
                        Some(false) => ", anderes Gerät",
                        None => "",
                    },
                    _ => "",
                };
                format!("Hardware {backend}{}{own}", if *pin { " + PIN" } else { " ohne PIN" })
            }
        };
        println!("  {}  {:<28} {}  [{}]", s.id, detail, format_time(s.created), s.label);
    }
    Ok(())
}

fn cmd_verify(v: &mut Vault, gc: bool) -> Res<()> {
    let r = v.verify(|p| eprint!("\rprüfe {p:<60.60}"))?;
    eprint!("\r{:<70}\r", "");
    println!("{} Datei(en) in Ordnung.", r.files_ok);
    if !r.skipped_index_generations.is_empty() {
        println!("Hinweis: {} neuere Index-Version(en) waren unlesbar (z. B. unterbrochenes Speichern); die letzte lesbare wurde verwendet.", r.skipped_index_generations.len());
    }
    for (p, e) in &r.damaged {
        println!("BESCHÄDIGT: {p}: {e}");
    }
    if !r.orphan_blobs.is_empty() {
        if gc {
            let n = v.collect_garbage()?;
            println!("{n} verwaiste(r) Datenblock/-blöcke gelöscht.");
        } else {
            println!("{} verwaiste(r) Datenblock/-blöcke (mit --gc löschen).", r.orphan_blobs.len());
        }
    }
    if r.damaged.is_empty() { Ok(()) } else { Err(format!("{} beschädigte Datei(en)", r.damaged.len()).into()) }
}

fn cmd_mount(dir: &Path, vault: Vault, into: &str, name: Option<String>) -> Res<()> {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    let base = match into.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").ok_or("HOME ist nicht gesetzt")?).join(rest),
        None => PathBuf::from(into),
    };
    let root = std::fs::canonicalize(dir)?;
    let name = name.unwrap_or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Tresor".into()));
    let shared: mavinator_mount::SharedVault = Arc::new(Mutex::new(Some(vault)));
    let drive = mavinator_mount::Drive::mount(shared.clone(), &root, &base, &name)?;
    println!("Eingehängt unter {}", drive.mountpoint().display());
    println!("Alles, was du dort hineinlegst, wird verschlüsselt. Strg+C sperrt den Tresor wieder.");
    let (tx, rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })?;
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if !drive.is_mounted() => {
                println!("Das Laufwerk wurde ausgehängt.");
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    println!("Wird gesperrt …");
    let r = drive.unmount();
    shared.lock().map_err(|_| "interner Fehler")?.take();
    r?;
    println!("Gesperrt.");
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
            println!("{n} Eintrag/Einträge gelöscht.");
            Ok(())
        }
        Cmd::Slots { dir } => cmd_slots(&dir),
        Cmd::Slot(SlotCmd::AddTpm { dir, no_pin, label }) => add_tpm_slot(&mut open(&dir, m)?, no_pin, label),
        Cmd::Slot(SlotCmd::AddPassword { dir, label }) => add_password(&mut open(&dir, m)?, &label),
        Cmd::Slot(SlotCmd::AddRecovery { dir }) => {
            let mut v = open(&dir, m)?;
            let (id, rk) = v.add_recovery_slot("Wiederherstellungsschlüssel")?;
            print_recovery_key(&rk);
            println!("Slot {id} angelegt. Alte Schlüssel bleiben gültig, bis du sie mit `slot remove` entfernst.");
            Ok(())
        }
        Cmd::Slot(SlotCmd::Remove { dir, id }) => {
            let mut v = open(&dir, m)?;
            v.remove_slot(&id)?;
            println!("Slot {id} entfernt.");
            println!("Achtung: Ältere Kopien des Tresors (Backups) enthalten den Slot weiterhin.");
            Ok(())
        }
        Cmd::Verify { dir, gc } => cmd_verify(&mut open(&dir, m)?, gc),
        Cmd::Mount { dir, into, name } => cmd_mount(&dir, open(&dir, m)?, &into, name),
    }
}

fn main() -> ExitCode {
    // tpm2-tss schreibt sonst interne Warnungen (z. B. bei falscher PIN) auf stderr.
    if std::env::var_os("TSS2_LOG").is_none() {
        // SAFETY: am Programmstart, bevor weitere Threads existieren.
        unsafe { std::env::set_var("TSS2_LOG", "all+NONE") };
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = io::stdout().flush();
            eprintln!("Fehler: {e}");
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

}
