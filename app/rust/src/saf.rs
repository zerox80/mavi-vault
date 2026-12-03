//! Tresore auf USB-Laufwerken und SD-Karten unter Android.
//!
//! Android gibt Apps für solche Laufwerke keine Pfade, nur Dokument-URIs (Storage Access
//! Framework). Ordner anlegen, auflisten, löschen und umbenennen erledigt deshalb die Java-Seite
//! (`Saf.kt`), aufgerufen über JNI. Dateiinhalte liest und schreibt Rust selbst über die
//! Dateideskriptoren, die sie liefert – das ist genauso schnell wie mit Pfaden.
//!
//! Ein Ort ist die Dokument-URI des Tresor-Ordners (`content://…/tree/…/document/…`).

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::FileExt;
use std::sync::OnceLock;

use jni::errors::Error as JniError;
use jni::objects::{GlobalRef, JClass, JObject, JObjectArray, JString, JValue, JValueOwned};
use jni::{JNIEnv, JavaVM};
use mavinator_core::{RandomRead, Storage, StorageFile};

static JAVA: OnceLock<(JavaVM, GlobalRef)> = OnceLock::new();

/// Von `Saf.init` aufgerufen, sobald die App startet: merkt sich die Java-VM und die Klasse.
#[no_mangle]
pub extern "system" fn Java_de_mavinator_mavinator_Saf_nativeInit(env: JNIEnv, class: JClass) {
    if JAVA.get().is_some() {
        return;
    }
    if let (Ok(vm), Ok(class)) = (env.get_java_vm(), env.new_global_ref(class)) {
        let _ = JAVA.set((vm, class));
    }
}

/// Ruft `f` mit einer JNI-Umgebung und der Klasse `Saf` auf. Java-Ausnahmen werden zu
/// io::Error (FileNotFoundException → NotFound, SafExists → AlreadyExists).
fn call<T>(f: impl FnOnce(&mut JNIEnv, &JClass) -> Result<T, JniError>) -> io::Result<T> {
    let (vm, class) = JAVA.get().ok_or_else(|| io::Error::other("Android-Speicherzugriff ist nicht bereit"))?;
    // Die Threads des Rust-Pools leben so lange wie die App; einmal anmelden genügt.
    let mut env = vm.attach_current_thread_permanently().map_err(|e| io::Error::other(e.to_string()))?;
    let class: &JClass = class.as_obj().into();
    // Eigener Rahmen, damit lokale Java-Referenzen nach jedem Aufruf freigegeben werden.
    let r = env.with_local_frame(16, |env| -> Result<io::Result<T>, JniError> {
        Ok(match f(env, class) {
            Ok(v) => Ok(v),
            Err(JniError::JavaException) => Err(take_exception(env)),
            Err(e) => Err(io::Error::other(e.to_string())),
        })
    });
    match r {
        Ok(r) => r,
        Err(e) => Err(io::Error::other(e.to_string())),
    }
}

fn take_exception(env: &mut JNIEnv) -> io::Error {
    let Ok(ex) = env.exception_occurred() else {
        return io::Error::other("Fehler beim Android-Speicherzugriff");
    };
    let _ = env.exception_clear();
    let text = env
        .call_method(&ex, "toString", "()Ljava/lang/String;", &[])
        .and_then(|v| v.l())
        .and_then(|o| env.get_string(&JString::from(o)).map(String::from))
        .unwrap_or_else(|_| "Fehler beim Android-Speicherzugriff".into());
    let kind = if text.starts_with("java.io.FileNotFoundException") {
        io::ErrorKind::NotFound
    } else if text.starts_with("de.mavinator.mavinator.SafExists") {
        io::ErrorKind::AlreadyExists
    } else if text.starts_with("java.lang.SecurityException") {
        io::ErrorKind::PermissionDenied
    } else {
        io::ErrorKind::Other
    };
    io::Error::new(kind, text)
}

fn jstr<'a>(env: &mut JNIEnv<'a>, s: &str) -> Result<JObject<'a>, JniError> {
    Ok(env.new_string(s)?.into())
}

const S: &str = "Ljava/lang/String;";

/// Ruft eine statische Methode `name(base, rel[, extra])` auf.
fn call_static<'a>(
    env: &mut JNIEnv<'a>,
    class: &JClass,
    name: &str,
    sig: &str,
    base: &str,
    rel: &str,
    extra: Option<&JObject>,
) -> Result<JValueOwned<'a>, JniError> {
    let b = jstr(env, base)?;
    let r = jstr(env, rel)?;
    let mut args = vec![JValue::Object(&b), JValue::Object(&r)];
    if let Some(x) = extra {
        args.push(JValue::Object(x));
    }
    env.call_static_method(class, name, sig, &args)
}

fn open_fd(base: &str, rel: &str, mode: &str) -> io::Result<File> {
    let fd = call(|env, class| {
        let m = jstr(env, mode)?;
        call_static(env, class, "open", &format!("({S}{S}{S})I"), base, rel, Some(&m))?.i()
    })?;
    // SAFETY: Die Java-Seite hat den Deskriptor mit detachFd() abgegeben; er gehört jetzt uns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn create_fd(base: &str, rel: &str) -> io::Result<File> {
    let fd = call(|env, class| call_static(env, class, "create", &format!("({S}{S})I"), base, rel, None)?.i())?;
    // SAFETY: wie in open_fd.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn remove(base: &str, rel: &str) -> io::Result<()> {
    call(|env, class| call_static(env, class, "remove", &format!("({S}{S})V"), base, rel, None)?.v())
}

