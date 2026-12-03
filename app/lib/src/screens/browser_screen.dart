import 'dart:async';
import 'dart:io';

import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../registry.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'keys_screen.dart';

/// Nach so langer Untätigkeit wird der Tresor automatisch gesperrt.
const autoLockAfter = Duration(minutes: 10);

/// Eine zum Ansehen entschlüsselte Arbeitskopie.
class _TempCopy {
  _TempCopy(this.vaultPath, this.file, this.modified);

  final String vaultPath;
  final String file;
  DateTime modified;
}

/// Inhalt eines entsperrten Tresors. Besitzt den [OpenVault]: Verlassen der Seite sperrt.
class BrowserScreen extends StatefulWidget {
  const BrowserScreen({super.key, required this.registry, required this.vault, required this.name});

  final VaultRegistry registry;
  final OpenVault vault;
  final String name;

  @override
  State<BrowserScreen> createState() => _BrowserScreenState();
}

class _BrowserScreenState extends State<BrowserScreen> {
  String _dir = '';
  List<FileEntry>? _entries;
  Object? _error;
  final List<_TempCopy> _copies = [];
  final Set<_TempCopy> _changed = {};
  Timer? _watch;
  Timer? _idle;
  int _running = 0;
  final _crumbs = ScrollController();
  bool _locking = false;

  // Laufwerk
  String? _drivePath;
  bool _driveMounted = false;
  String? _driveError;
  int _driveChanges = 0;
  int _driveIdle = 0;
  int _driveOpenFiles = 0;
  Timer? _drivePoll;

  OpenVault get vault => widget.vault;

  @override
  void initState() {
    super.initState();
    openVaults.add(vault);
    _resetIdle();
    _load();
    _mountDrive();
  }

  @override
  void dispose() {
    _watch?.cancel();
    _idle?.cancel();
    _drivePoll?.cancel();
    _crumbs.dispose();
    vault.lock();
    openVaults.remove(vault);
    super.dispose();
  }

  // ---- Sperren -------------------------------------------------------------------------------

  void _resetIdle() {
    _idle?.cancel();
    _idle = Timer(autoLockAfter, _idleCheck);
  }

  void _idleCheck() {
    if (!mounted) return;
    // Wer gerade im Dateimanager mit dem Laufwerk arbeitet oder dort Dateien offen hat, ist
    // nicht untätig.
    final driveBusy = _driveMounted && (_driveIdle < autoLockAfter.inSeconds || _driveOpenFiles > 0);
    if (_running > 0 || driveBusy) {
      _idle = Timer(const Duration(minutes: 1), _idleCheck);
      return;
    }
    _lock(auto: true);
  }

  Future<void> _lock({bool auto = false}) async {
    if (_locking) return;
    _locking = true;
    _drivePoll?.cancel();
    openVaults.remove(vault);
    final messenger = ScaffoldMessenger.of(context);
    final nav = Navigator.of(context);
    await vault.lock();
    nav.popUntil((r) => r.isFirst);
    messenger.showSnackBar(SnackBar(
      content: Text(auto ? '„${widget.name}“ wurde nach Untätigkeit gesperrt.' : '„${widget.name}“ ist gesperrt.'),
    ));
  }

  // ---- Laufwerk ------------------------------------------------------------------------------

  Future<void> _mountDrive() async {
    if (!await driveSupported()) return;
    try {
      final path = await vault.mountDrive(baseDir: await host.driveBase(), name: widget.name);
      if (!mounted) return;
      setState(() {
        _drivePath = path;
        _driveMounted = true;
        _driveError = null;
      });
      _drivePoll ??= Timer.periodic(const Duration(seconds: 2), (_) => _pollDrive());
    } catch (e) {
      if (mounted) setState(() => _driveError = errorText(e));
    }
  }

  Future<void> _pollDrive() async {
    if (_locking || vault.isLocked()) return;
    final s = await vault.driveStatus();
    if (s == null || !mounted) return;
    final changed = s.changes != _driveChanges;
    setState(() {
      _driveMounted = s.mounted;
      _drivePath = s.path;
      _driveIdle = s.idleSeconds;
      _driveOpenFiles = s.openFiles;
      _driveChanges = s.changes;
    });
    if (changed) await _load();
  }

  Future<void> _openDrive() async {
    try {
      await host.open(_drivePath!);
    } catch (e) {
      if (mounted) await showErrorDialog(context, e);
    }
  }

