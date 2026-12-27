//! Private folders for decrypted working copies: one per unlocked vault, deleted on lock. What a
//! crash or a program that still has a file open leaves behind is deleted as soon as possible.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Locked as long as the app run that made the folder uses it. The system releases the lock
/// even after a crash, so whoever gets it knows that the folder is abandoned.
const LOCK_FILE: &str = ".lock";

/// Pause between attempts to delete a folder in which another program has a file open.
const RETRY: Duration = Duration::from_secs(3);

/// Where the folders are: in RAM on Linux, otherwise in the user's temp folder on the drive.
fn base() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

pub struct WorkDir {
    path: PathBuf,
    lock: Option<File>,
}

impl WorkDir {
    pub fn create() -> io::Result<Self> {
        Self::create_in(&base())
    }

    /// Folder name: `mavinator-<pid>-<random>`.
    fn create_in(base: &Path) -> io::Result<Self> {
        let path = base.join(format!("mavinator-{}-{}", std::process::id(), random_name()?));
        fs::create_dir_all(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        let lock = File::create_new(path.join(LOCK_FILE))?;
        // Where locks are not supported, `in_use` cannot get one either and deletes nothing.
        let _ = lock.lock();
        Ok(Self { path, lock: Some(lock) })
    }

    /// A new subfolder for one file, so that files with the same name do not overwrite each
    /// other. It is not created yet.
    pub fn new_subfolder(&self) -> io::Result<PathBuf> {
        Ok(self.path.join(random_name()?))
    }

    /// Deletes everything. What another program still has open (on Windows, that prevents
    /// deletion) goes as soon as it is closed; if the app quits before that, on the next start.
    pub fn delete(mut self) {
        if !self.try_delete() {
            std::thread::spawn(move || {
                while !self.try_delete() {
                    std::thread::sleep(RETRY);
                }
            });
        }
    }

    fn try_delete(&mut self) -> bool {
        delete_folder(&self.path, &mut self.lock).is_ok() || !self.path.exists()
    }
}

fn random_name() -> io::Result<String> {
    let rnd: [u8; 8] = mavinator_core::crypto::random().map_err(io::Error::other)?;
    Ok(rnd.iter().map(|b| format!("{b:02x}")).collect())
}

fn delete_folder(dir: &Path, lock: &mut Option<File>) -> io::Result<()> {
    // Windows does not delete files that another program has open. One such file must not save the
    // others, and the lock file goes last, so that the next start recognizes what is left.
    if cfg!(windows) {
        let mut result = Ok(());
        for e in fs::read_dir(dir)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                result = result.and(fs::remove_dir_all(e.path()));
            } else if e.file_name() != LOCK_FILE {
                result = result.and(fs::remove_file(e.path()));
            }
        }
        result?;
    }
    *lock = None;
    fs::remove_dir_all(dir)
}

/// Deletes the folders of app runs that no longer exist (crash, kill), so that no decrypted
/// copies are left behind.
pub fn delete_abandoned() {
    delete_abandoned_in(&base());
}

fn delete_abandoned_in(base: &Path) {
    let Ok(rd) = fs::read_dir(base) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("mavinator-").and_then(|r| r.split('-').next()).and_then(|p| p.parse().ok()) else {
            continue;
        };
        if e.file_type().is_ok_and(|t| t.is_dir()) && !in_use(&e.path(), pid) {
            let _ = delete_folder(&e.path(), &mut None);
        }
    }
}

