//! The encrypted index: folder tree, file names, sizes, times and blob ids.
//!
//! Every change writes a new generation `index/<generation>.idx` (never overwriting an existing
//! file) and keeps the previous ones, so a crash or a half-copied backup still leaves a readable
//! index. On open, the newest generation that decrypts wins.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::crypto::{self, KEY_LEN, encode_parts};
use crate::error::{Error, Result};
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
    File { size: u64, mtime: u64, blob: String },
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
            "kein Index gefunden"
        } else {
            "keine Index-Generation ist lesbar"
        }))
    }

    fn load_generation(storage: &dyn Storage, key: &[u8; KEY_LEN], vault_id: &[u8], g: u64) -> Result<Index> {
        let data = storage.read(&file_name(g))?;
        if data.len() < 5 || &data[..4] != MAGIC || data[4] != VERSION {
            return Err(Error::corrupt("Index-Kopf"));
        }
        let pt = crypto::open(key, &aad(vault_id, g), &data[5..])?;
        let index: Index = serde_json::from_slice(&pt).map_err(|_| Error::corrupt("Index-Inhalt"))?;
        if index.generation != g {
            return Err(Error::corrupt("Index-Generation"));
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