  static String _pretty(String path) {
    final home = Platform.environment['HOME'];
    return home != null && path.startsWith('$home/') ? '~${path.substring(home.length)}' : path;
  }

  Widget _driveBanner(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final t = Theme.of(context).textTheme;
    if (_driveError != null) {
      return MaterialBanner(
        leading: const Icon(Icons.usb_off),
        content: Text(_driveError!),
        actions: [TextButton(onPressed: _mountDrive, child: const Text('Erneut versuchen'))],
      );
    }
    if (_drivePath == null) return const SizedBox.shrink();
    if (!_driveMounted) {
      return MaterialBanner(
        leading: const Icon(Icons.eject),
        content: const Text('Das Laufwerk wurde ausgehängt. Der Tresor ist aber noch entsperrt.'),
        actions: [FilledButton(onPressed: _mountDrive, child: const Text('Wieder einhängen'))],
      );
    }
    return Container(
      color: scheme.primaryContainer,
      padding: const EdgeInsets.fromLTRB(16, 10, 12, 10),
      child: Row(children: [
        Icon(Icons.storage, color: scheme.onPrimaryContainer),
        const SizedBox(width: 14),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text('Als Laufwerk geöffnet: ${_pretty(_drivePath!)}',
                style: t.titleSmall?.copyWith(color: scheme.onPrimaryContainer), overflow: TextOverflow.ellipsis),
            Text('Was du dort hineinlegst, wird automatisch verschlüsselt. Beim Sperren verschwindet das Laufwerk.',
                style: t.bodySmall?.copyWith(color: scheme.onPrimaryContainer)),
          ]),
        ),
        const SizedBox(width: 12),
        FilledButton.icon(onPressed: _openDrive, icon: const Icon(Icons.folder_open), label: const Text('Im Dateimanager öffnen')),
      ]),
    );
  }

  /// Führt eine Tresor-Aktion mit Fortschrittsdialog aus und lädt danach neu.
  Future<T?> _do<T>(String label, Future<T> Function() task) async {
    _running++;
    try {
      return await runBusy(context, label, task);
    } finally {
      _running--;
      _resetIdle();
      if (mounted) await _load();
    }
  }

  // ---- Laden & Navigation --------------------------------------------------------------------

  Future<void> _load() async {
    try {
      final list = await vault.list(dir: _dir);
      list.sort((a, b) {
        if (a.isDir != b.isDir) return a.isDir ? -1 : 1;
        return a.name.toLowerCase().compareTo(b.name.toLowerCase());
      });
      if (mounted) {
        setState(() {
          _entries = list;
          _error = null;
        });
      }
    } catch (e) {
      if (!mounted) return;
      if (e is BridgeError && e.kind == ErrorKind.notFound && _dir.isNotEmpty) {
        // Ordner gibt es nicht mehr (umbenannt/gelöscht): eine Ebene hoch.
        return _go(_parentOf(_dir));
      }
      setState(() => _error = e);
    }
  }

  void _go(String dir) {
    setState(() {
      _dir = dir;
      _entries = null;
    });
    // Bei tiefen Pfaden das Ende der Pfadleiste zeigen.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (_crumbs.hasClients) _crumbs.jumpTo(_crumbs.position.maxScrollExtent);
    });
    _load();
  }

  static String _parentOf(String path) {
    final i = path.lastIndexOf('/');
    return i < 0 ? '' : path.substring(0, i);
  }

  static String _join(String dir, String name) => dir.isEmpty ? name : '$dir/$name';

  // ---- Aktionen ------------------------------------------------------------------------------

  Future<void> _open(FileEntry e) async {
    final file = await _do('„${e.name}“ wird entschlüsselt …', () => vault.openTemp(path: e.path));
    if (file == null || !mounted) return;
    _copies.add(_TempCopy(e.path, file, File(file).lastModifiedSync()));
    _watch ??= Timer.periodic(const Duration(seconds: 2), (_) => _checkCopies());
    try {
      await host.open(file);
    } catch (err) {
      if (mounted) await showErrorDialog(context, err);
    }
  }

  /// Wurde eine geöffnete Arbeitskopie bearbeitet und gespeichert?
  void _checkCopies() {
    var changed = false;
    for (final c in _copies) {
      final f = File(c.file);
      if (!f.existsSync()) continue;
      if (f.lastModifiedSync() != c.modified && _changed.add(c)) changed = true;
    }
    if (changed && mounted) setState(() {});
  }

  Future<void> _saveCopy(_TempCopy c) async {
    final r = await _do(
      'Änderungen werden verschlüsselt …',
      () => vault.importPaths(sources: [c.file], destDir: _parentOf(c.vaultPath)),
    );
    if (r == null) return;
    c.modified = File(c.file).lastModifiedSync();
    setState(() => _changed.remove(c));
    if (mounted) showMessage(context, 'Änderungen an „${c.vaultPath.split('/').last}“ gespeichert.');
  }

  Future<void> _addFiles() async {
    final files = await host.pickFiles();
    if (files.isEmpty) return;
    await _import(files);
  }

  Future<void> _addFolder() async {
    final dir = await pickFolder(context, 'Ordner zum Hinzufügen wählen', allowDocument: false);
    if (dir == null) return;
    await _import([dir]);
  }

  Future<void> _import(List<String> sources) async {
    if (!mounted) return;
    final r = await _do('Wird verschlüsselt …', () => vault.importPaths(sources: sources, destDir: _dir));
    if (r == null || !mounted) return;
    await _report(r, '${filesText(r.files)} (${formatSize(r.bytes)}) verschlüsselt hinzugefügt. '
        'Die Originale sind unverändert – lösche sie selbst, falls sie nur noch im Tresor liegen sollen.');
  }

  Future<void> _export(FileEntry? e) async {
    final target = await pickFolder(context, 'Wohin entschlüsseln?', allowDocument: false);
    if (target == null || !mounted) return;
    final path = e?.path ?? '';
    final label = e == null ? 'Tresor' : '„${e.name}“';
    TransferResult? r;
    try {
      _running++;
      r = await runBusy(
        context,
        '$label wird entschlüsselt …',
        () => vault.exportTo(path: path, targetDir: target, overwrite: false),
        rethrowIf: (err) => err is BridgeError && err.kind == ErrorKind.exists,
      );
    } on BridgeError {
      if (!mounted) return;
      final ok = await confirm(
        context,
        title: 'Überschreiben?',
        message: 'Im Zielordner gibt es schon „${e?.name ?? widget.name}“. Ersetzen?',
        action: 'Überschreiben',
        destructive: true,
      );
      if (!ok || !mounted) return;
      r = await runBusy(context, '$label wird entschlüsselt …', () => vault.exportTo(path: path, targetDir: target, overwrite: true));
    } finally {
      _running--;
      _resetIdle();
    }
    if (r == null || !mounted) return;
    await _report(r, '${filesText(r.files)} (${formatSize(r.bytes)}) entschlüsselt nach $target');
  }

  Future<void> _report(TransferResult r, String ok) async {
    if (r.errors.isEmpty) return showMessage(context, ok);
    await showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Nicht alles hat geklappt'),
        content: SizedBox(
          width: 520,
          child: SingleChildScrollView(child: SelectableText('$ok\n\nProbleme:\n${r.errors.join('\n')}')),
        ),
        actions: [TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('OK'))],
      ),
    );
  }

  Future<void> _newFolder() async {
    final name = await promptName(context, title: 'Neuer Ordner', action: 'Anlegen');
    if (name == null) return;
    await _do('Ordner wird angelegt …', () => vault.createFolder(path: _join(_dir, name)));
  }

  Future<void> _rename(FileEntry e) async {
    final name = await promptName(context, title: 'Umbenennen', action: 'Umbenennen', initial: e.name);
    if (name == null || name == e.name) return;
    await _do('Wird umbenannt …', () => vault.rename(from: e.path, to: _join(_parentOf(e.path), name)));
  }

  Future<void> _delete(FileEntry e) async {
    final ok = await confirm(
      context,
      title: '„${e.name}“ löschen?',
      message: e.isDir
          ? 'Der Ordner wird mit allem Inhalt aus dem Tresor gelöscht. Das lässt sich nicht rückgängig machen.'
          : 'Die Datei wird aus dem Tresor gelöscht. Das lässt sich nicht rückgängig machen.',
      action: 'Löschen',
      destructive: true,
    );
    if (!ok) return;
    await _do('Wird gelöscht …', () => vault.delete(path: e.path));
  }

  Future<void> _verify() async {
    final r = await _do('Alle Dateien werden geprüft …', () => vault.verify());
    if (r == null || !mounted) return;
    final lines = [
      '${filesText(r.filesOk)} in Ordnung.',
      if (r.damaged.isNotEmpty) '\nBeschädigt:\n${r.damaged.join('\n')}',
      if (r.orphans > 0) '\n${r.orphans} nicht mehr benötigte Datenblöcke belegen noch Platz.',
      if (r.skippedIndexGenerations > 0)
        '\n${r.skippedIndexGenerations} ältere Inhaltsverzeichnisse waren nicht lesbar (das neueste ist in Ordnung).',
    ];
    final cleanUp = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        icon: Icon(r.damaged.isEmpty ? Icons.verified : Icons.report_problem),
        title: Text(r.damaged.isEmpty ? 'Alles in Ordnung' : 'Probleme gefunden'),
        content: SizedBox(width: 520, child: SingleChildScrollView(child: SelectableText(lines.join('\n')))),
        actions: [
          if (r.orphans > 0) TextButton(onPressed: () => Navigator.pop(ctx, true), child: const Text('Platz freigeben')),
          FilledButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('OK')),
        ],
      ),
    );
    if (cleanUp == true) await _cleanUp();
  }

  Future<void> _cleanUp() async {
    final n = await _do('Wird aufgeräumt …', () => vault.cleanUp());
    if (n != null && mounted) showMessage(context, n == 0 ? 'Nichts zu tun.' : '$n Datenblöcke gelöscht.');
  }

  Future<void> _keys() async {
    await Navigator.push(context, MaterialPageRoute<void>(builder: (_) => KeysScreen(vault: vault, name: widget.name)));
    _resetIdle();
  }

  // ---- Oberfläche ----------------------------------------------------------------------------

  @override
  Widget build(BuildContext context) {
    return PopScope(
      canPop: _dir.isEmpty,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _go(_parentOf(_dir));
      },
      child: Listener(
        onPointerDown: (_) => _resetIdle(),
        onPointerSignal: (_) => _resetIdle(),
        child: Scaffold(
          appBar: AppBar(
            automaticallyImplyLeading: false,
            title: Text(widget.name),
            actions: [
              if (MediaQuery.sizeOf(context).width >= 600)
                TextButton.icon(onPressed: _lock, icon: const Icon(Icons.lock), label: const Text('Sperren'))
              else
                IconButton(tooltip: 'Sperren', icon: const Icon(Icons.lock), onPressed: _lock),
              IconButton(tooltip: 'Neuer Ordner', icon: const Icon(Icons.create_new_folder_outlined), onPressed: _newFolder),
              PopupMenuButton<String>(
                tooltip: 'Mehr',
                onSelected: (v) => switch (v) {
                  'keys' => _keys(),
                  'export' => _export(null),
                  'verify' => _verify(),
                  'cleanup' => _cleanUp(),
                  _ => null,
                },
                itemBuilder: (_) => const [
                  PopupMenuItem(value: 'keys', child: ListTile(leading: Icon(Icons.key), title: Text('Schlüssel verwalten'))),
                  PopupMenuItem(value: 'export', child: ListTile(leading: Icon(Icons.download), title: Text('Alles entschlüsseln nach …'))),
                  PopupMenuItem(value: 'verify', child: ListTile(leading: Icon(Icons.fact_check_outlined), title: Text('Tresor prüfen'))),
                  PopupMenuItem(value: 'cleanup', child: ListTile(leading: Icon(Icons.cleaning_services_outlined), title: Text('Platz freigeben'))),
                ],
              ),
            ],
          ),
          floatingActionButton: _AddButton(onFiles: _addFiles, onFolder: _addFolder),
          body: Column(children: [
            _driveBanner(context),
            _breadcrumbs(context),
            for (final c in _changed) _changedBanner(c),
            const Divider(height: 1),
            Expanded(child: _body(context)),
          ]),
        ),
      ),
    );
  }

  Widget _breadcrumbs(BuildContext context) {
    final parts = _dir.isEmpty ? <String>[] : _dir.split('/');
    return SizedBox(
      height: 48,
      child: ListView(
        controller: _crumbs,
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.symmetric(horizontal: 8),
        children: [
          Row(children: [
            TextButton.icon(
              onPressed: _dir.isEmpty ? null : () => _go(''),
              icon: const Icon(Icons.home_outlined, size: 20),
              label: Text(widget.name),
            ),
            for (var i = 0; i < parts.length; i++) ...[
              const Icon(Icons.chevron_right, size: 18),
              TextButton(
                onPressed: i == parts.length - 1 ? null : () => _go(parts.sublist(0, i + 1).join('/')),
                child: Text(parts[i]),
              ),
            ],
          ]),
        ],
      ),
    );
  }

  Widget _changedBanner(_TempCopy c) {
    return MaterialBanner(
      leading: const Icon(Icons.edit_document),
      content: Text('„${c.vaultPath.split('/').last}“ wurde bearbeitet. Die Änderung ist noch nicht im Tresor.'),
      actions: [
        TextButton(onPressed: () => setState(() => _changed.remove(c)), child: const Text('Ignorieren')),
        FilledButton(onPressed: () => _saveCopy(c), child: const Text('In Tresor speichern')),
      ],
    );
  }

  Widget _body(BuildContext context) {
    if (_error != null) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Text(errorText(_error!), style: TextStyle(color: Theme.of(context).colorScheme.error)),
        ),
      );
    }
    final entries = _entries;
    if (entries == null) return const Center(child: CircularProgressIndicator());
    if (entries.isEmpty) {
      final t = Theme.of(context).textTheme;
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(32),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            Icon(Icons.folder_open, size: 64, color: Theme.of(context).colorScheme.outline),
            const SizedBox(height: 12),
            Text(_dir.isEmpty ? 'Der Tresor ist leer' : 'Dieser Ordner ist leer', style: t.titleMedium),
            const SizedBox(height: 8),
            const Text('Füge über „Hinzufügen“ Dateien oder Ordner hinzu. Sie werden dabei verschlüsselt.',
                textAlign: TextAlign.center),
          ]),
        ),
      );
    }
    return ListView.builder(
      padding: const EdgeInsets.only(bottom: 96),
      itemCount: entries.length,
      itemBuilder: (context, i) {
        final e = entries[i];
        return ListTile(
          leading: Icon(e.isDir ? Icons.folder : _iconFor(e.name),
              color: e.isDir ? Theme.of(context).colorScheme.primary : null),
          title: Text(e.name),
          subtitle: Text(e.isDir
              ? 'Ordner'
              : [formatSize(e.size), if (e.mtime > 0) formatDateTime(fromUnix(e.mtime))].join(' · ')),
          onTap: () => e.isDir ? _go(e.path) : _open(e),
          trailing: PopupMenuButton<String>(
            tooltip: 'Aktionen',
            onSelected: (v) => switch (v) {
              'open' => e.isDir ? _go(e.path) : _open(e),
              'export' => _export(e),
              'rename' => _rename(e),
              'delete' => _delete(e),
              _ => null,
            },
            itemBuilder: (_) => [
              const PopupMenuItem(value: 'open', child: Text('Öffnen')),
              const PopupMenuItem(value: 'export', child: Text('Entschlüsseln nach …')),
              const PopupMenuItem(value: 'rename', child: Text('Umbenennen …')),
              const PopupMenuItem(value: 'delete', child: Text('Löschen …')),
            ],
          ),
        );
      },
    );
  }

  static IconData _iconFor(String name) {
    final ext = name.contains('.') ? name.split('.').last.toLowerCase() : '';
    return switch (ext) {
      'pdf' => Icons.picture_as_pdf_outlined,
      'jpg' || 'jpeg' || 'png' || 'gif' || 'webp' || 'heic' || 'bmp' || 'svg' => Icons.image_outlined,
      'mp4' || 'mkv' || 'mov' || 'avi' || 'webm' => Icons.movie_outlined,
      'mp3' || 'flac' || 'ogg' || 'wav' || 'm4a' || 'opus' => Icons.audio_file_outlined,
      'zip' || 'tar' || 'gz' || '7z' || 'rar' || 'xz' || 'zst' => Icons.folder_zip_outlined,
      'txt' || 'md' || 'odt' || 'doc' || 'docx' || 'rtf' => Icons.description_outlined,
      'ods' || 'xls' || 'xlsx' || 'csv' => Icons.table_chart_outlined,
      _ => Icons.insert_drive_file_outlined,
    };
  }
}

class _AddButton extends StatelessWidget {
  const _AddButton({required this.onFiles, required this.onFolder});

  final VoidCallback onFiles;
  final VoidCallback onFolder;

  @override
  Widget build(BuildContext context) {
    return MenuAnchor(
      menuChildren: [
        MenuItemButton(leadingIcon: const Icon(Icons.upload_file), onPressed: onFiles, child: const Text('Dateien …')),
        MenuItemButton(leadingIcon: const Icon(Icons.drive_folder_upload), onPressed: onFolder, child: const Text('Ordner …')),
      ],
      builder: (context, controller, _) => FloatingActionButton.extended(
        onPressed: () => controller.isOpen ? controller.close() : controller.open(),
        icon: const Icon(Icons.add),
        label: const Text('Hinzufügen'),
      ),
    );
  }
}