fn in_use(dir: &Path, pid: u32) -> bool {
    match OpenOptions::new().read(true).write(true).open(dir.join(LOCK_FILE)) {
        Ok(f) => f.try_lock().is_err(),
        // From an older version of the app, or created this very moment.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if cfg!(target_os = "linux") {
                Path::new("/proc").join(pid.to_string()).exists()
            } else {
                let age = fs::metadata(dir).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                age.is_none_or(|a| a < Duration::from_secs(24 * 60 * 60))
            }
        }
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(w: &WorkDir, name: &str) -> PathBuf {
        let sub = w.new_subfolder().unwrap();
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join(name), b"plaintext").unwrap();
        sub.join(name)
    }

    /// Like a crash: nothing is deleted, but the system releases the lock.
    fn crash(mut w: WorkDir) -> PathBuf {
        w.lock = None;
        w.path
    }

    #[test]
    fn deletes_only_abandoned_folders() {
        let base = tempfile::tempdir().unwrap();
        let running = WorkDir::create_in(base.path()).unwrap();
        let kept = copy(&running, "a.txt");
        let crashed = WorkDir::create_in(base.path()).unwrap();
        copy(&crashed, "b.txt");
        let crashed = crash(crashed);
        let foreign = base.path().join("mavinator-notes");
        fs::create_dir(&foreign).unwrap();

        delete_abandoned_in(base.path());
        assert!(kept.exists());
        assert!(!crashed.exists());
        assert!(foreign.exists());

        running.delete();
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
    }

    #[test]
    fn folders_of_older_versions() {
        let base = tempfile::tempdir().unwrap();
        // Above the largest possible PID on Linux.
        let old = base.path().join("mavinator-4194399-deadbeef");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("secret.txt"), b"plaintext").unwrap();
        delete_abandoned_in(base.path());
        // Without a lock file and without /proc, only the age tells.
        assert_eq!(old.exists(), !cfg!(target_os = "linux"));

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000; // needed to open a folder
            let two_days_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 60 * 60);
            let d = OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(&old).unwrap();
            d.set_modified(two_days_ago).unwrap();
            drop(d);
            delete_abandoned_in(base.path());
            assert!(!old.exists());
        }
    }

    #[test]
    fn locking_a_vault_deletes_its_working_copies() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        fs::write(&src, b"plaintext").unwrap();
        let parent = dir.path().to_string_lossy().into_owned();
        let v = crate::api::vault::OpenVault::create(parent, "Vault".into(), None, false, None).unwrap();
        v.import_paths(vec![src.to_string_lossy().into_owned()], String::new()).unwrap();

        let copies = [(); 3].map(|()| PathBuf::from(v.open_temp("a.txt".into()).unwrap()));
        assert_eq!(fs::read(&copies[0]).unwrap(), b"plaintext");
        let work_dir = copies[0].ancestors().nth(2).unwrap().to_owned();
        #[cfg(windows)]
        let held = hold(&copies[0]);
        v.lock();
        #[cfg(windows)]
        {
            assert_eq!(copies.each_ref().map(|c| c.exists()), [true, false, false]);
            drop(held);
            std::thread::sleep(RETRY + Duration::from_secs(1));
        }
        assert!(!work_dir.exists());
    }

    /// Opens a file like many Windows programs do: nobody may delete it meanwhile.
    #[cfg(windows)]
    fn hold(p: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        OpenOptions::new().read(true).share_mode(1).open(p).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn an_open_file_is_deleted_once_it_is_closed() {
        let base = tempfile::tempdir().unwrap();
        let w = WorkDir::create_in(base.path()).unwrap();
        let copies: Vec<_> = (0..5).map(|i| copy(&w, &format!("{i}.txt"))).collect();
        let dir = w.path.clone();
        let held = hold(&copies[2]);

        w.delete();
        for (i, c) in copies.iter().enumerate() {
            assert_eq!(c.exists(), i == 2, "{i}");
        }
        drop(held);
        for _ in 0..100 {
            if !dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the folder is still there");
    }

    #[cfg(windows)]
    #[test]
    fn leftovers_are_deleted_on_a_later_start() {
        let base = tempfile::tempdir().unwrap();
        let w = WorkDir::create_in(base.path()).unwrap();
        let (a, b) = (copy(&w, "a.txt"), copy(&w, "b.txt"));
        let held = hold(&a);
        let dir = crash(w);

        delete_abandoned_in(base.path());
        assert!(a.exists() && !b.exists());
        drop(held);
        delete_abandoned_in(base.path());
        assert!(!dir.exists());
    }
}
