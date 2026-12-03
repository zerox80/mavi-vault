//! FUSE-Dateisystem über einem entsperrten Tresor.
//!
//! Schreiben: Wird eine Datei von vorne nach hinten geschrieben (Kopieren, Speichern), wird sie
//! direkt beim Schreiben verschlüsselt. Nur bei Schreibzugriffen an beliebiger Stelle entsteht
//! eine unverschlüsselte Arbeitskopie, und zwar als namenlose Datei im RAM-Dateisystem
//! (`$XDG_RUNTIME_DIR`), die beim Schließen verschwindet.
//!
//! Das Inhaltsverzeichnis wird gesammelt gespeichert: spätestens 1 s nach der letzten bzw. 5 s
//! nach der ersten Änderung, bei `fsync` und beim Aushängen sofort.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuser::{
    AccessFlags, BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation,
    INodeNo, LockOwner, MountOption, OpenAccMode, OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow, WriteFlags,
};
use mavinator_core::{Entry, Error as CoreError, FileReader, FileWriter, NewBlob, Vault};
use zeroize::Zeroizing;

use crate::SharedVault;
use crate::thumbnails;

const TTL: Duration = Duration::from_secs(1);
const BLOCK: u32 = 64 * 1024;
const ROOT: u64 = 1;
/// Spätestens so lange nach der letzten Änderung wird das Inhaltsverzeichnis gespeichert …
const COMMIT_IDLE: Duration = Duration::from_secs(1);
/// … bzw. so lange nach der ersten, auch wenn ununterbrochen geschrieben wird.
const COMMIT_MAX_DELAY: Duration = Duration::from_secs(5);

type R<T> = Result<T, Errno>;

fn errno(e: &CoreError) -> Errno {
    match e {
        CoreError::NotFound(_) => Errno::ENOENT,
        CoreError::Exists(_) | CoreError::AlreadyExists => Errno::EEXIST,
        CoreError::IsDir(_) => Errno::EISDIR,
        CoreError::NotDir(_) => Errno::ENOTDIR,
        CoreError::DirNotEmpty(_) => Errno::ENOTEMPTY,
        CoreError::InvalidPath(_) => Errno::EINVAL,
        CoreError::Io(io) => io.raw_os_error().map(Errno::from_i32).unwrap_or(Errno::EIO),
        _ => Errno::EIO,
    }
}

