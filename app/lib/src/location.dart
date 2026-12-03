import 'package:path/path.dart' as p;

/// Where a vault lives: usually a path. On Android, on USB drives and SD cards it is a
/// document URI (`content://…`), because Android doesn't give apps paths there. The Rust core
/// understands both.
bool isDocumentLocation(String location) => location.startsWith('content://');

/// Document ID at the end of a document URI, e.g. `7BBF-EC67:Folder/Vault`.
String? _documentId(String location) {
  try {
    final segs = Uri.parse(location).pathSegments;
    return segs.isEmpty ? null : segs.last;
  } catch (_) {
    return null;
  }
}

/// Name of the vault folder.
String locationName(String location) {
  if (!isDocumentLocation(location)) return p.basename(location);
  final id = _documentId(location) ?? '';
  final rel = id.contains(':') ? id.substring(id.indexOf(':') + 1) : id;
  final last = rel.split('/').where((s) => s.isNotEmpty).lastOrNull;
  return last ?? 'Vault';
}

/// Readable form of the location, e.g. `Drive 7BBF-EC67 › Folder/Vault`.
String locationLabel(String location) {
  if (!isDocumentLocation(location)) return location;
  final id = _documentId(location);
  if (id == null || !id.contains(':')) return location;
  final volume = id.substring(0, id.indexOf(':'));
  final rel = id.substring(id.indexOf(':') + 1);
  return rel.isEmpty ? 'Drive $volume' : 'Drive $volume › $rel';
}

/// Location of a subfolder for display (before it is created).
String childLabel(String parent, String name) =>
    isDocumentLocation(parent) ? '${locationLabel(parent)}/$name' : p.join(parent, name);
