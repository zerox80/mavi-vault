# mavinator

Verschlüsselter Tresor für Linux, Windows, Android und iOS. Rust-Kern, Flutter-Oberfläche.

- **Ein Tresor ist ein normaler Ordner**, z. B. auf der externen SSD. Backup = Ordner kopieren.
- **Klassisch mit Passwort** (Argon2id). **Optional TPM + PIN**, dann reicht im Alltag die PIN.
- **Wiederherstellungsschlüssel** (24 Wörter) als Notfall-Zugang nach Reset oder auf neuem Gerät.
- Beliebig viele Tresore: jeder Ordner ist einer.
- **Als Laufwerk** (Linux): Ein entsperrter Tresor erscheint im Dateimanager unter
  `~/Tresore/<Name>`. Was du dort hineinkopierst, wird automatisch verschlüsselt.

Formatbeschreibung und Sicherheitsmodell: [docs/FORMAT.md](docs/FORMAT.md)

## Aufbau

| Crate | Inhalt |
|---|---|
| `crates/mavinator-core` | Format, Kryptografie, Schlüssel-Slots, Index, Speicher-Abstraktion |
| `crates/mavinator-tpm` | TPM-2.0-Slot (Linux, über tpm2-tss) |
| `crates/mavinator-mount` | Tresor als Laufwerk einhängen (Linux, FUSE) |
| `crates/mavinator-cli` | Kommandozeile `mavinator` |
| `app/` | Flutter-App, `app/rust/` ist die Brücke zum Kern (flutter_rust_bridge) |

## App

Bisher unter Linux getestet. Tresore anlegen (Passwort, optional TPM + PIN), vorhandene
Tresor-Ordner hinzufügen, entsperren (PIN, Passwort oder 24 Wörter), Dateien und Ordner
hinzufügen, öffnen, entschlüsseln, umbenennen, löschen, Schlüssel verwalten, Tresor prüfen.

- **Laufwerk:** Beim Entsperren hängt die App den Tresor unter `~/Tresore/<Name>` ein. Nautilus
  zeigt ihn in der Seitenleiste. Dort kannst du ganz normal Ordner hineinkopieren, Dateien öffnen,
  bearbeiten, umbenennen und löschen. Alles wird sofort verschlüsselt in den Tresor-Ordner
  geschrieben. Beim Sperren (oder Beenden der App) verschwindet das Laufwerk wieder, und die
  Vorschaubilder des Dateimanagers für diese Dateien werden gelöscht. Solange du im Laufwerk
  arbeitest oder dort Dateien offen hast, sperrt sich der Tresor nicht von selbst. Benötigt FUSE 3
  (`/dev/fuse` und `fusermount3`).
- Geöffnete Dateien werden in einen privaten Arbeitsordner im RAM (`$XDG_RUNTIME_DIR`)
  entschlüsselt. Bearbeitest und speicherst du sie, bietet die App an, die Änderung zurück in den
  Tresor zu übernehmen. Beim Sperren wird der Arbeitsordner gelöscht.
- Nach 10 Minuten ohne Bedienung sperrt sich ein geöffneter Tresor von selbst.
- Die Liste der Tresore (nur Pfade und Namen) liegt in
  `~/.local/share/de.mavinator.mavinator/vaults.json`.

```bash
cd app
flutter run -d linux                          # Entwicklung
flutter build linux --release                 # build/linux/x64/release/bundle/mavinator
linux/packaging/install.sh                    # für den eigenen Benutzer installieren (App-Übersicht)
linux/packaging/install.sh --uninstall        # wieder entfernen (Tresore bleiben)
```

Benötigt `rustup` (für cargokit) und unter Linux die tpm2-tss-Bibliotheken.

## Kommandozeile

```bash
cargo build --release
B=target/release/mavinator

$B init /run/media/$USER/SSD/MeinTresor          # Passwort + Wiederherstellungsschlüssel
$B init /pfad/Tresor2 --tpm                       # zusätzlich TPM + PIN dieses Geräts
$B add  /pfad/Tresor2 ~/Dokumente/Steuer --to Privat
$B ls   /pfad/Tresor2 -r
$B get  /pfad/Tresor2 Privat/Steuer ~/Entschlüsselt
$B slots /pfad/Tresor2
$B slot add-tpm /pfad/Tresor2                     # nach Wiederherstellung auf neuem Gerät
$B --unlock recovery ls /pfad/Kopie               # mit den 24 Wörtern öffnen
$B verify /pfad/Tresor2
$B mount /pfad/Tresor2                            # als Laufwerk unter ~/Tresore/Tresor2, Strg+C sperrt
$B mount /pfad/Tresor2 --into /mnt/x --name Akten # anderer Ort bzw. Name
```

Für das TPM muss der Benutzer in der Gruppe `tss` sein (`sudo usermod -aG tss $USER`, neu anmelden).

## Tests

```bash
cargo test                                               # Kern + CLI
(cd app && flutter test)                                 # Dart-Einheitstests
(cd app && flutter test integration_test -d linux \
   --dart-define=WORK_DIR=/tmp/mavinator-it)             # App-Durchlauf inkl. Laufwerk, Bildschirmfotos in WORK_DIR/shots
sg tss -c "cargo test -p mavinator-tpm -- --ignored seal_unseal_roundtrip foreign_blob_is_wrong_device"
```

`wrong_pin_is_reported` verbraucht einen Fehlversuch des TPM-Wörterbuchschutzes und läuft deshalb
nur, wenn man ihn ausdrücklich angibt.
