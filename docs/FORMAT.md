# mavinator – vault format v1

A vault is an **ordinary folder**. Backup = copy the folder. All file names in the folder are
ASCII (lowercase letters, digits, `.`), so it works on ext4, btrfs, NTFS, exFAT, APFS,
via Android SAF and the iOS Files app. It contains no links: symlinks and junctions below the vault
folder are never followed, but reported as an error (the vault folder itself may be reached through one).

```
<vault>/
├── vault.json              header: version, vault ID, key slots (unencrypted, no secrets)
├── vault.json.bak          identical second copy of the header
├── index/
│   └── 00000000000000000007.idx   encrypted index, generation 7 (the last 3 are kept)
└── blobs/
    └── 3f/3fa9…(32 hex)     encrypted file content, one file per file version
```

## Primitives

| Purpose | Scheme |
|---|---|
| Encryption | XChaCha20-Poly1305, 192-bit random nonce per message |
| Key derivation | HKDF-SHA256 |
| Password | Argon2id v1.3, default 256 MiB / 3 passes / 4 lanes (stored per slot) |
| Recovery key | 256 random bits, shown as 24 BIP-39 words (with checksum) |
| TPM | sealed object under the standard SRK (ECC P-256), PIN as authValue, dictionary-attack protection active |

All implementations come from RustCrypto or tpm2-tss; there is no custom cryptography.
`encode(a, b, …)` means: each part prefixed with its length as u32 (big endian), concatenated.

## Key hierarchy

```
Master key MK (256 random bits, never stored, only wrapped in slots)
├── Index key = HKDF(ikm=MK, salt=vault_id, info="mavinator/v1/index-key")
└── Blob key  = HKDF(ikm=MK, salt=vault_id, info="mavinator/v1/blob-key")
```

## Key slots (`vault.json`)

Each slot contains `wrapped_key = nonce ‖ XChaCha20-Poly1305(KEK, MK, aad)` with
`aad = encode("mavinator/v1/slot", vault_id, slot_id, kind, params…)`. The AAD binds the
wrapped key to the vault, the slot and its parameters (salt, Argon2 values, hash of the TPM blob).
The `label` is not authenticated (display only).

| `kind` | KEK | Portable |
|---|---|---|
| `recovery` | HKDF(recovery entropy, salt, "mavinator/v1/recovery-kek") | yes |
| `passphrase` | Argon2id(password, salt, params) | yes |
| `hardware` | 256 random bits, sealed by the hardware key store (`backend`: `tpm2`, later `android-keystore`, `secure-enclave`, `windows-tpm`) | no, only on this device |

Rule: there must always be at least one portable slot. Otherwise the vault would be lost after a
reset, a TPM clear or on a new device.

### TPM 2.0 blob (`backend = "tpm2"`)

`"MVT2" ‖ 0x01 ‖ u16 len ‖ TPM2B_PUBLIC ‖ u16 len ‖ TPM2B_PRIVATE`

- Parent key: SRK template (ECC NIST P-256, AES-128-CFB, `restricted|decrypt|noDA`) in the
  owner hierarchy. It is regenerated from the TPM seed on every access and changes only through
  a TPM clear.
- Sealed object: KeyedHash, `fixedTPM|fixedParent|userWithAuth`, **without** `noDA`.
- authValue = SHA-256("mavinator/v1/tpm-pin\0" ‖ PIN). A wrong PIN increments the TPM's
  failed-attempt counter (on this device: lockout after 32 failed attempts, −1 every 2 h).
- This limit is only as good as the TPM's settings. If `lockoutAuth` is empty (`lockoutAuthSet` = 0),
  anyone who can talk to the TPM, e.g. after starting the device from a USB stick, can reset the
  counter with `TPM2_DictionaryAttackLockReset` as often as they like. The CLI (`init --tpm`,
  `slot add-tpm`, `slots`) and the app read these settings and warn if the counter can be reset or if the
  settings permit 100,000 or more attempts per year. They do not change the TPM.
- `TPM2_Create` and `TPM2_Unseal` run in a salted HMAC session with parameter
  encryption in both directions. As a result, PIN and KEK cannot be read in plaintext on the bus
  between CPU and TPM chip.

## Index

