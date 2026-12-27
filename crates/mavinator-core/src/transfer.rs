//! Copying between the local file system and a vault (desktop platforms). Shared by the CLI and
//! the app. Mobile platforms that hand out content URIs instead of paths use [`Vault`] directly.

use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::error::{Error, Result};
use crate::index::Entry;
use crate::paths;
use crate::vault::Vault;

#[derive(Debug, Default)]
pub struct TransferReport {
    pub files: u64,
    pub bytes: u64,
    /// Human-readable problems with single files; the rest was still transferred.
    pub errors: Vec<String>,
    /// Symlinks and special files that were left out.
    pub skipped: Vec<String>,
}

fn mtime_of(meta: &fs::Metadata) -> Option<u64> {
    meta.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Name of the last path component, also for paths like `.` or `foo/`.
fn source_name(src: &Path) -> Result<String> {
    let abs = fs::canonicalize(src)?;
    abs.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::InvalidPath(src.display().to_string()))
}

fn import_one(v: &mut Vault, src: &Path, dest: &str, r: &mut TransferReport, progress: &mut dyn FnMut(&str, u64)) {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) => return r.errors.push(format!("{}: {e}", src.display())),
    };
    let ft = meta.file_type();
    if ft.is_dir() {
        if let Err(e) = v.mkdir(dest) {
            return r.errors.push(format!("{dest}: {e}"));
        }
        let mut children: Vec<_> = match fs::read_dir(src) {
            Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
            Err(e) => return r.errors.push(format!("{}: {e}", src.display())),
        };
        children.sort_by_key(|e| e.file_name());
        for c in children {
            let name = c.file_name().to_string_lossy().into_owned();
            import_one(v, &c.path(), &paths::join(dest, &name), r, progress);
        }
    } else if ft.is_file() {
        let res = File::open(src).map_err(Error::from).and_then(|mut f| v.write_file(dest, &mut f, mtime_of(&meta)));
        match res {
            Ok(n) => {
                r.files += 1;
                r.bytes += n;
                progress(dest, n);
            }
            Err(e) => r.errors.push(format!("{}: {e}", src.display())),
        }
    } else {
        r.skipped.push(src.display().to_string());
    }
}

/// Copies files and folders (recursively) into folder `dest_dir` of the vault and commits.
/// Existing files with the same name are replaced. Symlinks are skipped.
pub fn import(v: &mut Vault, sources: &[PathBuf], dest_dir: &str, mut progress: impl FnMut(&str, u64)) -> Result<TransferReport> {
    let dest_dir = paths::normalize(dest_dir)?;
    let mut r = TransferReport::default();
    for src in sources {
        match source_name(src) {
            Ok(name) => import_one(v, src, &paths::join(&dest_dir, &name), &mut r, &mut progress),
            Err(e) => r.errors.push(format!("{}: {e}", src.display())),
        }
    }
    // Everything that worked is saved, even if single files failed.
    v.commit()?;
    Ok(r)
}

/// Appends the vault path `rel` to the local folder `dir`. Every part is checked, so the result
/// always lies inside `dir`.
pub fn local_target(dir: &Path, rel: &str) -> Result<PathBuf> {
    let mut p = dir.to_path_buf();
    for c in rel.split('/') {
        p.push(paths::local_name(c)?);
    }
    Ok(p)
}

/// Decrypts one vault file to `target` (via a temporary file next to it, so a failure never
/// leaves a half-written file behind).
pub fn export_file(v: &Vault, vpath: &str, target: &Path, overwrite: bool) -> Result<u64> {
    let mtime = match v.stat(vpath)? {
        Some(Entry::File { mtime, .. }) => mtime,
        Some(Entry::Dir { .. }) => return Err(Error::IsDir(vpath.to_owned())),
        None => return Err(Error::NotFound(vpath.to_owned())),
    };
    if !overwrite && fs::symlink_metadata(target).is_ok() {
        return Err(Error::Exists(target.display().to_string()));
    }
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = target.with_file_name(format!(".{name}.mavinator-part"));
    // Left over from an interrupted export, or a link that someone put there to receive the
    // plaintext. Removing it does not touch the link's target, and `create_new` below fails if it
    // is back again.
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut w = BufWriter::new(File::create_new(&tmp)?);
    let res = (|| -> Result<u64> {
        let n = v.read_file(vpath, &mut w)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(mtime));
        f.sync_all()?;
        fs::rename(&tmp, target)?;
        Ok(n)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Decrypts a vault file or folder into the local folder `out_dir` (as `out_dir/<name>`).
/// The vault root is exported as `out_dir/<root_name>`.
pub fn export_into(
    v: &Vault,
    path: &str,
    out_dir: &Path,
    root_name: &str,
    overwrite: bool,
    mut progress: impl FnMut(&str, u64),
) -> Result<TransferReport> {
    let path = paths::normalize(path)?;
    let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(root_name);
    let target = local_target(out_dir, name)?;
    let mut r = TransferReport::default();
    match v.stat(&path)?.ok_or_else(|| Error::NotFound(path.clone()))? {
        Entry::File { .. } => {
            let n = export_file(v, &path, &target, overwrite)?;
            r.files = 1;
            r.bytes = n;
            progress(&path, n);
        }
        Entry::Dir { .. } => {
            fs::create_dir_all(&target)?;
            let prefix = if path.is_empty() { String::new() } else { format!("{path}/") };
            let items: Vec<(String, bool)> = v
                .walk()
                .filter(|(p, _)| p.starts_with(&prefix))
                .map(|(p, e)| (p.to_owned(), matches!(e, Entry::Dir { .. })))
                .collect();
            for (p, is_dir) in items {
                let rel = &p[prefix.len()..];
                let dst = match local_target(&target, rel) {
                    Ok(dst) => dst,
                    Err(e) => {
                        r.errors.push(format!("{p}: {e}"));
                        continue;
                    }
                };
                if is_dir {
                    if let Err(e) = fs::create_dir_all(&dst) {
                        r.errors.push(format!("{}: {e}", dst.display()));
                    }
                    continue;
                }
                if let Some(parent) = dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                match export_file(v, &p, &dst, overwrite) {
                    Ok(n) => {
                        r.files += 1;
                        r.bytes += n;
                        progress(&p, n);
                    }
                    Err(e) => r.errors.push(format!("{p}: {e}")),
                }
            }
        }
    }
    Ok(r)
}
