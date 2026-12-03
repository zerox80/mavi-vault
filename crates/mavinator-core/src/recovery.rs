//! Recovery key: 256 random bits, shown to the user as 24 BIP-39 words (with checksum).

use bip39::Mnemonic;
use zeroize::Zeroizing;

use crate::crypto::{self, KEY_LEN};
use crate::error::{Error, Result};

pub struct RecoveryKey {
    entropy: Zeroizing<[u8; KEY_LEN]>,
}

impl RecoveryKey {
    pub fn generate() -> Result<Self> {
        Ok(Self { entropy: crypto::random_key()? })
    }

    /// Parses 24 words. Case, extra whitespace and line breaks are ignored. If every word carries
    /// its number (`1. motor 7. puzzle …`), the numbers decide the order, so the printed table can
    /// be copied row by row. The built-in checksum catches typos.
    pub fn parse(words: &str) -> Result<Self> {
        let tokens: Vec<&str> = words
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|w| !w.is_empty())
            .collect();
        let number = |t: &str| -> Option<usize> {
            let n = t.trim_end_matches(['.', ')', ':']);
            (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| n.parse().ok()).flatten()
        };
        let mut ordered: Vec<(usize, String)> = Vec::new();
        let mut all_numbered = true;
        let mut pending: Option<usize> = None;
        for t in &tokens {
            if let Some(n) = number(t) {
                if pending.is_some() {
                    all_numbered = false;
                }
                pending = Some(n);
            } else {
                match pending.take() {
                    Some(n) => ordered.push((n, t.to_lowercase())),
                    None => {
                        all_numbered = false;
                        ordered.push((usize::MAX, t.to_lowercase()));
                    }
                }
            }
        }
        if all_numbered {
            let mut nums: Vec<usize> = ordered.iter().map(|(n, _)| *n).collect();
            nums.sort_unstable();
            if nums.iter().copied().eq(1..=ordered.len()) {
                ordered.sort_by_key(|(n, _)| *n);
            }
        }
        let normalized = Zeroizing::new(ordered.into_iter().map(|(_, w)| w).collect::<Vec<_>>().join(" "));
        let m = Mnemonic::parse_normalized(&normalized)
            .map_err(|e| Error::InvalidRecoveryKey(e.to_string()))?;
        if m.word_count() != 24 {
            return Err(Error::InvalidRecoveryKey(format!(
                "{} instead of 24 words",
                m.word_count()
            )));
        }
        let (arr, len) = m.to_entropy_array();
        let arr = Zeroizing::new(arr);
        if len != KEY_LEN {
            return Err(Error::InvalidRecoveryKey("wrong length".into()));
        }
        let mut entropy = Zeroizing::new([0u8; KEY_LEN]);
        entropy.copy_from_slice(&arr[..KEY_LEN]);
        Ok(Self { entropy })
    }

    /// The 24 words in order.
    pub fn words(&self) -> Zeroizing<Vec<String>> {
        let m = Mnemonic::from_entropy(self.entropy.as_ref()).expect("32 bytes of entropy are valid");
        Zeroizing::new(m.words().map(str::to_owned).collect())
    }

    pub(crate) fn kek(&self, salt: &[u8]) -> crypto::Key {
        crypto::hkdf(self.entropy.as_ref(), salt, b"mavinator/v1/recovery-kek")
    }
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryKey(***)")
    }
}