fn io_errno(e: &io::Error) -> Errno {
    e.raw_os_error().map(Errno::from_i32).unwrap_or(Errno::EIO)
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

fn parent_of(p: &str) -> &str {
    p.rsplit_once('/').map(|(a, _)| a).unwrap_or("")
}

fn is_inside(p: &str, dir: &str) -> bool {
    if dir.is_empty() {
        return !p.is_empty();
    }
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

// ---- Inode-Nummern ---------------------------------------------------------------------------

/// FUSE spricht in Inode-Nummern, der Tresor in Pfaden. Eine Nummer bleibt beim Umbenennen
/// erhalten; gelöschte bzw. überschriebene Pfade werden „abgehängt“ (offene Dateien behalten
/// ihre Nummer, ihr Inhalt landet aber nirgends mehr).
struct Inodes {
    by_ino: HashMap<u64, String>,
    by_path: BTreeMap<String, u64>,
    next: u64,
}

impl Inodes {
    fn new() -> Self {
        Self { by_ino: HashMap::from([(ROOT, String::new())]), by_path: BTreeMap::from([(String::new(), ROOT)]), next: ROOT + 1 }
    }

    fn path(&self, ino: u64) -> Option<&str> {
        self.by_ino.get(&ino).map(String::as_str)
    }

    fn ino(&mut self, path: &str) -> u64 {
        if let Some(&i) = self.by_path.get(path) {
            return i;
        }
        let i = self.next;
        self.next += 1;
        self.by_path.insert(path.to_owned(), i);
        self.by_ino.insert(i, path.to_owned());
        i
    }

    /// `path` selbst und alles darunter.
    fn subtree(&self, path: &str) -> Vec<String> {
        let mut out: Vec<String> = self.by_path.get_key_value(path).map(|(k, _)| k.clone()).into_iter().collect();
        let prefix = format!("{path}/");
        out.extend(self.by_path.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).map(|(k, _)| k.clone()));
        out
    }

    fn detach(&mut self, path: &str) {
        for p in self.subtree(path) {
            if let Some(i) = self.by_path.remove(&p) {
                self.by_ino.remove(&i);
            }
        }
    }

    fn rename(&mut self, from: &str, to: &str) {
        for old in self.subtree(from) {
            let i = self.by_path.remove(&old).expect("listed");
            let new = format!("{to}{}", &old[from.len()..]);
            self.by_path.insert(new.clone(), i);
            self.by_ino.insert(i, new);
        }
    }
}

// ---- Geöffnete Dateien -----------------------------------------------------------------------

enum Content {
    /// Entspricht dem Stand im Tresor; Leser wird bei Bedarf geöffnet.
    Clean(Option<FileReader>),
    /// Neu angelegt bzw. auf 0 gekürzt, noch nichts geschrieben.
    Empty,
    /// Wird fortlaufend geschrieben und dabei verschlüsselt.
    Streaming(FileWriter),
    /// Unverschlüsselte Arbeitskopie (namenlose Datei im RAM-Dateisystem).
    Staging { file: File, len: u64, dirty: bool },
}

struct OpenFile {
    handles: usize,
    content: Content,
    /// Per `touch`/Kopieren gesetzte Änderungszeit, gilt beim nächsten Speichern.
    mtime: Option<u64>,
    modified: u64,
}

impl OpenFile {
    fn clean() -> Self {
        Self { handles: 0, content: Content::Clean(None), mtime: None, modified: now_secs() }
    }

    fn dirty(&self) -> bool {
        match &self.content {
            Content::Clean(_) => false,
            Content::Empty | Content::Streaming(_) => true,
            Content::Staging { dirty, .. } => *dirty,
        }
    }

    /// Länge, falls sie vom Stand im Tresor abweicht.
    fn len(&self) -> Option<u64> {
        match &self.content {
            Content::Clean(_) => None,
            Content::Empty => Some(0),
            Content::Streaming(w) => Some(w.len()),
            Content::Staging { len, .. } => Some(*len),
        }
    }
}

struct State {
    inodes: Inodes,
    files: HashMap<u64, OpenFile>,
    handles: HashMap<u64, u64>,
    next_fh: u64,
    /// Angelegte, aber noch nicht im Tresor gespeicherte Dateien.
    pending: BTreeMap<String, u64>,
    /// Alle Dateipfade, die über das Laufwerk sichtbar waren (für das Aufräumen der Vorschaubilder).
    seen: HashSet<String>,
}

struct Activity {
    last: Instant,
    dirty_first: Option<Instant>,
    dirty_last: Instant,
}

struct Shared {
    vault: SharedVault,
    state: Mutex<State>,
    activity: Mutex<Activity>,
    wake: Condvar,
    stop: AtomicBool,
    /// Gesperrt bzw. ausgehängt: Alles ist gespeichert, weitere Aufträge werden abgelehnt.
    closed: AtomicBool,
    changes: AtomicU64,
    staging_dir: PathBuf,
    storage_root: PathBuf,
    uid: u32,
    gid: u32,
}

enum Kind {
    File,
    Dir,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn vault<T>(&self, f: impl FnOnce(&mut Vault) -> Result<T, CoreError>) -> R<T> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Errno::EIO);
        }
        self.vault_unchecked(f)
    }

    fn vault_unchecked<T>(&self, f: impl FnOnce(&mut Vault) -> Result<T, CoreError>) -> R<T> {
        let mut g = self.vault.lock().map_err(|_| Errno::EIO)?;
        let v = g.as_mut().ok_or(Errno::EIO)?;
        f(v).map_err(|e| errno(&e))
    }

    fn active(&self) {
        if let Ok(mut a) = self.activity.lock() {
            a.last = Instant::now();
        }
    }

    /// Das Inhaltsverzeichnis wurde geändert und muss demnächst gespeichert werden.
    fn index_changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut a) = self.activity.lock() {
            let now = Instant::now();
            a.dirty_first.get_or_insert(now);
            a.dirty_last = now;
        }
        self.wake.notify_all();
    }

    fn commit_now(&self) -> R<()> {
        self.vault_unchecked(|v| v.commit())?;
        if let Ok(mut a) = self.activity.lock() {
            a.dirty_first = None;
        }
        Ok(())
    }

    fn attr(&self, ino: u64, kind: Kind, size: u64, mtime: u64) -> FileAttr {
        let t = UNIX_EPOCH + Duration::from_secs(mtime);
        let (kind, perm, nlink) = match kind {
            Kind::Dir => (FileType::Directory, 0o700, 2),
            Kind::File => (FileType::RegularFile, 0o600, 1),
        };
        FileAttr {
            ino: INodeNo(ino),
            size,
            blocks: size.div_ceil(512),
            atime: t,
            mtime: t,
            ctime: t,
            crtime: t,
            kind,
            perm,
            nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK,
            flags: 0,
        }
    }

    /// Was liegt unter `path`: im Tresor oder als neu angelegte Datei?
    fn kind_of(&self, st: &State, path: &str) -> R<Option<Kind>> {
        if st.pending.contains_key(path) {
            return Ok(Some(Kind::File));
        }
        Ok(match self.vault(|v| v.stat(path))? {
            Some(Entry::Dir { .. }) => Some(Kind::Dir),
            Some(Entry::File { .. }) => Some(Kind::File),
            None => None,
        })
    }

    fn get_attr(&self, st: &State, ino: u64) -> R<FileAttr> {
        if let Some(of) = st.files.get(&ino)
            && let Some(len) = of.len()
        {
            return Ok(self.attr(ino, Kind::File, len, of.mtime.unwrap_or(of.modified)));
        }
        let path = st.inodes.path(ino).ok_or(Errno::ENOENT)?;
        match self.vault(|v| v.stat(path))? {
            Some(Entry::Dir { mtime }) => Ok(self.attr(ino, Kind::Dir, 0, mtime)),
            Some(Entry::File { size, mtime, .. }) => Ok(self.attr(ino, Kind::File, size, mtime)),
            None => Err(Errno::ENOENT),
        }
    }

    fn child(&self, st: &State, parent: INodeNo, name: &OsStr) -> R<String> {
        let name = name.to_str().ok_or(Errno::EINVAL)?;
        if name.len() > 255 {
            return Err(Errno::ENAMETOOLONG);
        }
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err(Errno::EINVAL);
        }
        let dir = st.inodes.path(parent.0).ok_or(Errno::ENOENT)?;
        Ok(join(dir, name))
    }

    fn require_dir(&self, st: &State, path: &str) -> R<()> {
        match self.kind_of(st, path)? {
            Some(Kind::Dir) => Ok(()),
            Some(Kind::File) => Err(Errno::ENOTDIR),
            None => Err(Errno::ENOENT),
        }
    }

    /// Schreibt geänderten Inhalt in den Tresor (das Inhaltsverzeichnis folgt gesammelt).
    fn finalize(&self, st: &mut State, ino: u64) -> R<()> {
        let path = st.inodes.path(ino).map(str::to_owned);
        let Some(of) = st.files.get_mut(&ino) else { return Ok(()) };
        if !of.dirty() {
            return Ok(());
        }
        let content = std::mem::replace(&mut of.content, Content::Clean(None));
        let mtime = of.mtime.take();
        let Some(path) = path else {
            // Gelöscht oder überschrieben, während sie offen war: Inhalt verwerfen.
            return Ok(());
        };
        let (blob, keep) = match content {
            Content::Clean(_) => unreachable!("dirty"),
            Content::Empty => (self.vault(|v| v.new_writer())?.finish().map_err(|e| errno(&e))?, None),
            Content::Streaming(w) => (w.finish().map_err(|e| errno(&e))?, None),
            Content::Staging { file, len, .. } => match self.encrypt_staging(&file, len) {
                Ok(b) => (b, Some((file, len))),
                Err(e) => {
                    // Arbeitskopie behalten, damit nichts verloren geht.
                    if let Some(of) = st.files.get_mut(&ino) {
                        of.content = Content::Staging { file, len, dirty: true };
                    }
                    return Err(e);
                }
            },
        };
        self.vault(|v| v.put_file(&path, blob, mtime))?;
        st.pending.remove(&path);
        if let Some(of) = st.files.get_mut(&ino) {
            of.content = match keep {
                Some((file, len)) => Content::Staging { file, len, dirty: false },
                None => Content::Clean(None),
            };
        }
        self.index_changed();
        Ok(())
    }

    fn encrypt_staging(&self, file: &File, len: u64) -> R<NewBlob> {
        let mut w = self.vault(|v| v.new_writer())?;
        let mut buf = Zeroizing::new(vec![0u8; BLOCK as usize]);
        let mut off = 0u64;
        while off < len {
            let n = ((len - off) as usize).min(buf.len());
            file.read_exact_at(&mut buf[..n], off).map_err(|e| io_errno(&e))?;
            w.write(&buf[..n]).map_err(|e| errno(&e))?;
            off += n as u64;
        }
        w.finish().map_err(|e| errno(&e))
    }

    fn reader<'a>(&self, path: Option<&str>, slot: &'a mut Option<FileReader>) -> R<&'a mut FileReader> {
        if slot.is_none() {
            let path = path.ok_or(Errno::ENOENT)?;
            *slot = Some(self.vault(|v| v.open_reader(path))?);
        }
        Ok(slot.as_mut().expect("set"))
    }

    /// Macht aus dem Inhalt eine Arbeitskopie, in die an beliebiger Stelle geschrieben werden kann.
    fn to_staging(&self, st: &mut State, ino: u64) -> R<()> {
        let is_streaming = matches!(st.files.get(&ino).map(|f| &f.content), Some(Content::Streaming(_)));
        if is_streaming {
            self.finalize(st, ino)?;
        }
        let path = st.inodes.path(ino).map(str::to_owned);
        let of = st.files.get_mut(&ino).ok_or(Errno::EBADF)?;
        if matches!(of.content, Content::Staging { .. }) {
            return Ok(());
        }
        let file = tempfile::tempfile_in(&self.staging_dir).map_err(|e| io_errno(&e))?;
        let len = match &mut of.content {
            Content::Empty => 0,
            Content::Clean(slot) => {
                let r = self.reader(path.as_deref(), slot)?;
                let size = r.size();
                let mut buf = Zeroizing::new(vec![0u8; BLOCK as usize]);
                let mut off = 0u64;
                while off < size {
                    let n = r.read_at(off, &mut buf).map_err(|e| errno(&e))?;
                    if n == 0 {
                        return Err(Errno::EIO);
                    }
                    file.write_all_at(&buf[..n], off).map_err(|e| io_errno(&e))?;
                    off += n as u64;
                }
                size
            }
            Content::Streaming(_) | Content::Staging { .. } => unreachable!("handled above"),
        };
        let dirty = matches!(of.content, Content::Empty);
        of.content = Content::Staging { file, len, dirty };
        Ok(())
    }

    fn current_size(&self, st: &State, ino: u64) -> R<u64> {
        Ok(self.get_attr(st, ino)?.size)
    }

    fn write_at(&self, st: &mut State, ino: u64, offset: u64, data: &[u8]) -> R<()> {
        let size = self.current_size(st, ino)?;
        let of = st.files.get_mut(&ino).ok_or(Errno::EBADF)?;
        let needs_staging = match &of.content {
            Content::Streaming(w) => w.len() != offset,
            Content::Staging { .. } => false,
            Content::Empty => offset != 0,
            Content::Clean(_) => !(offset == 0 && size == 0),
        };
        if needs_staging {
            self.to_staging(st, ino)?;
        }
        let of = st.files.get_mut(&ino).ok_or(Errno::EBADF)?;
        if matches!(of.content, Content::Empty | Content::Clean(_)) {
            of.content = Content::Streaming(self.vault(|v| v.new_writer())?);
        }
        match &mut of.content {
            Content::Streaming(w) => w.write(data).map_err(|e| errno(&e))?,
            Content::Staging { file, len, dirty } => {
                file.write_all_at(data, offset).map_err(|e| io_errno(&e))?;
                *len = (*len).max(offset + data.len() as u64);
                *dirty = true;
            }
            _ => unreachable!("prepared above"),
        }
        of.modified = now_secs();
        Ok(())
    }

    fn read_at(&self, st: &mut State, ino: u64, offset: u64, size: usize) -> R<Zeroizing<Vec<u8>>> {
        if matches!(st.files.get(&ino).map(|f| &f.content), Some(Content::Streaming(_))) {
            // Wer liest, was gerade geschrieben wird: erst abschließen.
            self.finalize(st, ino)?;
        }
        let path = st.inodes.path(ino).map(str::to_owned);
        let of = st.files.get_mut(&ino).ok_or(Errno::EBADF)?;
        let mut buf = Zeroizing::new(vec![0u8; size]);
        let n = match &mut of.content {
            Content::Empty => 0,
            Content::Staging { file, len, .. } => {
                let n = (*len).saturating_sub(offset).min(size as u64) as usize;
                file.read_exact_at(&mut buf[..n], offset).map_err(|e| io_errno(&e))?;
                n
            }
            Content::Clean(slot) => self.reader(path.as_deref(), slot)?.read_at(offset, &mut buf).map_err(|e| errno(&e))?,
            Content::Streaming(_) => unreachable!("finalized above"),
        };
        buf.truncate(n);
        Ok(buf)
    }

    fn open_handle(&self, st: &mut State, ino: u64) -> u64 {
        let fh = st.next_fh;
        st.next_fh += 1;
        st.handles.insert(fh, ino);
        st.files.entry(ino).or_insert_with(OpenFile::clean).handles += 1;
        fh
    }

    /// Entfernt eine Datei bzw. einen leeren Ordner (bei `rename` als Ziel).
    fn remove_path(&self, st: &mut State, path: &str) -> R<()> {
        if st.pending.remove(path).is_none() {
            self.vault(|v| v.remove(path, false).map(|_| ()))?;
            self.index_changed();
        }
        st.inodes.detach(path);
        Ok(())
    }

    fn dir_is_empty(&self, st: &State, path: &str) -> R<bool> {
        if !self.vault(|v| v.list(path))?.is_empty() {
            return Ok(false);
        }
        let prefix = format!("{path}/");
        Ok(!st.pending.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).any(|_| true))
    }

    /// Speichert alles Offene und das Inhaltsverzeichnis (vor und nach dem Aushängen).
    fn flush_all(&self) {
        let mut st = self.lock();
        let inos: Vec<u64> = st.files.keys().copied().collect();
        for ino in inos {
            if let Err(e) = self.finalize(&mut st, ino) {
                eprintln!("mavinator: Datei konnte nicht gespeichert werden: {e:?}");
            }
        }
        drop(st);
        if let Err(e) = self.commit_now() {
            eprintln!("mavinator: Inhaltsverzeichnis konnte nicht gespeichert werden: {e:?}");
        }
    }

    /// Speichert alles Offene und nimmt danach keine Aufträge mehr an. Programme, die noch Dateien
    /// offen haben, kommen ab hier nicht mehr an Inhalte (auch nicht über schon geöffnete Leser).
    fn close(&self) {
        let mut st = self.lock();
        let inos: Vec<u64> = st.files.keys().copied().collect();
        for ino in inos {
            if let Err(e) = self.finalize(&mut st, ino) {
                eprintln!("mavinator: Datei konnte nicht gespeichert werden: {e:?}");
            }
        }
        self.closed.store(true, Ordering::SeqCst);
        st.files.clear();
        st.handles.clear();
        drop(st);
        if let Err(e) = self.commit_now() {
            eprintln!("mavinator: Inhaltsverzeichnis konnte nicht gespeichert werden: {e:?}");
        }
    }

    /// Hintergrund-Thread: speichert das Inhaltsverzeichnis gesammelt.
    fn committer(self: Arc<Self>) {
        let mut a = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        while !self.stop.load(Ordering::Relaxed) {
            a = self.wake.wait_timeout(a, Duration::from_millis(300)).unwrap_or_else(|e| e.into_inner()).0;
            let due = a.dirty_first.is_some_and(|first| first.elapsed() >= COMMIT_MAX_DELAY || a.dirty_last.elapsed() >= COMMIT_IDLE);
            if due && !self.stop.load(Ordering::Relaxed) {
                drop(a);
                if let Err(e) = self.commit_now() {
                    eprintln!("mavinator: Inhaltsverzeichnis konnte nicht gespeichert werden: {e:?}");
                }
                a = self.activity.lock().unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

struct VaultFs(Arc<Shared>);

impl Filesystem for VaultFs {
    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let path = fs.child(&st, parent, name)?;
            let kind = fs.kind_of(&st, &path)?.ok_or(Errno::ENOENT)?;
            let ino = st.inodes.ino(&path);
            if matches!(kind, Kind::File) {
                st.seen.insert(path);
            }
            fs.get_attr(&st, ino)
        })();
        match r {
            Ok(a) => reply.entry(&TTL, &a, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        let st = self.0.lock();
        match self.0.get_attr(&st, ino.0) {
            Ok(a) => reply.attr(&TTL, &a),
            Err(e) => reply.error(e),
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let ino = ino.0;
        let r = (|| {
            if let Some(size) = size {
                if fs.get_attr(&st, ino)?.kind == FileType::Directory {
                    return Err(Errno::EISDIR);
                }
                st.files.entry(ino).or_insert_with(OpenFile::clean);
                if size == 0 {
                    st.files.get_mut(&ino).expect("inserted").content = Content::Empty;
                } else if size != fs.current_size(&st, ino)? {
                    fs.to_staging(&mut st, ino)?;
                    if let Some(OpenFile { content: Content::Staging { file, len, dirty }, .. }) = st.files.get_mut(&ino) {
                        file.set_len(size).map_err(|e| io_errno(&e))?;
                        *len = size;
                        *dirty = true;
                    }
                }
                let of = st.files.get_mut(&ino).expect("inserted");
                of.modified = now_secs();
                if of.handles == 0 {
                    // `truncate` ohne offene Datei: gleich speichern.
                    let res = fs.finalize(&mut st, ino);
                    st.files.remove(&ino);
                    res?;
                }
            }
            if let Some(m) = mtime {
                let t = match m {
                    TimeOrNow::SpecificTime(t) => secs(t),
                    TimeOrNow::Now => now_secs(),
                };
                match st.files.get_mut(&ino) {
                    Some(of) if of.dirty() => of.mtime = Some(t),
                    _ => {
                        let path = st.inodes.path(ino).ok_or(Errno::ENOENT)?.to_owned();
                        fs.vault(|v| v.set_mtime(&path, t))?;
                        fs.index_changed();
                    }
                }
            }
            fs.get_attr(&st, ino)
        })();
        match r {
            Ok(a) => reply.attr(&TTL, &a),
            Err(e) => reply.error(e),
        }
    }

    fn mkdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, _mode: u32, _umask: u32, _owner: Owner, reply: ReplyEntry) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let path = fs.child(&st, parent, name)?;
            fs.require_dir(&st, parent_of(&path))?;
            if fs.kind_of(&st, &path)?.is_some() {
                return Err(Errno::EEXIST);
            }
            fs.vault(|v| v.mkdir(&path))?;
            fs.index_changed();
            let ino = st.inodes.ino(&path);
            fs.get_attr(&st, ino)
        })();
        match r {
            Ok(a) => reply.entry(&TTL, &a, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let path = fs.child(&st, parent, name)?;
            match fs.kind_of(&st, &path)? {
                Some(Kind::File) => fs.remove_path(&mut st, &path),
                Some(Kind::Dir) => Err(Errno::EISDIR),
                None => Err(Errno::ENOENT),
            }
        })();
        match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let path = fs.child(&st, parent, name)?;
            fs.require_dir(&st, &path)?;
            if !fs.dir_is_empty(&st, &path)? {
                return Err(Errno::ENOTEMPTY);
            }
            fs.remove_path(&mut st, &path)
        })();
        match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            if flags.contains(RenameFlags::RENAME_EXCHANGE) || flags.contains(RenameFlags::RENAME_WHITEOUT) {
                return Err(Errno::EINVAL);
            }
            let from = fs.child(&st, parent, name)?;
            let to = fs.child(&st, newparent, newname)?;
            if from == to {
                return Ok(());
            }
            if is_inside(&to, &from) {
                return Err(Errno::EINVAL);
            }
            let from_kind = fs.kind_of(&st, &from)?.ok_or(Errno::ENOENT)?;
            fs.require_dir(&st, parent_of(&to))?;
            if let Some(to_kind) = fs.kind_of(&st, &to)? {
                if flags.contains(RenameFlags::RENAME_NOREPLACE) {
                    return Err(Errno::EEXIST);
                }
                match (&from_kind, to_kind) {
                    (Kind::Dir, Kind::File) => return Err(Errno::ENOTDIR),
                    (Kind::File, Kind::Dir) => return Err(Errno::EISDIR),
                    (Kind::Dir, Kind::Dir) if !fs.dir_is_empty(&st, &to)? => return Err(Errno::ENOTEMPTY),
                    _ => {}
                }
                fs.remove_path(&mut st, &to)?;
            }
            if !st.pending.contains_key(&from) {
                fs.vault(|v| v.rename(&from, &to))?;
                fs.index_changed();
            }
            st.inodes.rename(&from, &to);
            let moved: Vec<(String, u64)> = st
                .pending
                .iter()
                .filter(|(k, _)| **k == from || is_inside(k, &from))
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            for (old, ino) in moved {
                st.pending.remove(&old);
                st.pending.insert(format!("{to}{}", &old[from.len()..]), ino);
            }
            if matches!(from_kind, Kind::File) {
                st.seen.insert(to);
            }
            Ok(())
        })();
        match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, _kill_suid_gid: bool, reply: ReplyOpen) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let ino = ino.0;
            if fs.get_attr(&st, ino)?.kind == FileType::Directory {
                return Err(Errno::EISDIR);
            }
            let fh = fs.open_handle(&mut st, ino);
            if flags.0 & libc::O_TRUNC != 0 && !matches!(flags.acc_mode(), OpenAccMode::O_RDONLY) {
                st.files.get_mut(&ino).expect("opened").content = Content::Empty;
            }
            Ok(fh)
        })();
        match r {
            Ok(fh) => reply.opened(FileHandle(fh), FopenFlags::empty()),
            Err(e) => reply.error(e),
        }
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        flags: i32,
        _kill_suid_gid: bool,
        _owner: Owner,
        reply: ReplyCreate,
    ) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let path = fs.child(&st, parent, name)?;
            fs.require_dir(&st, parent_of(&path))?;
            let existing = fs.kind_of(&st, &path)?;
            let ino = st.inodes.ino(&path);
            match existing {
                Some(_) if flags & libc::O_EXCL != 0 => return Err(Errno::EEXIST),
                Some(Kind::Dir) => return Err(Errno::EISDIR),
                Some(Kind::File) => {
                    let fh = fs.open_handle(&mut st, ino);
                    if flags & libc::O_TRUNC != 0 {
                        st.files.get_mut(&ino).expect("opened").content = Content::Empty;
                    }
                    return Ok((fs.get_attr(&st, ino)?, fh));
                }
                None => {}
            }
            st.pending.insert(path.clone(), ino);
            st.seen.insert(path);
            let fh = fs.open_handle(&mut st, ino);
            st.files.get_mut(&ino).expect("opened").content = Content::Empty;
            Ok((fs.get_attr(&st, ino)?, fh))
        })();
        match r {
            Ok((a, fh)) => reply.created(&TTL, &a, Generation(0), FileHandle(fh), FopenFlags::empty()),
            Err(e) => reply.error(e),
        }
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        match fs.read_at(&mut st, ino.0, offset, size as usize) {
            Ok(data) => reply.data(&data),
            Err(e) => reply.error(e),
        }
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        match fs.write_at(&mut st, ino.0, offset, data) {
            Ok(()) => reply.written(data.len() as u32),
            Err(e) => reply.error(e),
        }
    }

    fn flush(&self, _req: &Request, ino: INodeNo, _fh: FileHandle, _lock_owner: LockOwner, reply: ReplyEmpty) {
        let fs = &self.0;
        let mut st = fs.lock();
        match fs.finalize(&mut st, ino.0) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn fsync(&self, _req: &Request, ino: INodeNo, _fh: FileHandle, _datasync: bool, reply: ReplyEmpty) {
        let fs = &self.0;
        let mut st = fs.lock();
        let r = fs.finalize(&mut st, ino.0);
        drop(st);
        match r.and_then(|()| fs.commit_now()) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        let fs = &self.0;
        let mut st = fs.lock();
        let Some(ino) = st.handles.remove(&fh.0) else {
            return reply.error(Errno::EBADF);
        };
        let r = fs.finalize(&mut st, ino);
        if let Some(of) = st.files.get_mut(&ino) {
            of.handles = of.handles.saturating_sub(1);
            if of.handles == 0 {
                st.files.remove(&ino);
            }
        }
        match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn readdir(&self, _req: &Request, ino: INodeNo, _fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let fs = &self.0;
        fs.active();
        let mut st = fs.lock();
        let r = (|| {
            let dir = st.inodes.path(ino.0).ok_or(Errno::ENOENT)?.to_owned();
            let parent_ino = if dir.is_empty() { ROOT } else { st.inodes.ino(parent_of(&dir)) };
            let mut entries = vec![(ino.0, FileType::Directory, ".".to_owned()), (parent_ino, FileType::Directory, "..".to_owned())];
            let listed = fs.vault(|v| v.list(&dir))?;
            let mut names: HashSet<String> = HashSet::new();
            for e in listed {
                let path = join(&dir, &e.name);
                let kind = if e.is_dir { FileType::Directory } else { FileType::RegularFile };
                if !e.is_dir {
                    st.seen.insert(path.clone());
                }
                names.insert(e.name.clone());
                entries.push((st.inodes.ino(&path), kind, e.name));
            }
            let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
            let pending: Vec<(String, u64)> = st
                .pending
                .range(prefix.clone()..)
                .take_while(|(k, _)| k.starts_with(&prefix))
                .filter(|(k, _)| !k[prefix.len()..].contains('/'))
                .map(|(k, v)| (k[prefix.len()..].to_owned(), *v))
                .collect();
            for (name, ino) in pending {
                if !names.contains(&name) {
                    entries.push((ino, FileType::RegularFile, name));
                }
            }
            Ok(entries)
        })();
        match r {
            Ok(entries) => {
                for (i, (ino, kind, name)) in entries.into_iter().enumerate().skip(offset as usize) {
                    if reply.add(INodeNo(ino), (i + 1) as u64, kind, name) {
                        break;
                    }
                }
                reply.ok();
            }
            Err(e) => reply.error(e),
        }
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(self.0.storage_root.as_os_str().as_bytes()) else {
            return reply.error(Errno::EIO);
        };
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: gültiger, NUL-terminierter Pfad und ein beschreibbarer statvfs-Puffer.
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return reply.error(Errno::EIO);
        }
        reply.statfs(s.f_blocks, s.f_bfree, s.f_bavail, s.f_files, s.f_ffree, s.f_bsize as u32, 255, s.f_frsize as u32);
    }

    fn access(&self, _req: &Request, ino: INodeNo, _mask: AccessFlags, reply: ReplyEmpty) {
        let st = self.0.lock();
        match self.0.get_attr(&st, ino.0) {
            Ok(_) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn destroy(&mut self) {
        // Nach dem Sperren ist schon alles gespeichert (und der Tresor evtl. schon zu).
        if !self.0.closed.load(Ordering::SeqCst) {
            self.0.flush_all();
        }
    }
}

// ---- Einhängen -------------------------------------------------------------------------------

fn fusermount() -> Option<&'static str> {
    ["fusermount3", "fusermount"].into_iter().find(|b| {
        std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(b).is_file()))
    })
}

