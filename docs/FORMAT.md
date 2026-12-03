# mavinator – Tresor-Format v1

Ein Tresor ist ein **normaler Ordner**. Backup = Ordner kopieren. Alle Dateinamen im Ordner sind
ASCII (Kleinbuchstaben, Ziffern, `.`), deshalb funktioniert er auf ext4, btrfs, NTFS, exFAT, APFS,
über Android-SAF und die iOS-Dateien-App.

```
<tresor>/
├── vault.json              Kopf: Version, Tresor-ID, Schlüssel-Slots (unverschlüsselt, ohne Geheimnisse)
├── vault.json.bak          identische Zweitkopie des Kopfs
├── index/
│   └── 00000000000000000007.idx   verschlüsselter Index, Generation 7 (die letzten 3 bleiben erhalten)
└── blobs/
    └── 3f/3fa9…(32 hex)     verschlüsselter Dateiinhalt, eine Datei pro Dateiversion
```

## Primitive

| Zweck | Verfahren |
|---|---|
| Verschlüsselung | XChaCha20-Poly1305, 192-Bit-Zufallsnonce pro Nachricht |
| Schlüsselableitung | HKDF-SHA256 |
| Passwort | Argon2id v1.3, Standard 256 MiB / 3 Durchläufe / 4 Lanes (pro Slot gespeichert) |
| Wiederherstellungsschlüssel | 256 Bit Zufall, angezeigt als 24 BIP-39-Wörter (mit Prüfsumme) |
| TPM | versiegeltes Objekt unter dem Standard-SRK (ECC P-256), PIN als authValue, Wörterbuchschutz aktiv |

Alle Implementierungen stammen aus RustCrypto bzw. tpm2-tss; eigene Kryptografie gibt es nicht.
`encode(a, b, …)` bedeutet: jedes Teil mit u32-Länge (big endian) davor, aneinandergehängt.

## Schlüssel-Hierarchie

```
Hauptschlüssel MK (256 Bit Zufall, nie gespeichert, nur eingepackt in Slots)
├── Index-Schlüssel = HKDF(ikm=MK, salt=tresor_id, info="mavinator/v1/index-key")
└── Blob-Schlüssel  = HKDF(ikm=MK, salt=tresor_id, info="mavinator/v1/blob-key")
```

## Schlüssel-Slots (`vault.json`)

Jeder Slot enthält `wrapped_key = nonce ‖ XChaCha20-Poly1305(KEK, MK, aad)` mit
`aad = encode("mavinator/v1/slot", tresor_id, slot_id, art, Parameter…)`. Die AAD bindet den
eingepackten Schlüssel an Tresor, Slot und dessen Parameter (Salt, Argon2-Werte, Hash des TPM-Blobs).
Das `label` ist nicht authentifiziert (nur Anzeige).

| `kind` | KEK | Portabel |
|---|---|---|
| `recovery` | HKDF(Wiederherstellungs-Entropie, salt, "mavinator/v1/recovery-kek") | ja |
| `passphrase` | Argon2id(Passwort, salt, Parameter) | ja |
| `hardware` | 256 Bit Zufall, vom Hardware-Schlüsselspeicher versiegelt (`backend`: `tpm2`, später `android-keystore`, `secure-enclave`, `windows-tpm`) | nein, nur auf diesem Gerät |

Regel: Es muss immer mindestens ein portabler Slot existieren. Sonst wäre der Tresor nach einem
Reset, einem TPM-Clear oder auf einem neuen Gerät verloren.

### TPM-2.0-Blob (`backend = "tpm2"`)

`"MVT2" ‖ 0x01 ‖ u16 len ‖ TPM2B_PUBLIC ‖ u16 len ‖ TPM2B_PRIVATE`

- Elternschlüssel: SRK-Vorlage (ECC NIST P-256, AES-128-CFB, `restricted|decrypt|noDA`) in der
  Owner-Hierarchie. Er wird bei jedem Zugriff aus dem TPM-Seed neu erzeugt und ändert sich nur durch
  einen TPM-Clear.
- Versiegeltes Objekt: KeyedHash, `fixedTPM|fixedParent|userWithAuth`, **ohne** `noDA`.
- authValue = SHA-256("mavinator/v1/tpm-pin\0" ‖ PIN). Eine falsche PIN erhöht den
  Fehlversuchszähler des TPM (bei diesem Gerät: Sperre nach 32 Fehlversuchen, −1 alle 2 h).
- `TPM2_Create` und `TPM2_Unseal` laufen in einer gesalzenen HMAC-Sitzung mit Parameter-
  Verschlüsselung in beide Richtungen. Damit sind PIN und KEK auf dem Bus zwischen CPU und TPM-Chip
  nicht im Klartext lesbar.

## Index

Datei: `"MVIX" ‖ 0x01 ‖ nonce ‖ XChaCha20-Poly1305(Index-Schlüssel, JSON, aad)`
mit `aad = encode("mavinator/v1/index", tresor_id, generation_u64_be)`.

