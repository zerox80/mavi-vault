//! Storage abstraction. The vault never touches `std::fs` directly, so that the same core can
//! run on folders reached through Android's Storage Access Framework or iOS security-scoped
//! bookmarks. Paths are relative and `/`-separated (e.g. `blobs/3f/3fa9…`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::{crypto, paths};

/// A file being written. It only becomes durable after [`StorageFile::commit`];
/// dropping it without committing removes the partial file.
pub trait StorageFile: Write + Send {
    fn commit(self: Box<Self>) -> io::Result<()>;
}

/// A file opened for reads at arbitrary positions (used for seeking inside large files).
pub trait RandomRead: Send + Sync {
    /// Fills `buf` from `offset`; fails if the file is shorter.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub trait Storage: Send + Sync {
    /// Reads a whole (small) file.
    fn read(&self, path: &str) -> io::Result<Vec<u8>>;
    /// Opens a file for streaming reads; returns the reader and the file length.
    fn open(&self, path: &str) -> io::Result<(Box<dyn Read + Send>, u64)>;
    /// Opens a file for random-access reads.
    fn open_random(&self, path: &str) -> io::Result<Box<dyn RandomRead>>;
    /// Creates a new file (fails if it exists), creating parent folders as needed.
    fn create(&self, path: &str) -> io::Result<Box<dyn StorageFile>>;
    /// Atomically replaces (or creates) a small file.
    fn replace(&self, path: &str, data: &[u8]) -> io::Result<()>;
    fn remove(&self, path: &str) -> io::Result<()>;
    /// Names of the entries in a folder; empty if the folder does not exist.
    fn list(&self, dir: &str) -> io::Result<Vec<String>>;
}

/// Plain folder on a local or external drive (Linux, Windows, macOS).
pub struct FsStorage {
    root: PathBuf,
}

impl FsStorage {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Local path of `rel`. Accepts only plain names, and no links (symlinks, junctions) below the
    /// vault folder: a vault contains none, but someone who prepared the folder, e.g. on a USB
    /// drive, could use them to make us read, write or delete files somewhere else. The vault
    /// folder itself may be a link, since the user chose it.
    fn path(&self, rel: &str) -> io::Result<PathBuf> {
        let mut p = self.root.clone();
        for c in rel.split('/').filter(|c| !c.is_empty()) {
            let c = paths::local_name(c).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid storage path"))?;
            p.push(c);
            match fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_symlink() => {
                    let msg = format!("{} is a link, which does not belong in a vault folder", p.display());
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, msg));
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(p)
    }
}

fn sync_dir(dir: &Path) {
    // Makes renames/creations durable on Linux. Not supported everywhere, so best effort.
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

struct FsFile {
    writer: Option<BufWriter<File>>,
    path: PathBuf,
}

impl Write for FsFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.as_mut().expect("not committed").write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.as_mut().expect("not committed").flush()
    }
}

impl StorageFile for FsFile {
    fn commit(mut self: Box<Self>) -> io::Result<()> {
        let w = self.writer.take().expect("committed once");
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        if let Some(parent) = self.path.parent() {
            sync_dir(parent);
        }
        Ok(())
    }
}

impl Drop for FsFile {
    fn drop(&mut self) {
        if self.writer.take().is_some() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct FsRandom {
    file: File,
    len: u64,
}

impl RandomRead for FsRandom {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(&self.file, buf, offset)
        }
        #[cfg(windows)]
        {
            let mut done = 0;
            while done < buf.len() {
                match std::os::windows::fs::FileExt::seek_read(&self.file, &mut buf[done..], offset + done as u64) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) => done += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
    }

    fn len(&self) -> u64 {
        self.len
    }
}

impl Storage for FsStorage {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        fs::read(self.path(path)?)
    }

    fn open(&self, path: &str) -> io::Result<(Box<dyn Read + Send>, u64)> {
        let f = File::open(self.path(path)?)?;
        let len = f.metadata()?.len();
        Ok((Box::new(io::BufReader::with_capacity(256 * 1024, f)), len))
    }

    fn open_random(&self, path: &str) -> io::Result<Box<dyn RandomRead>> {
        let file = File::open(self.path(path)?)?;
        let len = file.metadata()?.len();
        Ok(Box::new(FsRandom { file, len }))
    }