/// Legt einen Ordner an (samt Zwischenordnern), falls es ihn noch nicht gibt.
pub fn mkdir(base: &str, rel: &str) -> io::Result<()> {
    call(|env, class| call_static(env, class, "mkdir", &format!("({S}{S})V"), base, rel, None)?.v())
}

/// Gibt es diese Datei bzw. diesen Ordner?
pub fn exists(base: &str, rel: &str) -> io::Result<bool> {
    call(|env, class| call_static(env, class, "exists", &format!("({S}{S})Z"), base, rel, None)?.z())
}

/// Löscht eine Datei oder einen Ordner samt Inhalt.
pub fn remove_all(base: &str, rel: &str) -> io::Result<()> {
    remove(base, rel)
}

/// Ort eines Unterordners.
pub fn child(base: &str, rel: &str) -> io::Result<String> {
    call(|env, class| {
        let b = jstr(env, base)?;
        let r = jstr(env, rel)?;
        let o = env
            .call_static_method(class, "child", format!("({S}{S}){S}"), &[JValue::Object(&b), JValue::Object(&r)])?
            .l()?;
        Ok(env.get_string(&JString::from(o))?.into())
    })
}

pub fn list(base: &str, rel: &str) -> io::Result<Vec<String>> {
    call(|env, class| {
        let b = jstr(env, base)?;
        let r = jstr(env, rel)?;
        let arr = env
            .call_static_method(class, "list", format!("({S}{S})[{S}"), &[JValue::Object(&b), JValue::Object(&r)])?
            .l()?;
        let arr = JObjectArray::from(arr);
        let n = env.get_array_length(&arr)?;
        let mut names = Vec::with_capacity(n as usize);
        for i in 0..n {
            let o = env.get_object_array_element(&arr, i)?;
            names.push(env.get_string(&JString::from(o))?.into());
        }
        Ok(names)
    })
}

fn replace(base: &str, rel: &str, data: &[u8]) -> io::Result<()> {
    call(|env, class| {
        let bytes: JObject = env.byte_array_from_slice(data)?.into();
        call_static(env, class, "replace", &format!("({S}{S}[B)V"), base, rel, Some(&bytes))?.v()
    })
}

/// Tresor-Ordner, erreichbar über eine Dokument-URI.
pub struct SafStorage {
    base: String,
}

impl SafStorage {
    pub fn new(base: impl Into<String>) -> Self {
        Self { base: base.into() }
    }

    /// Prüft und normalisiert einen relativen Pfad (wie `FsStorage`).
    fn rel(path: &str) -> io::Result<String> {
        let mut parts = Vec::new();
        for c in path.split('/').filter(|c| !c.is_empty()) {
            if c == "." || c == ".." || c.contains('\\') {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "ungültiger Speicherpfad"));
            }
            parts.push(c);
        }
        Ok(parts.join("/"))
    }
}

struct SafRandom {
    file: File,
    len: u64,
}

impl RandomRead for SafRandom {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.read_exact_at(buf, offset)
    }

    fn len(&self) -> u64 {
        self.len
    }
}

struct SafFile {
    writer: Option<BufWriter<File>>,
    base: String,
    rel: String,
}

impl Write for SafFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.as_mut().expect("not committed").write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.as_mut().expect("not committed").flush()
    }
}

impl StorageFile for SafFile {
    fn commit(mut self: Box<Self>) -> io::Result<()> {
        let w = self.writer.take().expect("committed once");
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()
    }
}

impl Drop for SafFile {
    fn drop(&mut self) {
        if let Some(w) = self.writer.take() {
            drop(w);
            let _ = remove(&self.base, &self.rel);
        }
    }
}

impl Storage for SafStorage {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let mut f = open_fd(&self.base, &Self::rel(path)?, "r")?;
        let mut data = Vec::new();
        f.read_to_end(&mut data)?;
        Ok(data)
    }

    fn open(&self, path: &str) -> io::Result<(Box<dyn Read + Send>, u64)> {
        let f = open_fd(&self.base, &Self::rel(path)?, "r")?;
        let len = f.metadata()?.len();
        Ok((Box::new(BufReader::with_capacity(256 * 1024, f)), len))
    }

    fn open_random(&self, path: &str) -> io::Result<Box<dyn RandomRead>> {
        let file = open_fd(&self.base, &Self::rel(path)?, "r")?;
        let len = file.metadata()?.len();
        Ok(Box::new(SafRandom { file, len }))
    }

    fn create(&self, path: &str) -> io::Result<Box<dyn StorageFile>> {
        let rel = Self::rel(path)?;
        let f = create_fd(&self.base, &rel)?;
        Ok(Box::new(SafFile { writer: Some(BufWriter::with_capacity(256 * 1024, f)), base: self.base.clone(), rel }))
    }

    fn replace(&self, path: &str, data: &[u8]) -> io::Result<()> {
        replace(&self.base, &Self::rel(path)?, data)
    }

    fn remove(&self, path: &str) -> io::Result<()> {
        remove(&self.base, &Self::rel(path)?)
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let mut names = list(&self.base, &Self::rel(dir)?)?;
        names.sort();
        Ok(names)
    }
}
