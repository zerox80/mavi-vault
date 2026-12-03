//! Storage abstraction. The vault never touches `std::fs` directly, so that the same core can
//! run on folders reached through Android's Storage Access Framework or iOS security-scoped
//! bookmarks. Paths are relative and `/`-separated (e.g. `blobs/3f/3fa9…`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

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

    fn path(&self, rel: &str) -> io::Result<PathBuf> {
        let mut p = self.root.clone();
        for c in rel.split('/').filter(|c| !c.is_empty()) {
            if c == "." || c == ".." || c.contains('\\') {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "ungültiger Speicherpfad"));
            }
            p.push(c);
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
        let tmp_name = format!(
            ".{}.tmp-{}",
            p.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
            std::process::id()
        );
        let tmp = dir.join(tmp_name);
        {
            let mut f = OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        if let Err(e) = fs::rename(&tmp, &p) {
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
