import 'package:path/path.dart' as p;

/// Wo ein Tresor liegt: meist ein Pfad. Unter Android auf USB-Laufwerken und SD-Karten ist es
/// eine Dokument-URI (`content://…`), weil Android Apps dort keine Pfade gibt. Der Rust-Kern
/// versteht beides.
bool isDocumentLocation(String location) => location.startsWith('content://');

/// Dokument-ID am Ende einer Dokument-URI, z. B. `7BBF-EC67:Ordner/Tresor`.
String? _documentId(String location) {
  try {
    final segs = Uri.parse(location).pathSegments;
    return segs.isEmpty ? null : segs.last;
  } catch (_) {
    return null;
  }
}

/// Name des Tresor-Ordners.
String locationName(String location) {
  if (!isDocumentLocation(location)) return p.basename(location);
  final id = _documentId(location) ?? '';
  final rel = id.contains(':') ? id.substring(id.indexOf(':') + 1) : id;
  final last = rel.split('/').where((s) => s.isNotEmpty).lastOrNull;
  return last ?? 'Tresor';
}

/// Lesbare Anzeige des Orts, z. B. `USB-Laufwerk 7BBF-EC67 › Ordner/Tresor`.
String locationLabel(String location) {
  if (!isDocumentLocation(location)) return location;
  final id = _documentId(location);
  if (id == null || !id.contains(':')) return location;
  final volume = id.substring(0, id.indexOf(':'));
  final rel = id.substring(id.indexOf(':') + 1);
  return rel.isEmpty ? 'Laufwerk $volume' : 'Laufwerk $volume › $rel';
}

/// Ort eines Unterordners zur Anzeige (vor dem Anlegen).
String childLabel(String parent, String name) =>
    isDocumentLocation(parent) ? '${locationLabel(parent)}/$name' : p.join(parent, name);