/// Lassen sich auf diesem System Laufwerke einhängen?
pub fn supported() -> bool {
    Path::new("/dev/fuse").exists() && fusermount().is_some()
}

fn unescape_mountinfo(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            out.push(u8::from_str_radix(&s[i + 1..i + 4], 8).unwrap_or(b'?'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Eingehängte mavinator-Laufwerke dieses Benutzers.
/// Eingehängte mavinator-Laufwerke dieses Benutzers: Einhängeordner und Gerätenummer.
fn our_mount_entries() -> Vec<(PathBuf, (u32, u32))> {
    let uid = unsafe { libc::getuid() };
    let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") else { return Vec::new() };
    info.lines()
        .filter_map(|l| {
            let (pre, post) = l.split_once(" - ")?;
            let mut post = post.split(' ');
            let fstype = post.next()?;
            let _source = post.next();
            let opts = post.next().unwrap_or("");
            if fstype != "fuse.mavinator" || !opts.split(',').any(|o| o == format!("user_id={uid}")) {
                return None;
            }
            let mut pre = pre.split(' ');
            let (major, minor) = pre.nth(2)?.split_once(':')?;
            let path = PathBuf::from(unescape_mountinfo(pre.nth(1)?));
            Some((path, (major.parse().ok()?, minor.parse().ok()?)))
        })
        .collect()
}

fn our_mounts() -> Vec<PathBuf> {
    our_mount_entries().into_iter().map(|(p, _)| p).collect()
}

/// Trennt die FUSE-Verbindung sofort (über fusectl) und hängt aus. Programme, die das Laufwerk
/// noch offen halten, bekommen dann „Transportendpunkt ist nicht verbunden“, und das Aushängen
/// muss nicht auf sie warten.
fn abort_and_unmount(mountpoint: &Path, dev: (u32, u32)) {
    // Nur, wenn unter dieser Nummer noch genau unser Laufwerk hängt (Nummern werden wiederverwendet).
    if !our_mount_entries().iter().any(|(p, d)| p == mountpoint && *d == dev) {
        return;
    }
    let id = (u64::from(dev.0) << 20) | u64::from(dev.1);
    if std::fs::write(format!("/sys/fs/fuse/connections/{id}/abort"), "1").is_ok() {
        // Eine getrennte Verbindung hängt fuser nicht mehr selbst aus.
        force_unmount(mountpoint);
    }
}

fn force_unmount(mountpoint: &Path) {
    if let Some(bin) = fusermount() {
        let _ = Command::new(bin).arg("-u").arg("-z").arg(mountpoint).status();
    }
}

/// Räumt Laufwerke abgestürzter Läufe weg („Transportendpunkt ist nicht verbunden“).
pub fn cleanup_stale_mounts() {
    for mp in our_mounts() {
        if let Err(e) = std::fs::metadata(&mp)
            && e.raw_os_error() == Some(libc::ENOTCONN)
        {
            force_unmount(&mp);
            let _ = std::fs::remove_dir(&mp);
        }
    }
}

fn clean_name(name: &str) -> String {
    let n: String = name.trim().chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '-' } else { c }).collect();
    let n = n.trim_start_matches('.').trim();
    if n.is_empty() { "Tresor".into() } else { n.chars().take(100).collect() }
}

/// Freier, leerer Ordner `base/name` (bzw. `name (2)` usw.).
fn prepare_mountpoint(base: &Path, name: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(base)?;
    // So, wie es in /proc/self/mountinfo steht (ohne symbolische Links).
    let base = &base.canonicalize()?;
    let mounted = our_mounts();
    let name = clean_name(name);
    for i in 1..100 {
        let candidate = base.join(if i == 1 { name.clone() } else { format!("{name} ({i})") });
        if mounted.contains(&candidate) {
            continue;
        }
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Leerer Ordner von früher? Dann wiederverwenden.
                if std::fs::read_dir(&candidate).is_ok_and(|mut d| d.next().is_none()) {
                    return Ok(candidate);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "kein freier Ordner zum Einhängen"))
}

/// Ein eingehängter Tresor. Aushängen mit [`Drive::unmount`] oder beim Freigeben.
pub struct Drive {
    shared: Arc<Shared>,
    session: Option<BackgroundSession>,
    committer: Option<JoinHandle<()>>,
    mountpoint: PathBuf,
    base: PathBuf,
    /// Gerätenummer der FUSE-Verbindung (zum Trennen beim Sperren).
    dev: Option<(u32, u32)>,
}

impl Drive {
    /// Hängt `vault` (Tresor-Ordner `storage_root`) als `base/name` ein.
    pub fn mount(vault: SharedVault, storage_root: &Path, base: &Path, name: &str) -> io::Result<Drive> {
        if !supported() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FUSE fehlt (Paket sys-fs/fuse bzw. fuse3 installieren).",
            ));
        }
        if vault.lock().map(|g| g.is_none()).unwrap_or(true) {
            return Err(io::Error::other("Der Tresor ist gesperrt."));
        }
        cleanup_stale_mounts();
        let mountpoint = prepare_mountpoint(base, name)?;
        let staging_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir);
        let now = Instant::now();
        let shared = Arc::new(Shared {
            vault,
            state: Mutex::new(State {
                inodes: Inodes::new(),
                files: HashMap::new(),
                handles: HashMap::new(),
                next_fh: 1,
                pending: BTreeMap::new(),
                seen: HashSet::new(),
            }),
            activity: Mutex::new(Activity { last: now, dirty_first: None, dirty_last: now }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            changes: AtomicU64::new(0),
            staging_dir,
            storage_root: storage_root.to_path_buf(),
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
        });
        let mut config = Config::default();
        config.mount_options = vec![
            MountOption::FSName(format!("mavinator:{}", clean_name(name))),
            MountOption::Subtype("mavinator".into()),
            MountOption::DefaultPermissions,
            MountOption::NoDev,
            MountOption::NoSuid,
            MountOption::NoAtime,
        ];
        let session = match fuser::spawn_mount(VaultFs(shared.clone()), &mountpoint, &config) {
            Ok(s) => s,
            Err(e) => {
                let _ = std::fs::remove_dir(&mountpoint);
                return Err(e);
            }
        };
        let dev = our_mount_entries().into_iter().find(|(p, _)| *p == mountpoint).map(|(_, d)| d);
        let c = shared.clone();
        let committer = std::thread::Builder::new().name("mavinator-commit".into()).spawn(move || c.committer())?;
        Ok(Drive { shared, session: Some(session), committer: Some(committer), mountpoint, base: base.to_path_buf(), dev })
    }

    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    /// Zählt Änderungen über das Laufwerk (zum Aktualisieren von Anzeigen).
    pub fn changes(&self) -> u64 {
        self.shared.changes.load(Ordering::Relaxed)
    }

    /// Zeitpunkt des letzten Zugriffs über das Laufwerk (für die automatische Sperre).
    pub fn last_activity(&self) -> Instant {
        self.shared.activity.lock().map(|a| a.last).unwrap_or_else(|_| Instant::now())
    }

    /// Noch eingehängt? (Kann z. B. über „Auswerfen“ im Dateimanager ausgehängt worden sein.)
    pub fn is_mounted(&self) -> bool {
        self.session.is_some() && our_mounts().contains(&self.mountpoint)
    }

    /// Anzahl gerade geöffneter Dateien.
    pub fn open_files(&self) -> usize {
        self.shared.lock().handles.len()
    }

    pub fn unmount(mut self) -> io::Result<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> io::Result<()> {
        let Some(session) = self.session.take() else { return Ok(()) };
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
        if let Some(t) = self.committer.take() {
            let _ = t.join();
        }
        // Alles speichern, danach nimmt das Laufwerk nichts mehr an.
        self.shared.close();
        // Hält noch ein Programm das Laufwerk offen (z. B. ein Dateimanager-Fenster), würde das
        // Aushängen sonst bis zu 5 s darauf warten.
        if let Some(dev) = self.dev {
            abort_and_unmount(&self.mountpoint, dev);
        }
        let result = match session.umount_and_join() {
            // Noch in Benutzung (z. B. ein Terminal steht im Ordner): ist trotzdem schon ausgehängt.
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => Ok(()),
            r => r,
        };
        let _ = std::fs::remove_dir(&self.mountpoint);
        let _ = std::fs::remove_dir(&self.base);
        let mut seen: HashSet<String> = std::mem::take(&mut self.shared.lock().seen);
        if let Ok(g) = self.shared.vault.lock()
            && let Some(v) = g.as_ref()
        {
            seen.extend(v.walk().filter(|(_, e)| matches!(e, Entry::File { .. })).map(|(p, _)| p.to_owned()));
        }
        thumbnails::forget(&self.mountpoint, seen);
        result
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inodes_follow_renames() {
        let mut i = Inodes::new();
        let a = i.ino("a");
        let ab = i.ino("a/b");
        let abc = i.ino("a/b/c");
        let other = i.ino("ab");
        i.rename("a", "x");
        assert_eq!(i.path(a), Some("x"));
        assert_eq!(i.path(ab), Some("x/b"));
        assert_eq!(i.path(abc), Some("x/b/c"));
        assert_eq!(i.path(other), Some("ab"));
        i.detach("x/b");
        assert_eq!(i.path(ab), None);
        assert_eq!(i.path(abc), None);
        assert_eq!(i.path(a), Some("x"));
        assert_eq!(i.ino("x"), a);
    }

    #[test]
    fn mountinfo_escapes() {
        assert_eq!(unescape_mountinfo("/home/a\\040b/Tresore/Privat"), "/home/a b/Tresore/Privat");
        assert_eq!(clean_name(" .Geheim/Sachen "), "Geheim-Sachen");
        assert_eq!(clean_name("..."), "Tresor");
    }

    #[test]
    fn uri_like_glib() {
        // Erwartung von `gio info` (GLib) für denselben Pfad.
        assert_eq!(
            thumbnails::file_uri(Path::new("/tmp/x/Verträge #1 [alt];(x) ~a+b@c=d.txt")),
            "file:///tmp/x/Vertr%C3%A4ge%20%231%20%5Balt%5D%3B(x)%20~a+b@c=d.txt"
        );
    }
}
