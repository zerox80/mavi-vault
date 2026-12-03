//! Logical paths inside the vault: `/`-separated, no leading or trailing slash, root is `""`.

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
}
