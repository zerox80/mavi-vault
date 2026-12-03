import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/services.dart';
import 'package:path/path.dart' as p;

import 'rust/api/vault.dart';

/// Everything the app needs from the operating system (file pickers, opening files). Tests
/// replace [host] with a fake.
class Host {
  /// Android side in MainActivity.kt.
  static const _storage = MethodChannel('mavinator/storage');

  /// Lets the user choose a folder. Returns a real path (on Android also on USB drives and
  /// SD cards), or `null` if cancelled.
  Future<String?> pickFolder(String title) async {
    if (Platform.isAndroid) return _storage.invokeMethod<String>('pickDirectory');
    return getDirectoryPath(confirmButtonText: 'Select');
  }

  /// May the app read and write vault folders anywhere? On Android this needs
  /// "All files access"; everywhere else it is always allowed.
  Future<bool> hasStorageAccess() async =>
      !Platform.isAndroid || (await _storage.invokeMethod<bool>('hasAllFilesAccess') ?? false);

  /// On Android, opens the "All files access" setting for this app and returns whether it is
  /// granted afterwards.
  Future<bool> requestStorageAccess() async =>
      !Platform.isAndroid || (await _storage.invokeMethod<bool>('requestAllFilesAccess') ?? false);

  Future<List<String>> pickFiles() async {
    final files = await openFiles(confirmButtonText: 'Add');
    return files.map((f) => f.path).toList();
  }

  /// Opens a (decrypted working) file with the default app.
  Future<void> open(String path) async {
    if (Platform.isLinux) {
      await Process.start('xdg-open', [path], mode: ProcessStartMode.detached);
    } else if (Platform.isWindows) {
      await Process.start('explorer.exe', [path], mode: ProcessStartMode.detached);
    } else if (Platform.isMacOS) {
      await Process.start('open', [path], mode: ProcessStartMode.detached);
    } else {
      throw UnsupportedError("Opening files isn't supported on this device yet.");
    }
  }

  /// Shows a folder in the file manager.
  Future<void> reveal(String dir) => open(dir);

  Future<TpmStatus> tpm() => tpmStatus();

  /// Folder in which unlocked vaults appear as drives. Under the home folder, the file manager
  /// shows them in its sidebar.
  Future<String> driveBase() async => p.join(Platform.environment['HOME'] ?? Directory.systemTemp.path, 'Vaults');
}

Host host = Host();

/// Currently unlocked vaults, so that everything gets locked when the app quits.
final Set<OpenVault> openVaults = {};

/// Locks everything (and unmounts the drives).
Future<void> lockAll() async {
  final all = List.of(openVaults);
  openVaults.clear();
  await Future.wait(all.map((v) => v.lock()));
}
