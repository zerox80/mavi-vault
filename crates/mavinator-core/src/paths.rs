//! Logical paths inside the vault: `/`-separated, no leading or trailing slash, root is `""`.

use std::path::{Component, Path};

use crate::error::{Error, Result};

pub fn normalize(p: &str) -> Result<String> {
    let mut parts = Vec::new();
    for c in p.split('/') {
        match c {
            "" => {}
            "." | ".." => return Err(Error::InvalidPath(p.to_owned())),
            c if c.contains(['\0', '\\']) => return Err(Error::InvalidPath(p.to_owned())),
            c => parts.push(c),
        }
    }
    Ok(parts.join("/"))
}

pub fn parent(p: &str) -> Option<&str> {
    if p.is_empty() {
        return None;
    }
    Some(p.rsplit_once('/').map(|(a, _)| a).unwrap_or(""))
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

/// Checks that `name` is exactly one plain file name on this computer and returns it. Only then
/// is it safe to append it to a local folder: vaults move between systems, and a harmless name
/// from Linux such as `C:` replaces the whole path when it is appended on Windows.
pub fn local_name(name: &str) -> Result<&str> {
    let mut parts = Path::new(name).components();
    let plain = matches!((parts.next(), parts.next()), (Some(Component::Normal(c)), None) if c == name);
    if !plain || name.contains('\0') || (cfg!(windows) && !is_windows_name(name)) {
        return Err(Error::InvalidPath(name.to_owned()));
    }
    Ok(name)
}

/// Does Windows take `name` literally, as an ordinary file?
fn is_windows_name(name: &str) -> bool {
    // Trailing dots and spaces are silently dropped, so the name would mean a different file.
    if name.ends_with(['.', ' ']) || name.contains(|c: char| c < ' ' || r#"<>:"/\|?*"#.contains(c)) {
        return false;
    }
    // Devices are reserved in every folder and with any extension (`NUL.txt`).
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !port.is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

/// True if `p` lies inside folder `dir` (at any depth).
pub fn is_inside(p: &str, dir: &str) -> bool {
    if dir.is_empty() {
        return !p.is_empty();
    }
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        assert_eq!(normalize("/a//b/").unwrap(), "a/b");
        assert_eq!(normalize("").unwrap(), "");
        assert!(normalize("a/../b").is_err());
        assert!(normalize("a\\b").is_err());
        assert_eq!(parent("a/b"), Some("a"));
        assert_eq!(parent("a"), Some(""));
        assert_eq!(parent(""), None);
        assert!(is_inside("a/b", "a"));
        assert!(!is_inside("ab", "a"));
        assert!(is_inside("x", ""));
    }

    #[test]
    fn local_names_are_single_plain_names() {
        for ok in ["a", "a b.txt", ".hidden", "ü", "..a", "console.txt"] {
            assert_eq!(local_name(ok).unwrap(), ok);
        }
        for bad in ["", ".", "..", "/", "a/b", "/a", "a/", "a\0b"] {
            assert!(local_name(bad).is_err(), "{bad:?}");
        }
        // Legal on Linux; on Windows each of them means something other than a file of that name.
        for name in ["C:", "C:evil.dll", "file.txt:stream", "NUL"] {
            assert_eq!(local_name(name).is_err(), cfg!(windows), "{name:?}");
        }
    }

    #[test]
    fn knows_windows_names() {
        for ok in ["a.txt", ".a", "nullable", "COM", "COM10", "com1x.txt", "ü"] {
            assert!(is_windows_name(ok), "{ok:?}");
        }
        for bad in ["C:", "C:a", "a:b", "a\\b", "a?", "a\n", "a.", "a ", ".. ", "nul", "NUL.txt", "nul .txt", "com1", "LPT9.log", "COM¹"] {
            assert!(!is_windows_name(bad), "{bad:?}");
        }
    }
}