File: `"MVIX" ‖ 0x01 ‖ nonce ‖ XChaCha20-Poly1305(index key, JSON, aad)`
with `aad = encode("mavinator/v1/index", vault_id, generation_u64_be)`.

Content (JSON): `{ "generation": n, "entries": { "<path>": {"type":"dir","mtime":…} | {"type":"file","size":…,"mtime":…,"blob":"<32 hex>"} } }`

- Being encrypted correctly does not make the content trustworthy: a vault can come from someone
  else. Readers treat a generation as unreadable if a path is not normalized (empty, leading, trailing or
  double `/`, `.`, `..`, `\`, NUL) or a `blob` is not exactly 32 lowercase hex digits.
- Names may contain characters that are not allowed on another system. The vault still opens there, but
  entries whose name is not a plain file name on that system are not exported and are reported
  instead (on Windows e.g. `C:`, `a:b`, `NUL`, or a trailing dot or space).
- Every change writes a **new** file (never overwrites). Afterwards, generations older than the
  last 3 are deleted.
- On open, the newest generation that can be decrypted wins. An interrupted save or a half-copied
  file therefore costs at most the last change.

## Blobs (file contents)

```
Header (24 bytes): "MVBL" ‖ 0x01 ‖ 16 (log2 chunk size) ‖ 0x0000 ‖ blob_id (16 bytes)
Chunk i:           nonce (24) ‖ XChaCha20-Poly1305(blob key, plaintext ≤ 64 KiB, aad) ‖ tag (16)
aad_i:             header ‖ i (u64 BE) ‖ last-chunk flag (u8)
```

- All chunks except the last are exactly 64 KiB. An empty file consists of one empty last chunk.
- The AAD binds each chunk to its blob and its position. Swapping, reordering, truncation at a
  chunk boundary and replacing whole blob files are detected.
- A changed file gets a new blob. The old one is deleted only after the new index has been
  saved.
- Cleaning up orphaned blobs deletes only files named `blobs/<xx>/<32 hex>` that match this scheme.
  Other files in the folder are left alone.

## What an attacker with the folder can see

- Number of files and their exact sizes (no padding in v1), approximate size of the index
- Times at which files were written (file system timestamps of the blobs)
- Which kinds of slots exist
- **Not:** file and folder names, structure, contents, modification times inside the vault

## Known limitations of v1

- **Rollback:** Anyone with write access to the folder can put back older, valid index generations
  or blob files. Tampering is detected; a rollback to an old state is not.
- **Removed slots** remain in old backups. A leaked recovery key therefore still opens old
  copies.
- **A short TPM PIN** is protected only by the TPM's lockout, not by a slow key derivation. See
  "TPM 2.0 blob" for when that is not enough.
- **Only one writer at a time.** Do not edit the vault on two devices at the same time.
- The unlocked master key is held in the RAM of the running program. No encryption protects
  against malware on the unlocked device.

## Drive (FUSE)

An unlocked vault can be mounted as a drive (`mavinator mount`; automatic in the app). This
does not change the format: the drive writes the same blobs and the same index as the app.

- Files written from front to back (copying, saving) are encrypted in 64 KiB blocks while they
  are being written. No plaintext ends up on disk.
- If a program writes to a file in random order, the drive keeps an unencrypted working copy
  until the file is closed. It is a nameless file (`O_TMPFILE`) in `$XDG_RUNTIME_DIR`, i.e. in
  RAM, and disappears at the latest when the program exits. RAM can be paged out to swap, so swap
  should be encrypted.
- The index is written in batches: 1 s after the last change, at the latest after 5 s, and
  immediately on `fsync` and on unmount.
- Only your own user can see the drive (no `allow_other`). root can see everything.
- On lock, everything is saved first, then the FUSE connection is cut (fusectl `abort`).
  Programs that still hold the drive open (e.g. a file manager window) can no longer reach any
  contents after that. Whatever they have already read may still be in their memory.
- **Traces outside the vault:** Programs that open files from the drive may store names or
  contents elsewhere, e.g. the list of recently used files (`~/.local/share/recently-used.xbel`),
  editor backup and swap files, or thumbnails. On lock, mavinator deletes thumbnails that follow
  the freedesktop standard (`~/.cache/thumbnails`) for all files that were visible through the
  drive.
- Symbolic and hard links, device files and special files do not exist in the vault. Names
  containing `\` are rejected.
