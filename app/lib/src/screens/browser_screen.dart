import 'dart:async';
import 'dart:io';

import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../names.dart';
import '../registry.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'keys_screen.dart';

/// After this much inactivity, the vault is locked automatically.
const autoLockAfter = Duration(minutes: 10);

/// A working copy decrypted for viewing.
class _TempCopy {
  _TempCopy(this.vaultPath, this.file, this.modified);

  final String vaultPath;
  final String file;
  DateTime modified;
}

/// Contents of an unlocked vault. Owns the [OpenVault]: leaving the screen locks it.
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

  // Drive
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

  // ---- Locking -------------------------------------------------------------------------------

  void _resetIdle() {
    _idle?.cancel();
    _idle = Timer(autoLockAfter, _idleCheck);
  }

  void _idleCheck() {
    if (!mounted) return;
    // Someone working with the drive in the file manager, or with files open there, is not
    // idle.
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
    // Windows does not delete files that another program has open.
    final left = {
      for (final c in _copies)
        if (File(c.file).existsSync()) visibleName(c.vaultPath.split('/').last),
    };
    nav.popUntil((r) => r.isFirst);
    messenger.showSnackBar(SnackBar(
      content: Text(auto ? '"${widget.name}" was locked after inactivity.' : '"${widget.name}" is locked.'),
    ));
    if (left.isEmpty || !nav.mounted) return;
    await showErrorDialog(
      nav.context,
      'The vault is locked, but another program still has decrypted copies open:\n\n${left.join('\n')}\n\n'
      'Close them. mavinator then deletes the copies, or does so the next time it starts. '
      'Changes you make there now are not saved to the vault.',
      title: 'Decrypted copies still open',
    );
  }

  // ---- Drive ---------------------------------------------------------------------------------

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
        actions: [TextButton(onPressed: _mountDrive, child: const Text('Try again'))],
      );
    }
    if (_drivePath == null) return const SizedBox.shrink();
    if (!_driveMounted) {
      return MaterialBanner(
        leading: const Icon(Icons.eject),
        content: const Text('The drive was unmounted. The vault is still unlocked, though.'),
        actions: [FilledButton(onPressed: _mountDrive, child: const Text('Mount again'))],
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
            Text('Mounted as a drive: ${_pretty(_drivePath!)}',
                style: t.titleSmall?.copyWith(color: scheme.onPrimaryContainer), overflow: TextOverflow.ellipsis),
            Text('Anything you put there is encrypted automatically. The drive disappears when you lock the vault.',
                style: t.bodySmall?.copyWith(color: scheme.onPrimaryContainer)),
          ]),
        ),
        const SizedBox(width: 12),
        FilledButton.icon(onPressed: _openDrive, icon: const Icon(Icons.folder_open), label: const Text('Open in file manager')),
      ]),
    );
  }

  /// Runs a vault action with a progress dialog and reloads afterwards.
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

  // ---- Loading & navigation ------------------------------------------------------------------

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
        // The folder no longer exists (renamed/deleted): go up one level.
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
    // For deep paths, show the end of the path bar.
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

  // ---- Actions -------------------------------------------------------------------------------

  Future<void> _open(FileEntry e) async {
    if (canRunCode(e.name)) {
      final ok = await confirm(
        context,
        title: 'Open "${visibleName(e.name)}"?',
        message: 'This file is a program or can start one. It could read, change or delete your files. '
            'Only open it if you trust whoever put it in the vault.',
        action: 'Open anyway',
        destructive: true,
      );
      if (!ok || !mounted) return;
    }
    final file = await _do('Decrypting "${visibleName(e.name)}"…', () => vault.openTemp(path: e.path));
    if (file == null || !mounted) return;
    _copies.add(_TempCopy(e.path, file, File(file).lastModifiedSync()));
    _watch ??= Timer.periodic(const Duration(seconds: 2), (_) => _checkCopies());
    try {
      await host.open(file);
    } catch (err) {
      if (mounted) await showErrorDialog(context, err);
    }
  }

  /// Has an opened working copy been edited and saved?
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
      'Encrypting changes…',
      () => vault.importPaths(sources: [c.file], destDir: _parentOf(c.vaultPath)),
    );
    if (r == null) return;
    c.modified = File(c.file).lastModifiedSync();
    setState(() => _changed.remove(c));
    if (mounted) showMessage(context, 'Saved changes to "${visibleName(c.vaultPath.split('/').last)}".');
  }

  Future<void> _addFiles() async {
    final files = await host.pickFiles();
    if (files.isEmpty) return;
    await _import(files);
  }

  Future<void> _addFolder() async {
    final dir = await pickFolder(context, 'Choose folder to add', allowDocument: false);
    if (dir == null) return;
    await _import([dir]);
  }

  Future<void> _import(List<String> sources) async {
    if (!mounted) return;
    final r = await _do('Encrypting…', () => vault.importPaths(sources: sources, destDir: _dir));
    if (r == null || !mounted) return;
    await _report(r, 'Encrypted and added ${filesText(r.files)} (${formatSize(r.bytes)}). '
        'The originals are unchanged. Delete them yourself if they should only be in the vault.');
  }

  Future<void> _export(FileEntry? e) async {
    final target = await pickFolder(context, 'Choose where to decrypt', allowDocument: false);
    if (target == null || !mounted) return;
    final path = e?.path ?? '';
    final label = e == null ? 'vault' : '"${visibleName(e.name)}"';
    TransferResult? r;
    try {
      _running++;
      r = await runBusy(
        context,
        'Decrypting $label…',
        () => vault.exportTo(path: path, targetDir: target, overwrite: false),
        rethrowIf: (err) => err is BridgeError && err.kind == ErrorKind.exists,
      );
    } on BridgeError {
      if (!mounted) return;
      final ok = await confirm(
        context,
        title: 'Overwrite?',
        message: 'The target folder already contains "${visibleName(e?.name ?? widget.name)}". Replace it?',
        action: 'Overwrite',
        destructive: true,
      );
      if (!ok || !mounted) return;
      r = await runBusy(context, 'Decrypting $label…', () => vault.exportTo(path: path, targetDir: target, overwrite: true));
    } finally {
      _running--;
      _resetIdle();
    }
    if (r == null || !mounted) return;
    await _report(r, 'Decrypted ${filesText(r.files)} (${formatSize(r.bytes)}) to $target');
  }

  Future<void> _report(TransferResult r, String ok) async {
    if (r.errors.isEmpty) return showMessage(context, ok);
    await showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Not everything worked'),
        content: SizedBox(
          width: 520,
          child: SingleChildScrollView(child: SelectableText('$ok\n\nProblems:\n${r.errors.map(visibleName).join('\n')}')),
        ),
        actions: [TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('OK'))],
      ),
    );
  }

  Future<void> _newFolder() async {
    final name = await promptName(context, title: 'New folder', action: 'Create');
    if (name == null) return;
    await _do('Creating folder…', () => vault.createFolder(path: _join(_dir, name)));
  }

  Future<void> _rename(FileEntry e) async {
    final name = await promptName(context, title: 'Rename', action: 'Rename', initial: e.name);
    if (name == null || name == e.name) return;
    await _do('Renaming…', () => vault.rename(from: e.path, to: _join(_parentOf(e.path), name)));
  }

  Future<void> _delete(FileEntry e) async {
    final ok = await confirm(
      context,
      title: 'Delete "${visibleName(e.name)}"?',
      message: e.isDir
          ? 'The folder and everything in it will be deleted from the vault. This cannot be undone.'
          : 'The file will be deleted from the vault. This cannot be undone.',
      action: 'Delete',
      destructive: true,
    );
    if (!ok) return;
    await _do('Deleting…', () => vault.delete(path: e.path));
  }

  Future<void> _verify() async {
    final r = await _do('Checking all files…', () => vault.verify());
    if (r == null || !mounted) return;
    final lines = [
      '${filesText(r.filesOk)} OK.',
      if (r.damaged.isNotEmpty) '\nDamaged:\n${r.damaged.map(visibleName).join('\n')}',
      if (r.orphans > 0) '\n${r.orphans} data blocks that are no longer needed still take up space.',
      if (r.skippedIndexGenerations > 0)
        '\n${r.skippedIndexGenerations} older indexes could not be read (the newest one is OK).',
    ];
    final cleanUp = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        icon: Icon(r.damaged.isEmpty ? Icons.verified : Icons.report_problem),
        title: Text(r.damaged.isEmpty ? 'Everything is OK' : 'Problems found'),
        content: SizedBox(width: 520, child: SingleChildScrollView(child: SelectableText(lines.join('\n')))),
        actions: [
          if (r.orphans > 0) TextButton(onPressed: () => Navigator.pop(ctx, true), child: const Text('Free up space')),
          FilledButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('OK')),
        ],
      ),
    );
    if (cleanUp == true) await _cleanUp();
  }

  Future<void> _cleanUp() async {
    final n = await _do('Cleaning up…', () => vault.cleanUp());
    if (n != null && mounted) showMessage(context, n == 0 ? 'Nothing to do.' : 'Deleted $n data blocks.');
  }

  Future<void> _keys() async {
    await Navigator.push(context, MaterialPageRoute<void>(builder: (_) => KeysScreen(vault: vault, name: widget.name)));
    _resetIdle();
  }

  // ---- UI ------------------------------------------------------------------------------------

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
                TextButton.icon(onPressed: _lock, icon: const Icon(Icons.lock), label: const Text('Lock'))
              else
                IconButton(tooltip: 'Lock', icon: const Icon(Icons.lock), onPressed: _lock),
              IconButton(tooltip: 'New folder', icon: const Icon(Icons.create_new_folder_outlined), onPressed: _newFolder),
              PopupMenuButton<String>(
                tooltip: 'More',
                onSelected: (v) => switch (v) {
                  'keys' => _keys(),
                  'export' => _export(null),
                  'verify' => _verify(),
                  'cleanup' => _cleanUp(),
                  _ => null,
                },
                itemBuilder: (_) => const [
                  PopupMenuItem(value: 'keys', child: ListTile(leading: Icon(Icons.key), title: Text('Manage keys'))),
                  PopupMenuItem(value: 'export', child: ListTile(leading: Icon(Icons.download), title: Text('Decrypt everything to…'))),
                  PopupMenuItem(value: 'verify', child: ListTile(leading: Icon(Icons.fact_check_outlined), title: Text('Verify vault'))),
                  PopupMenuItem(value: 'cleanup', child: ListTile(leading: Icon(Icons.cleaning_services_outlined), title: Text('Free up space'))),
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
                child: Text(visibleName(parts[i])),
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
      content: Text('"${visibleName(c.vaultPath.split('/').last)}" was edited. The change is not in the vault yet.'),
      actions: [
        TextButton(onPressed: () => setState(() => _changed.remove(c)), child: const Text('Ignore')),
        FilledButton(onPressed: () => _saveCopy(c), child: const Text('Save to vault')),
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
            Text(_dir.isEmpty ? 'The vault is empty' : 'This folder is empty', style: t.titleMedium),
            const SizedBox(height: 8),
            const Text('Use "Add" to add files or folders. They are encrypted along the way.',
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
          title: Text(visibleName(e.name)),
          subtitle: Text(e.isDir
              ? 'Folder'
              : [formatSize(e.size), if (e.mtime > 0) formatDateTime(fromUnix(e.mtime))].join(' · ')),
          onTap: () => e.isDir ? _go(e.path) : _open(e),
          trailing: PopupMenuButton<String>(
            tooltip: 'Actions',
            onSelected: (v) => switch (v) {
              'open' => e.isDir ? _go(e.path) : _open(e),
              'export' => _export(e),
              'rename' => _rename(e),
              'delete' => _delete(e),
              _ => null,
            },
            itemBuilder: (_) => [
              const PopupMenuItem(value: 'open', child: Text('Open')),
              const PopupMenuItem(value: 'export', child: Text('Decrypt to…')),
              const PopupMenuItem(value: 'rename', child: Text('Rename…')),
              const PopupMenuItem(value: 'delete', child: Text('Delete…')),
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
        MenuItemButton(leadingIcon: const Icon(Icons.upload_file), onPressed: onFiles, child: const Text('Files…')),
        MenuItemButton(leadingIcon: const Icon(Icons.drive_folder_upload), onPressed: onFolder, child: const Text('Folder…')),
      ],
      builder: (context, controller, _) => FloatingActionButton.extended(
        onPressed: () => controller.isOpen ? controller.close() : controller.open(),
        icon: const Icon(Icons.add),
        label: const Text('Add'),
      ),
    );
  }
}