Inhalt (JSON): `{ "generation": n, "entries": { "<pfad>": {"type":"dir","mtime":…} | {"type":"file","size":…,"mtime":…,"blob":"<32 hex>"} } }`

- Jede Änderung schreibt eine **neue** Datei (nie Überschreiben). Danach werden Generationen gelöscht,
  die älter als die letzten 3 sind.
- Beim Öffnen gewinnt die neueste Generation, die sich entschlüsseln lässt. Ein abgebrochenes Speichern
  oder eine halb kopierte Datei kostet daher höchstens die letzte Änderung.

## Blobs (Dateiinhalte)

```
Kopf (24 Byte): "MVBL" ‖ 0x01 ‖ 16 (log2 Chunkgröße) ‖ 0x0000 ‖ blob_id (16 Byte)
Chunk i:        nonce (24) ‖ XChaCha20-Poly1305(Blob-Schlüssel, Klartext ≤ 64 KiB, aad) ‖ tag (16)
aad_i:          Kopf ‖ i (u64 BE) ‖ letzter-Chunk-Flag (u8)
```

- Alle Chunks außer dem letzten sind genau 64 KiB groß. Eine leere Datei besteht aus einem leeren letzten Chunk.
- Die AAD bindet jeden Chunk an seinen Blob und seine Position. Vertauschen, Umsortieren,
  Abschneiden an einer Chunk-Grenze und Austauschen ganzer Blob-Dateien werden erkannt.
- Eine geänderte Datei bekommt einen neuen Blob. Der alte wird erst gelöscht, nachdem der neue Index
  gespeichert ist.

## Was ein Angreifer mit dem Ordner sieht

- Anzahl der Dateien und ihre genauen Größen (keine Auffüllung in v1), ungefähre Größe des Index
- Zeitpunkte, zu denen Dateien geschrieben wurden (Dateisystem-Zeitstempel der Blobs)
- welche Arten von Slots es gibt
- **nicht:** Datei- und Ordnernamen, Struktur, Inhalte, Änderungszeiten innerhalb des Tresors

## Bekannte Grenzen v1

- **Rollback:** Wer Schreibzugriff auf den Ordner hat, kann ältere, gültige Index-Generationen oder
  Blob-Dateien zurückspielen. Manipulation fällt auf, ein Zurücksetzen auf einen alten Stand nicht.
- **Entfernte Slots** bleiben in alten Backups erhalten. Ein geleakter Wiederherstellungsschlüssel
  öffnet also weiterhin alte Kopien.
- **Nur ein Schreiber gleichzeitig.** Den Tresor nicht auf zwei Geräten zugleich bearbeiten.
- Der entsperrte Hauptschlüssel liegt im RAM des laufenden Programms. Gegen Schadsoftware auf dem
  entsperrten Gerät hilft keine Verschlüsselung.

## Laufwerk (FUSE)

Ein entsperrter Tresor kann als Laufwerk eingehängt werden (`mavinator mount`, in der App
automatisch). Am Format ändert das nichts: Das Laufwerk schreibt dieselben Blobs und denselben
Index wie die App.

- Dateien, die von vorn nach hinten geschrieben werden (Kopieren, Speichern), werden beim Schreiben
  in 64-KiB-Blöcken verschlüsselt. Es landet kein Klartext auf der Platte.
- Schreibt ein Programm kreuz und quer in eine Datei, legt das Laufwerk bis zum Schließen eine
  unverschlüsselte Arbeitskopie an. Sie ist eine namenlose Datei (`O_TMPFILE`) in
  `$XDG_RUNTIME_DIR`, also im RAM, und verschwindet spätestens mit dem Programm. RAM kann in den
  Auslagerungsspeicher wandern, deshalb sollte Swap verschlüsselt sein.
- Der Index wird gebündelt geschrieben: 1 s nach der letzten Änderung, spätestens nach 5 s, sofort
  bei `fsync` und beim Aushängen.
- Das Laufwerk sieht nur der eigene Benutzer (kein `allow_other`). root sieht alles.
- Beim Sperren wird erst alles gespeichert, dann die FUSE-Verbindung getrennt (fusectl `abort`).
  Programme, die das Laufwerk noch offen halten (z. B. ein Dateimanager-Fenster), kommen danach
  nicht mehr an Inhalte. Was sie schon gelesen haben, kann noch in ihrem Speicher liegen.
- **Spuren außerhalb des Tresors:** Programme, die Dateien aus dem Laufwerk öffnen, können Namen
  oder Inhalte anderswo ablegen, z. B. die Liste zuletzt benutzter Dateien
  (`~/.local/share/recently-used.xbel`), Sicherungs- und Auslagerungsdateien von Editoren oder
  Vorschaubilder. Vorschaubilder nach dem freedesktop-Standard (`~/.cache/thumbnails`) löscht
  mavinator beim Sperren für alle Dateien, die über das Laufwerk sichtbar waren.
- Symbolische und harte Links, Geräte- und Spezialdateien gibt es im Tresor nicht. Namen mit `\`
  werden abgelehnt.