    fn create(&self, path: &str) -> io::Result<Box<dyn StorageFile>> {
        let p = self.path(path)?;
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let f = OpenOptions::new().write(true).create_new(true).open(&p)?;
        Ok(Box::new(FsFile { writer: Some(BufWriter::with_capacity(256 * 1024, f)), path: p }))
    }

    fn replace(&self, path: &str, data: &[u8]) -> io::Result<()> {
        let p = self.path(path)?;
        let dir = p.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        fs::create_dir_all(&dir)?;
        // Someone else may be able to write to this folder. `create_new` never opens what is already
        // there, such as a link to another file, and nobody can block a random name in advance.
        let id: [u8; 8] = crypto::random().map_err(io::Error::other)?;
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let tmp = dir.join(format!(".{name}.tmp-{}", hex::encode(id)));
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let written = f.write_all(data).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written.and_then(|()| fs::rename(&tmp, &p)) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        sync_dir(&dir);
        Ok(())
    }

    fn remove(&self, path: &str) -> io::Result<()> {
        fs::remove_file(self.path(path)?)
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let rd = match fs::read_dir(self.path(dir)?) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut names = Vec::new();
        for e in rd {
            if let Some(n) = e?.file_name().to_str() {
                names.push(n.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Links `link` to the folder `target`. On Windows as a junction, which needs no privileges.
    fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
            assert!(out.status.success(), "{out:?}");
        }
    }

    #[test]
    fn stays_inside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        fs::create_dir(&root).unwrap();
        fs::write(dir.path().join("secret"), b"x").unwrap();
        let s = FsStorage::new(&root);
        for bad in ["../secret", "a/../../secret", "./a"] {
            assert_eq!(s.read(bad).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad:?}");
            assert_eq!(s.remove(bad).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        #[cfg(windows)]
        for bad in ["blobs/D:/D:Backup", "C:", "a\\b", "vault.json:stream"] {
            assert_eq!(s.path(bad).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        s.replace("a/b", b"1").unwrap();
        assert_eq!(s.read("a/b").unwrap(), b"1");
        assert_eq!(s.list("missing").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn does_not_follow_links_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("vault"), dir.path().join("outside"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("f"), b"keep").unwrap();
        link_dir(&outside, &root.join("blobs"));

        let s = FsStorage::new(&root);
        assert!(s.list("blobs").is_err());
        assert!(s.read("blobs/f").is_err());
        assert!(s.open("blobs/f").is_err());
        assert!(s.open_random("blobs/f").is_err());
        assert!(s.create("blobs/new").is_err());
        assert!(s.replace("blobs/f", b"changed").is_err());
        assert!(s.remove("blobs/f").is_err());
        assert_eq!(fs::read(outside.join("f")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

        // The vault folder itself may be reached through a link.
        s.replace("vault.json", b"1").unwrap();
        link_dir(&root, &dir.path().join("link"));
        assert_eq!(FsStorage::new(dir.path().join("link")).read("vault.json").unwrap(), b"1");
    }

    #[test]
    fn replace_does_not_write_through_planted_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        fs::create_dir(&root).unwrap();
        let outside = dir.path().join("outside");
        fs::write(&outside, b"keep").unwrap();
        // The temporary file used to have this name. A hard link works like a symlink here, but
        // needs no privileges on Windows.
        let planted = format!(".vault.json.tmp-{}", std::process::id());
        fs::hard_link(&outside, root.join(&planted)).unwrap();

        let s = FsStorage::new(&root);
        s.replace("vault.json", b"1").unwrap();
        s.replace("vault.json", b"2").unwrap();
        assert_eq!(s.read("vault.json").unwrap(), b"2");
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
        assert_eq!(s.list("").unwrap(), [planted.as_str(), "vault.json"]);

        // A failed attempt leaves no temporary file behind.
        fs::create_dir_all(root.join("dir/sub")).unwrap();
        assert!(s.replace("dir", b"1").is_err());
        assert_eq!(s.list("").unwrap(), [planted.as_str(), "dir", "vault.json"]);
    }
}
