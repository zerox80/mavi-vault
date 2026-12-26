//! Encrypted file contents. One blob per file version, split into 64 KiB chunks so that files of
//! any size can be streamed with constant memory.
//!
//! Layout: `header (24 bytes) || chunk_0 || chunk_1 || …`
//! - header: `"MVBL" || version=1 || log2(chunk size)=16 || 0x0000 || blob id (16 bytes)`
//! - chunk:  `nonce (24) || XChaCha20-Poly1305(plaintext ≤ 64 KiB) || tag (16)`
//! - associated data per chunk: `header || chunk index (u64 BE) || last-chunk flag (u8)`.
//!   This binds every chunk to its blob and position and detects reordering and truncation.

use std::io::{Read, Write};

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

/// Takes the id, not its text form: whatever ends up here can only ever name a data block.
pub fn storage_path(id: &BlobId) -> String {
    let id = hex::encode(id);
    format!("blobs/{}/{id}", &id[..2])
}

/// Reads an id in its text form: exactly 32 lowercase hex digits.
pub fn parse_id(s: &str) -> Result<BlobId> {
    let id = hex::decode(s).ok().and_then(|v| BlobId::try_from(v).ok());
    // The comparison rules out capitals, which `hex::decode` accepts too.
    id.filter(|id| hex::encode(id) == s).ok_or_else(|| Error::corrupt("blob id"))
}

/// The id as text in the index.
pub mod id_hex {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::BlobId;

