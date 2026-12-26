//! The encrypted index: folder tree, file names, sizes, times and blob ids.
//!
//! Every change writes a new generation `index/<generation>.idx` (never overwriting an existing
//! file) and keeps the previous ones, so a crash or a half-copied backup still leaves a readable
//! index. On open, the newest generation that decrypts wins.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::blob::{self, BlobId};
use crate::crypto::{self, KEY_LEN, encode_parts};
use crate::error::{Error, Result};
use crate::paths;
use crate::storage::Storage;

const DIR: &str = "index";
const MAGIC: &[u8; 4] = b"MVIX";
const VERSION: u8 = 1;
/// How many generations to keep.
const KEEP: u64 = 3;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    Dir { mtime: u64 },
    File {
        size: u64,
        mtime: u64,
        #[serde(with = "blob::id_hex")]
        blob: BlobId,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Index {
    pub generation: u64,
    /// Keyed by normalized path. The root folder is implicit.
    pub entries: BTreeMap<String, Entry>,
}

fn file_name(generation: u64) -> String {
    format!("{DIR}/{generation:020}.idx")
}

fn aad(vault_id: &[u8], generation: u64) -> Vec<u8> {
    encode_parts(&[b"mavinator/v1/index", vault_id, &generation.to_be_bytes()])
}

fn generations(storage: &dyn Storage) -> Result<Vec<u64>> {
    let mut gens: Vec<u64> = storage
        .list(DIR)?
        .iter()
        .filter_map(|n| n.strip_suffix(".idx"))
        .filter(|n| n.len() == 20)
        .filter_map(|n| n.parse().ok())
        .collect();
    gens.sort_unstable();
    Ok(gens)
}

pub struct Loaded {
    pub index: Index,
    /// Newer generations that could not be read (e.g. interrupted write).
    pub skipped: Vec<u64>,
}

impl Index {
    pub fn load(storage: &dyn Storage, key: &[u8; KEY_LEN], vault_id: &[u8]) -> Result<Loaded> {
        let gens = generations(storage)?;
        let mut skipped = Vec::new();
        for &g in gens.iter().rev() {
            match Self::load_generation(storage, key, vault_id, g) {
                Ok(index) => return Ok(Loaded { index, skipped }),
                Err(_) => skipped.push(g),
            }
        }
        Err(Error::corrupt(if gens.is_empty() {
            "no index found"
        } else {
            "no index generation is readable"
        }))
    }

    fn load_generation(storage: &dyn Storage, key: &[u8; KEY_LEN], vault_id: &[u8], g: u64) -> Result<Index> {
        let data = storage.read(&file_name(g))?;
        if data.len() < 5 || &data[..4] != MAGIC || data[4] != VERSION {
            return Err(Error::corrupt("index header"));
        }
        let pt = crypto::open(key, &aad(vault_id, g), &data[5..])?;
        let index: Index = serde_json::from_slice(&pt).map_err(|_| Error::corrupt("index content"))?;
        if index.generation != g {
            return Err(Error::corrupt("index generation"));
        }
        // Decrypting proves that the author knew the key, not that they meant well: a vault
        // received from someone else can contain any path.
        if index.entries.keys().any(|p| p.is_empty() || paths::normalize(p).ok().as_ref() != Some(p)) {
            return Err(Error::corrupt("index path"));
        }
        Ok(index)
    }

    /// Writes this index as generation `self.generation` and prunes old generations.
    pub fn save(&self, storage: &dyn Storage, key: &[u8; KEY_LEN], vault_id: &[u8]) -> Result<()> {
        let json = zeroize::Zeroizing::new(
            serde_json::to_vec(self).map_err(|e| Error::corrupt(e.to_string()))?,
        );
        let mut data = Vec::with_capacity(json.len() + 64);
        data.extend_from_slice(MAGIC);
        data.push(VERSION);
        data.extend_from_slice(&crypto::seal(key, &aad(vault_id, self.generation), &json)?);
        let mut f = storage.create(&file_name(self.generation))?;
        f.write_all(&data)?;
        f.commit()?;
        for g in generations(storage)? {
            if g + KEEP <= self.generation {
                let _ = storage.remove(&file_name(g));
            }
        }
        Ok(())
    }

    /// Next free generation number (also accounts for unreadable newer files).
    pub fn next_generation(&self, storage: &dyn Storage) -> Result<u64> {
        let max_on_disk = generations(storage)?.last().copied().unwrap_or(0);
        Ok(self.generation.max(max_on_disk) + 1)
    }
}

use std::io::Write as _;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::FsStorage;

    const KEY: [u8; KEY_LEN] = [7; KEY_LEN];
    const BLOB: &str = "3fa90000000000000000000000000001";

    /// Stores an index with a single file, correctly encrypted but with content of our choice.
    fn store(s: &dyn Storage, generation: u64, path: &str, blob: &str) {
        let json = serde_json::json!({
            "generation": generation,
            "entries": { path: { "type": "file", "size": 1, "mtime": 2, "blob": blob } },
        });
        let mut data = [&MAGIC[..], &[VERSION]].concat();
        data.extend(crypto::seal(&KEY, &aad(b"id", generation), json.to_string().as_bytes()).unwrap());
        s.replace(&file_name(generation), &data).unwrap();
    }

    #[test]
    fn rejects_entries_that_no_vault_writes() {
        let bad = [
            ("../a", BLOB),
            ("a/../b", BLOB),
            ("/a", BLOB),
            ("a//b", BLOB),
            ("a\\b", BLOB),
            ("", BLOB),
            ("a", ""),
            ("a", "é"),
            ("a", "../../../vault.json"),
            ("a", "D:Backup/vault.json"),
            ("a", "3FA90000000000000000000000000001"),
        ];
        for (path, blob) in bad {
            let dir = tempfile::tempdir().unwrap();
            let s = FsStorage::new(dir.path());
            store(&s, 1, path, blob);
            assert!(Index::load(&s, &KEY, b"id").is_err(), "{path:?} {blob:?}");
            // An older, valid generation is still used, and the bad one is reported.
            store(&s, 2, "good", BLOB);
            store(&s, 3, path, blob);
            let l = Index::load(&s, &KEY, b"id").unwrap();
            assert_eq!((l.index.generation, l.skipped), (2, vec![3]));
        }
    }

    #[test]
    fn text_format_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let s = FsStorage::new(dir.path());
        // A colon is a normal character on Linux; such vaults must stay readable everywhere.
        store(&s, 1, "docs/12:30.txt", BLOB);
        let index = Index::load(&s, &KEY, b"id").unwrap().index;
        let json = serde_json::to_string(&index).unwrap();
        assert_eq!(
            json,
            format!(r#"{{"generation":1,"entries":{{"docs/12:30.txt":{{"type":"file","size":1,"mtime":2,"blob":"{BLOB}"}}}}}}"#)
        );
    }
}
