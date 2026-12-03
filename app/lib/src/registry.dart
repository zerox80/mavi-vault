import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

import 'location.dart';
import 'rust/api/vault.dart' show isVault;

/// Ein bekannter Tresor in der Liste der App. Der Tresor selbst ist nur ein Ordner irgendwo auf
/// der Platte (z. B. auf der externen SSD); die App merkt sich nur, wo er liegt.
class VaultEntry {
  VaultEntry({required this.path, required this.name, this.lastOpened});

  final String path;
  String name;
  DateTime? lastOpened;

  /// Nur für Dokument-Orte (Android, USB): Ergebnis der letzten Prüfung durch
  /// [VaultRegistry.refresh], weil sie sich nur asynchron prüfen lassen.
  bool? _reachable;

  /// Liegt der Tresor-Ordner gerade erreichbar vor (Laufwerk angeschlossen)?
  bool get available => isDocumentLocation(path)
      ? (_reachable ?? false)
      : File(p.join(path, 'vault.json')).existsSync() || File(p.join(path, 'vault.json.bak')).existsSync();

  factory VaultEntry.fromJson(Map<String, dynamic> j) {
    final path = j['path'] as String;
    final last = j['lastOpened'];
    return VaultEntry(
      path: path,
      name: (j['name'] as String?) ?? locationName(path),
      lastOpened: last is int ? DateTime.fromMillisecondsSinceEpoch(last) : null,
    );
  }

  Map<String, dynamic> toJson() => {
        'path': path,
        'name': name,
        if (lastOpened != null) 'lastOpened': lastOpened!.millisecondsSinceEpoch,
      };
}

/// Liste der Tresore, gespeichert als `vaults.json` im Anwendungsordner. Enthält keine
/// Geheimnisse, nur Pfade und Anzeigenamen.
class VaultRegistry extends ChangeNotifier {
  VaultRegistry._(this._file);

  final File _file;
  final List<VaultEntry> _entries = [];

  static Future<VaultRegistry> load({Directory? dir}) async {
    dir ??= await getApplicationSupportDirectory();
    final r = VaultRegistry._(File(p.join(dir.path, 'vaults.json')));
    try {
      final data = jsonDecode(await r._file.readAsString());
      for (final e in (data['vaults'] as List)) {
        r._entries.add(VaultEntry.fromJson(e as Map<String, dynamic>));
      }
    } on PathNotFoundException {
      // Erster Start.
    } catch (e) {
      debugPrint('vaults.json nicht lesbar: $e');
    }
    return r;
  }

  static String normalize(String path) => isDocumentLocation(path) ? path : p.normalize(p.absolute(path));

  /// Prüft Tresore auf USB-Laufwerken (Android) neu; die übrigen prüft [VaultEntry.available]
  /// direkt.
  Future<void> refresh() async {
    var changed = false;
    for (final e in List.of(_entries)) {
      if (!isDocumentLocation(e.path)) continue;
      bool ok;
      try {
        ok = await isVault(path: e.path);
      } catch (_) {
        ok = false;
      }
      if (ok != e._reachable) {
        e._reachable = ok;
        changed = true;
      }
    }
    if (changed) notifyListeners();
  }

  /// Zuletzt geöffnete zuerst, dann alphabetisch.
  List<VaultEntry> get entries {
    final l = List.of(_entries);
    l.sort((a, b) {
      final la = a.lastOpened?.millisecondsSinceEpoch ?? 0;
      final lb = b.lastOpened?.millisecondsSinceEpoch ?? 0;
      if (la != lb) return lb.compareTo(la);
      return a.name.toLowerCase().compareTo(b.name.toLowerCase());
    });
    return l;
  }

  VaultEntry? find(String path) {
    final n = normalize(path);
    for (final e in _entries) {
      if (e.path == n) return e;
    }
    return null;
  }

  Future<VaultEntry> add(String path, {String? name, bool opened = false}) async {
    var e = find(path);
    if (e == null) {
      final n = normalize(path);
      e = VaultEntry(path: n, name: name ?? locationName(n));
      if (isDocumentLocation(n)) e._reachable = true; // gerade erst gewählt bzw. angelegt
      _entries.add(e);
    } else if (name != null) {
      e.name = name;
    }
    if (opened) e.lastOpened = DateTime.now();
    await _save();
    return e;
  }

  Future<void> touch(String path) async {
    final e = find(path);
    if (e == null) return;
    e.lastOpened = DateTime.now();
    await _save();
  }

  Future<void> rename(String path, String name) async {
    final e = find(path);
    if (e == null) return;
    e.name = name;
    await _save();
  }

  /// Nimmt den Tresor nur aus der Liste. Der Ordner bleibt unangetastet.
  Future<void> remove(String path) async {
    _entries.removeWhere((e) => e.path == normalize(path));
    await _save();
  }

  Future<void> _save() async {
    notifyListeners();
    await _file.parent.create(recursive: true);
    final tmp = File('${_file.path}.tmp');
    const enc = JsonEncoder.withIndent('  ');
    await tmp.writeAsString(enc.convert({'vaults': _entries.map((e) => e.toJson()).toList()}), flush: true);
    await tmp.rename(_file.path);
  }
}