    pub fn serialize<S: Serializer>(id: &BlobId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(id))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BlobId, D::Error> {
        super::parse_id(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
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
#[cfg(test)]
fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Streaming encryption: data can be pushed in pieces of any size. A full chunk is only written
/// once more data follows, so that the last chunk can be flagged as such in [`Encryptor::finish`].
pub struct Encryptor<W: Write> {
    key: Zeroizing<[u8; KEY_LEN]>,
    hdr: [u8; HEADER_LEN],
    out: W,
    /// Plaintext of the current chunk. Capacity is fixed at `CHUNK`, so it never reallocates
    /// (which would leave plaintext copies in freed memory).
    buf: Zeroizing<Vec<u8>>,
    index: u64,
    total: u64,
}

impl<W: Write> Encryptor<W> {
    pub fn new(key: &[u8; KEY_LEN], id: &BlobId, mut out: W) -> Result<Self> {
        let hdr = header(id);
        out.write_all(&hdr)?;
        Ok(Self { key: Zeroizing::new(*key), hdr, out, buf: Zeroizing::new(Vec::with_capacity(CHUNK)), index: 0, total: 0 })
    }

    /// Plaintext bytes pushed so far.
    pub fn len(&self) -> u64 {
        self.total + self.buf.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn push(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            if self.buf.len() == CHUNK {
                self.seal_chunk(false)?;
            }
            let take = (CHUNK - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
        Ok(())
    }

    fn seal_chunk(&mut self, last: bool) -> Result<()> {
        let ct = crypto::seal(&self.key, &chunk_aad(&self.hdr, self.index, last), &self.buf)?;
        self.out.write_all(&ct)?;
        self.total += self.buf.len() as u64;
        self.buf.clear();
        self.index += 1;
        Ok(())
    }

    /// Writes the last chunk (possibly empty) and returns the output and the plaintext length.
    pub fn finish(mut self) -> Result<(W, u64)> {
        self.seal_chunk(true)?;
        let total = self.total;
        Ok((self.out, total))
    }
}

/// Encrypts everything from `src` into `dst`. Returns the plaintext length.
#[cfg(test)]
pub fn encrypt(key: &[u8; KEY_LEN], id: &BlobId, src: &mut dyn Read, dst: &mut dyn Write) -> Result<u64> {
    let mut enc = Encryptor::new(key, id, dst)?;
    let mut buf = Zeroizing::new(vec![0u8; CHUNK]);
    loop {
        let n = read_full(src, &mut buf)?;
        enc.push(&buf[..n])?;
        if n < CHUNK {
            return Ok(enc.finish()?.1);
        }
    }
}

/// Position of the chunks of a blob with `ct_len` bytes of ciphertext.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub chunks: u64,
    last_ct_len: u64,
    /// Plaintext length.
    pub size: u64,
}

impl Layout {
    pub fn of(ct_len: u64) -> Result<Layout> {
        if ct_len < (HEADER_LEN + SEAL_OVERHEAD) as u64 {
            return Err(Error::corrupt("data block too short"));
        }
        let body = ct_len - HEADER_LEN as u64;
        let full = FULL_CHUNK_CT as u64;
        let chunks = body.div_ceil(full);
        let last_ct_len = body - (chunks - 1) * full;
        if last_ct_len < SEAL_OVERHEAD as u64 {
            return Err(Error::corrupt("data block truncated"));
        }
        let size = (chunks - 1) * CHUNK as u64 + (last_ct_len - SEAL_OVERHEAD as u64);
        Ok(Layout { chunks, last_ct_len, size })
    }

    /// Offset and length of the ciphertext of chunk `i`.
    pub fn chunk(&self, i: u64) -> (u64, usize) {
        let off = HEADER_LEN as u64 + i * FULL_CHUNK_CT as u64;
        let len = if i + 1 == self.chunks { self.last_ct_len as usize } else { FULL_CHUNK_CT };
        (off, len)
    }
}

pub fn check_header(hdr: &[u8], id: &BlobId) -> Result<()> {
    if hdr != header(id) {
        return Err(Error::corrupt("data block header does not match (wrong file or version)"));
    }
    Ok(())
}

/// Authenticates and decrypts chunk `i` of `layout`.
pub fn decrypt_chunk(key: &[u8; KEY_LEN], id: &BlobId, layout: &Layout, i: u64, ct: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let last = i + 1 == layout.chunks;
    crypto::open(key, &chunk_aad(&header(id), i, last), ct)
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
        return Err(Error::corrupt("data block too short"));
    }
    let mut hdr = [0u8; HEADER_LEN];
    src.read_exact(&mut hdr)?;
    if hdr != header(id) {
        return Err(Error::corrupt("data block header does not match (wrong file or version)"));
    }
    let body = ct_len - HEADER_LEN as u64;
    let full = FULL_CHUNK_CT as u64;
    let chunks = body.div_ceil(full);
    let last_len = body - (chunks - 1) * full;
    if last_len < SEAL_OVERHEAD as u64 {
        return Err(Error::corrupt("data block truncated"));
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

    #[test]
    fn ids_have_exactly_one_text_form() {
        let text = "3fa90000000000000000000000000001";
        let id = parse_id(text).unwrap();
        assert_eq!(storage_path(&id), format!("blobs/3f/{text}"));
        let capitals = text.to_uppercase();
        for bad in ["", "3f", "../../vault.json", "D:Backup/vault.json", &capitals, &text[1..], &format!("{text}00"), &format!("{}/", &text[1..])] {
            assert!(parse_id(bad).is_err(), "{bad:?}");
        }
    }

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
    fn streaming_matches_one_shot_and_chunks_decrypt_alone() {
        let key = [9u8; 32];
        let id = [4u8; 16];
        for len in [0, 10, CHUNK, CHUNK + 1, 2 * CHUNK + 77] {
            let data: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
            let mut enc = Encryptor::new(&key, &id, Vec::new()).unwrap();
            for piece in data.chunks(1000) {
                enc.push(piece).unwrap();
            }
            let (ct, n) = enc.finish().unwrap();
            assert_eq!(n, len as u64);
            let mut out = Vec::new();
            decrypt(&key, &id, &mut ct.as_slice(), ct.len() as u64, &mut out).unwrap();
            assert_eq!(out, data);
            let layout = Layout::of(ct.len() as u64).unwrap();
            assert_eq!(layout.size, len as u64);
            let mut joined = Vec::new();
            for i in 0..layout.chunks {
                let (off, l) = layout.chunk(i);
                joined.extend_from_slice(&decrypt_chunk(&key, &id, &layout, i, &ct[off as usize..off as usize + l]).unwrap());
            }
            assert_eq!(joined, data);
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
