import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/services.dart';
import 'package:path/path.dart' as p;

import 'rust/api/vault.dart';

/// Alles, was die App vom Betriebssystem braucht (Dateiauswahl, Dateien öffnen). In Tests wird
/// [host] durch eine Attrappe ersetzt.
class Host {
  /// Android-Teil in MainActivity.kt.
  static const _storage = MethodChannel('mavinator/storage');

  /// Ordner wählen. Liefert einen echten Pfad (unter Android auch auf USB-Laufwerken und
  /// SD-Karten) oder `null`, wenn abgebrochen wurde.
  Future<String?> pickFolder(String title) async {
    if (Platform.isAndroid) return _storage.invokeMethod<String>('pickDirectory');
    return getDirectoryPath(confirmButtonText: 'Auswählen');
  }

  /// Darf die App Tresor-Ordner überall lesen und schreiben? Unter Android braucht sie dafür
  /// „Zugriff auf alle Dateien“, sonst ist das immer erlaubt.
  Future<bool> hasStorageAccess() async =>
      !Platform.isAndroid || (await _storage.invokeMethod<bool>('hasAllFilesAccess') ?? false);

  /// Öffnet unter Android die Einstellung „Zugriff auf alle Dateien“ für diese App und liefert,
  /// ob er danach erlaubt ist.
  Future<bool> requestStorageAccess() async =>
      !Platform.isAndroid || (await _storage.invokeMethod<bool>('requestAllFilesAccess') ?? false);

  Future<List<String>> pickFiles() async {
    final files = await openFiles(confirmButtonText: 'Hinzufügen');
    return files.map((f) => f.path).toList();
  }

  /// Öffnet eine (entschlüsselte Arbeits-)Datei mit dem Standardprogramm.
  Future<void> open(String path) async {
    if (Platform.isLinux) {
      await Process.start('xdg-open', [path], mode: ProcessStartMode.detached);
    } else if (Platform.isWindows) {
      await Process.start('explorer.exe', [path], mode: ProcessStartMode.detached);
    } else if (Platform.isMacOS) {
      await Process.start('open', [path], mode: ProcessStartMode.detached);
    } else {
      throw UnsupportedError('Dateien öffnen geht auf diesem Gerät noch nicht.');
    }
  }

  /// Zeigt einen Ordner im Dateimanager.
  Future<void> reveal(String dir) => open(dir);

  Future<TpmStatus> tpm() => tpmStatus();

  /// Ordner, in dem entsperrte Tresore als Laufwerk erscheinen. Unter dem Home-Ordner zeigt
  /// der Dateimanager sie in der Seitenleiste an.
  Future<String> driveBase() async => p.join(Platform.environment['HOME'] ?? Directory.systemTemp.path, 'Tresore');
}

Host host = Host();

/// Gerade entsperrte Tresore, damit beim Beenden der App alles gesperrt wird.
final Set<OpenVault> openVaults = {};

/// Sperrt alles (hängt dabei die Laufwerke aus).
Future<void> lockAll() async {
  final all = List.of(openVaults);
  openVaults.clear();
  await Future.wait(all.map((v) => v.lock()));
}
