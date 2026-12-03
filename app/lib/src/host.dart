import 'dart:io';

import 'package:file_selector/file_selector.dart';

import 'rust/api/vault.dart';

/// Alles, was die App vom Betriebssystem braucht (Dateiauswahl, Dateien öffnen). In Tests wird
/// [host] durch eine Attrappe ersetzt.
class Host {
  Future<String?> pickFolder(String title) => getDirectoryPath(confirmButtonText: 'Auswählen');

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
}

Host host = Host();

/// Gerade entsperrte Tresore, damit beim Beenden der App alles gesperrt wird.
final Set<OpenVault> openVaults = {};

void lockAll() {
  for (final v in openVaults) {
    v.lock();
  }
  openVaults.clear();
}
