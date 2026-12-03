//! Dateimanager legen Vorschaubilder unverschlüsselt in `~/.cache/thumbnails` ab, benannt nach
//! dem MD5 der Datei-URI (freedesktop.org Thumbnail Managing Standard). Beim Sperren löschen wir
//! die Vorschaubilder aller Dateien, die über das Laufwerk sichtbar waren.

use std::path::{Path, PathBuf};

use md5::{Digest, Md5};

fn cache_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_CACHE_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache"))
}

/// `file://`-URI wie GLibs `g_filename_to_uri` (danach richten sich die Vorschaubild-Namen).
pub(crate) fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

pub(crate) fn forget(mountpoint: &Path, rel_paths: impl IntoIterator<Item = String>) {
    let Some(root) = cache_dir().map(|c| c.join("thumbnails")) else { return };
    let Ok(top) = std::fs::read_dir(&root) else { return };
    // normal/, large/, x-large/, xx-large/ und fail/<programm>/
    let mut dirs = Vec::new();
    for e in top.flatten() {
        if e.file_name() == "fail" {
            if let Ok(rd) = std::fs::read_dir(e.path()) {
                dirs.extend(rd.flatten().map(|f| f.path()));
            }
        } else {
            dirs.push(e.path());
        }
    }
    for rel in rel_paths {
        let uri = file_uri(&mountpoint.join(&rel));
        let name = format!("{}.png", hex(&Md5::digest(uri.as_bytes())));
        for d in &dirs {
            let _ = std::fs::remove_file(d.join(&name));
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
