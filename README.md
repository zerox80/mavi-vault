# mavinator

Encrypted vault for Linux, Windows, Android and iOS. Rust core, Flutter UI.

- **A vault is an ordinary folder**, e.g. on the external SSD. Backup = copy the folder.
- **Classic password** (Argon2id). **Optional TPM + PIN**: then the PIN is enough for everyday use.
- **Recovery key** (24 words) as emergency access after a reset or on a new device.
- Any number of vaults: each folder is one.
- **As a drive** (Linux): an unlocked vault appears in the file manager under
  `~/Vaults/<Name>`. Whatever you copy into it is encrypted automatically.

Format description and security model: [docs/FORMAT.md](docs/FORMAT.md)

## Structure

| Crate | Contents |
|---|---|
| `crates/mavinator-core` | Format, cryptography, key slots, index, storage abstraction |
| `crates/mavinator-tpm` | TPM 2.0 slot (Linux, via tpm2-tss) |
| `crates/mavinator-mount` | Mount a vault as a drive (Linux, FUSE) |
| `crates/mavinator-cli` | `mavinator` command line |
| `app/` | Flutter app; `app/rust/` is the bridge to the core (flutter_rust_bridge) |

## App

Tested on Linux so far. Create vaults (password, optionally TPM + PIN), add existing
vault folders, unlock (PIN, password or 24 words), add, open, decrypt, rename and delete files
and folders, manage keys, verify the vault.

- **Drive:** On unlock, the app mounts the vault under `~/Vaults/<Name>`. Nautilus
  shows it in the sidebar. There you can copy folders in and open, edit, rename and delete files
  as usual. Everything is written to the vault folder immediately, encrypted. On lock (or when
  the app quits) the drive disappears again, and the file manager's thumbnails for these files
  are deleted. As long as you are working in the drive or have files open there, the vault does
  not lock itself. Requires FUSE 3 (`/dev/fuse` and `fusermount3`).
- Opened files are decrypted into a private working folder in RAM (`$XDG_RUNTIME_DIR`). If you
  edit and save them, the app offers to write the change back into the vault. On lock, the
  working folder is deleted. On Windows, the folder is in `%TEMP%`, i.e. on the drive, so that drive
  should be encrypted (BitLocker). Windows also does not delete files that a program still has
  open: the app then says so, and deletes them once they are closed or the next time it starts.
- Before opening programs, scripts, shortcuts and similar files, the app asks, since a vault can come
  from someone else.
- After 10 minutes without interaction, an open vault locks itself.
- The list of vaults (paths and names only) is stored in
  `~/.local/share/de.mavinator.mavinator/vaults.json`.

```bash
cd app
flutter run -d linux                          # development
flutter build linux --release                 # build/linux/x64/release/bundle/mavinator
linux/packaging/install.sh                    # install for the current user (app overview)
linux/packaging/install.sh --uninstall        # remove again (vaults are kept)
```

Requires `rustup` (for cargokit) and, on Linux, the tpm2-tss libraries.

### Android APK

The GitHub workflow [Android app](.github/workflows/android.yml) builds an installable APK. It only
runs when started by hand: **Actions → Android app → Run workflow**. The APK is then at the bottom
of the run's page under *Artifacts* (as a zip, kept for 30 days).

Android only installs an update over an existing app if both are signed with the same key. Without
your own key, every run uses a new throwaway one, and the old app has to be uninstalled first. To
set up your own, create a key once and keep a backup of it:

```bash
keytool -genkeypair -keystore release.jks -alias mavinator -keyalg RSA -keysize 4096 -validity 10000
base64 -w0 release.jks
```

Then add these repository secrets (Settings → Secrets and variables → Actions):
`ANDROID_KEYSTORE_BASE64` (output of the second command), `ANDROID_KEYSTORE_PASSWORD`,
`ANDROID_KEY_ALIAS` (`mavinator`) and `ANDROID_KEY_PASSWORD` (same as the keystore password).

## Command line

```bash
cargo build --release
B=target/release/mavinator

$B init /run/media/$USER/SSD/MyVault             # password + recovery key
$B init /path/Vault2 --tpm                       # additionally TPM + PIN of this device
$B add  /path/Vault2 ~/Documents/Taxes --to Private
$B ls   /path/Vault2 -r
$B get  /path/Vault2 Private/Taxes ~/Decrypted
$B slots /path/Vault2
$B slot add-tpm /path/Vault2                     # after recovery on a new device
$B --unlock recovery ls /path/Copy               # open with the 24 words
$B verify /path/Vault2
$B mount /path/Vault2                            # as a drive under ~/Vaults/Vault2, Ctrl+C locks
$B mount /path/Vault2 --into /mnt/x --name Files # different location or name
```

For the TPM, the user must be in the `tss` group (`sudo usermod -aG tss $USER`, then log in again).

A short PIN is safe only because the TPM blocks after several wrong attempts. On many devices, no
password protects the reset of that lockout, so anyone holding the device can keep guessing. mavinator
warns about this when you set a PIN and in `slots`. Either choose a long PIN or set a lockout password
(needs `tpm2-tools`; it then waits for you to type the password):

```bash
tpm2_changeauth -c lockout file:-
```

Write this password down: without it, a lockout can only be waited out or cleared by resetting the TPM in the
firmware setup, which also destroys the vault's TPM slot (password and recovery key keep working).

## Tests

```bash
cargo test                                               # core + CLI
(cd app && flutter test)                                 # Dart unit tests
(cd app && flutter test integration_test -d linux \
   --dart-define=WORK_DIR=/tmp/mavinator-it)             # full app run incl. the drive, screenshots in WORK_DIR/shots
sg tss -c "cargo test -p mavinator-tpm -- --ignored seal_unseal_roundtrip foreign_blob_is_wrong_device lockout_settings_are_readable"
```

`wrong_pin_is_reported` uses up one failed attempt of the TPM's dictionary-attack protection and
therefore only runs when named explicitly.
