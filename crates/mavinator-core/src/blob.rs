//! Encrypted file contents. One blob per file version, split into 64 KiB chunks so that files of
//! any size can be streamed with constant memory.
//!
//! Layout: `header (24 bytes) || chunk_0 || chunk_1 || …`
//! - header: `"MVBL" || version=1 || log2(chunk size)=16 || 0x0000 || blob id (16 bytes)`
//! - chunk:  `nonce (24) || XChaCha20-Poly1305(plaintext ≤ 64 KiB) || tag (16)`
//! - associated data per chunk: `header || chunk index (u64 BE) || last-chunk flag (u8)`.
//!   This binds every chunk to its blob and position and detects reordering and truncation.

use std::io::{self, Read, Write};

use zeroize::Zeroizing;

use crate::crypto::{self, KEY_LEN, NONCE_LEN, SEAL_OVERHEAD, TAG_LEN};
use crate::error::{Error, Result};

const MAGIC: &[u8; 4] = b"MVBL";
const VERSION: u8 = 1;
const CHUNK_LOG2: u8 = 16;
pub const CHUNK: usize = 1 << CHUNK_LOG2;
pub const HEADER_LEN: usize = 24;
const FULL_CHUNK_CT: usize = NONCE_LEN + CHUNK + TAG_LEN;

pub type BlobId = [u8; 16];

pub fn storage_path(id: &str) -> String {
    format!("blobs/{}/{}", &id[..2], id)
}

fn header(id: &BlobId) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..4].copy_from_slice(MAGIC);
    h[4] = VERSION;
    h[5] = CHUNK_LOG2;
    h[8..].copy_from_slice(id);
    h
}

fn chunk_aad(header: &[u8; HEADER_LEN], index: u64, last: bool) -> [u8; HEADER_LEN + 9] {
    let mut a = [0u8; HEADER_LEN + 9];
    a[..HEADER_LEN].copy_from_slice(header);
    a[HEADER_LEN..HEADER_LEN + 8].copy_from_slice(&index.to_be_bytes());
    a[HEADER_LEN + 8] = u8::from(last);
    a
}

/// Reads until `buf` is full or the reader is exhausted.
fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Encrypts everything from `src` into `dst`. Returns the plaintext length.
pub fn encrypt(key: &[u8; KEY_LEN], id: &BlobId, src: &mut dyn Read, dst: &mut dyn Write) -> Result<u64> {
    let hdr = header(id);
    dst.write_all(&hdr)?;
    let mut cur = Zeroizing::new(vec![0u8; CHUNK]);
    let mut next = Zeroizing::new(vec![0u8; CHUNK]);
    let mut cur_len = read_full(src, &mut cur)?;
    let mut index = 0u64;
    let mut total = 0u64;
    loop {
        // A short read means end of input. A full chunk is last only if nothing follows it.
        let next_len = if cur_len < CHUNK { 0 } else { read_full(src, &mut next)? };
        let last = cur_len < CHUNK || next_len == 0;
        let ct = crypto::seal(key, &chunk_aad(&hdr, index, last), &cur[..cur_len])?;
        dst.write_all(&ct)?;
        total += cur_len as u64;
        if last {
            return Ok(total);
        }
        std::mem::swap(&mut cur, &mut next);
        cur_len = next_len;
        index += 1;
    }
}

/// Decrypts a blob of `ct_len` bytes from `src` into `dst`. Returns the plaintext length.
/// Every chunk is authenticated before it is written out; on error, `dst` may contain a prefix
/// of the file, which the caller must discard.
pub fn decrypt(
    key: &[u8; KEY_LEN],
    id: &BlobId,
    src: &mut dyn Read,
    ct_len: u64,
    dst: &mut dyn Write,
) -> Result<u64> {
    let min = (HEADER_LEN + SEAL_OVERHEAD) as u64;
    if ct_len < min {
        return Err(Error::corrupt("Datenblock zu kurz"));
    }
    let mut hdr = [0u8; HEADER_LEN];
    src.read_exact(&mut hdr)?;
    if hdr != header(id) {
        return Err(Error::corrupt("Datenblock-Kopf passt nicht (falsche Datei oder Version)"));
    }
    let body = ct_len - HEADER_LEN as u64;
    let full = FULL_CHUNK_CT as u64;
    let chunks = body.div_ceil(full);
    let last_len = body - (chunks - 1) * full;
    if last_len < SEAL_OVERHEAD as u64 {
        return Err(Error::corrupt("Datenblock abgeschnitten"));
    }
    let mut buf = vec![0u8; FULL_CHUNK_CT];
    let mut total = 0u64;
    for i in 0..chunks {
        let last = i == chunks - 1;
        let len = if last { last_len as usize } else { FULL_CHUNK_CT };
        src.read_exact(&mut buf[..len])?;
        let pt = crypto::open(key, &chunk_aad(&hdr, i, last), &buf[..len])?;
        dst.write_all(&pt)?;
        total += pt.len() as u64;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(len: usize) {
        let key = [7u8; 32];
        let id = [1u8; 16];
        let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
        let mut ct = Vec::new();
        assert_eq!(encrypt(&key, &id, &mut data.as_slice(), &mut ct).unwrap(), len as u64);
        let mut out = Vec::new();
        decrypt(&key, &id, &mut ct.as_slice(), ct.len() as u64, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn roundtrips_at_chunk_boundaries() {
        for len in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK, 3 * CHUNK + 5] {
            roundtrip(len);
        }
    }

    #[test]
    fn detects_truncation_at_chunk_boundary() {
        let key = [7u8; 32];
        let id = [1u8; 16];
        let data = vec![0u8; 2 * CHUNK + 10];
        let mut ct = Vec::new();
        encrypt(&key, &id, &mut data.as_slice(), &mut ct).unwrap();
        let cut = HEADER_LEN + FULL_CHUNK_CT * 2;
        let mut out = Vec::new();
        assert!(decrypt(&key, &id, &mut &ct[..cut], cut as u64, &mut out).is_err());
    }

    #[test]
    fn detects_wrong_blob_id_and_bitflips() {
        let key = [7u8; 32];
        let data = vec![5u8; 1000];
        let mut ct = Vec::new();
        encrypt(&key, &[1; 16], &mut data.as_slice(), &mut ct).unwrap();
        let mut out = Vec::new();
        assert!(decrypt(&key, &[2; 16], &mut ct.as_slice(), ct.len() as u64, &mut out).is_err());
        let mut bad = ct.clone();
        bad[HEADER_LEN + 30] ^= 1;
        assert!(decrypt(&key, &[1; 16], &mut bad.as_slice(), bad.len() as u64, &mut out).is_err());
    }
}
