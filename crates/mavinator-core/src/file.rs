//! Reading and writing single files piece by piece, for callers that cannot hand over a whole
//! stream at once (e.g. a virtual drive, where programs read and write at arbitrary offsets).
//! Both types own what they need, so they can be used without holding a lock on the [`Vault`].
//!
//! [`Vault`]: crate::Vault

use std::sync::Arc;

use zeroize::Zeroizing;

use crate::blob::{self, BlobId, CHUNK, Encryptor, Layout};
use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::storage::{RandomRead, Storage, StorageFile};

/// Random-access reader for one file. Decrypts (and authenticates) only the chunks it needs and
/// keeps the last one cached.
pub struct FileReader {
    pub(crate) src: Box<dyn RandomRead>,
    pub(crate) key: Key,
    pub(crate) id: BlobId,
    pub(crate) layout: Layout,
    pub(crate) cached: Option<(u64, Zeroizing<Vec<u8>>)>,
}

impl FileReader {
    pub(crate) fn open(src: Box<dyn RandomRead>, key: Key, id: BlobId, expected_size: u64) -> Result<FileReader> {
        let layout = Layout::of(src.len())?;
        let mut hdr = [0u8; blob::HEADER_LEN];
        src.read_exact_at(0, &mut hdr)?;
        blob::check_header(&hdr, &id)?;
        if layout.size != expected_size {
            return Err(Error::corrupt("size does not match the index"));
        }
        Ok(FileReader { src, key, id, layout, cached: None })
    }

    pub fn size(&self) -> u64 {
        self.layout.size
    }

    fn load(&mut self, i: u64) -> Result<()> {
        if self.cached.as_ref().is_some_and(|(c, _)| *c == i) {
            return Ok(());
        }
        let (off, len) = self.layout.chunk(i);
        let mut ct = vec![0u8; len];
        self.src.read_exact_at(off, &mut ct)?;
        let pt = blob::decrypt_chunk(&self.key, &self.id, &self.layout, i, &ct)?;
        self.cached = Some((i, pt));
        Ok(())
    }

    /// Reads up to `buf.len()` bytes from `offset`. Returns fewer only at the end of the file.
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let pos = offset + done as u64;
            if pos >= self.layout.size {
                break;
            }
            let i = pos / CHUNK as u64;
            self.load(i)?;
            let chunk = &self.cached.as_ref().expect("loaded").1;
            let within = (pos - i * CHUNK as u64) as usize;
            if within >= chunk.len() {
                return Err(Error::corrupt("data block shorter than expected"));
            }
            let n = (chunk.len() - within).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&chunk[within..within + n]);
            done += n;
        }
        Ok(done)
    }
}

/// Writes the content of a new file version sequentially. Nothing is visible in the vault until
/// the result of [`FileWriter::finish`] is passed to [`Vault::put_file`](crate::Vault::put_file).
/// Dropping the writer removes the partial data.
pub struct FileWriter {
    pub(crate) enc: Encryptor<Box<dyn StorageFile>>,
    pub(crate) blob: String,
    pub(crate) storage: Arc<dyn Storage>,
}

impl FileWriter {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        self.enc.push(data)
    }

    /// Bytes written so far.
    pub fn len(&self) -> u64 {
        self.enc.len()
    }

    pub fn is_empty(&self) -> bool {
        self.enc.is_empty()
    }

    pub fn finish(self) -> Result<NewBlob> {
        let (f, size) = self.enc.finish()?;
        f.commit()?;
        Ok(NewBlob { blob: Some(self.blob), size, storage: self.storage })
    }
}

/// Encrypted content that is stored but not yet part of the vault. Removed again if dropped
/// without being used.
pub struct NewBlob {
    pub(crate) blob: Option<String>,
    pub(crate) size: u64,
    pub(crate) storage: Arc<dyn Storage>,
}

impl NewBlob {
    pub fn size(&self) -> u64 {
        self.size
    }
}

impl Drop for NewBlob {
    fn drop(&mut self) {
        if let Some(b) = self.blob.take() {
            let _ = self.storage.remove(&blob::storage_path(&b));
        }
    }
}
