import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../registry.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'create_screen.dart';
import 'unlock_screen.dart';

/// Startseite: alle bekannten Tresore.
class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key, required this.registry});

  final VaultRegistry registry;

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  Timer? _poll;

  VaultRegistry get registry => widget.registry;

  @override
  void initState() {
    super.initState();
    registry.addListener(_changed);
    // Laufwerke kommen und gehen: Verfügbarkeit regelmäßig neu anzeigen.
    _poll = Timer.periodic(const Duration(seconds: 4), (_) => _changed());
  }

  @override
  void dispose() {
    _poll?.cancel();
    registry.removeListener(_changed);
    super.dispose();
  }

  void _changed() {
    if (mounted) setState(() {});
  }

  Future<void> _create() async {
    await Navigator.push(context, MaterialPageRoute<void>(builder: (_) => CreateScreen(registry: registry)));
  }

  Future<void> _addExisting() async {
    final dir = await host.pickFolder('Tresor-Ordner wählen');
    if (dir == null || !mounted) return;
    if (!await isVault(path: dir)) {
      if (!mounted) return;
      await showErrorDialog(
        context,
        'In diesem Ordner liegt kein Tresor (vault.json fehlt).\n\n$dir',
        title: 'Kein Tresor',
      );
      return;
    }
    final entry = await registry.add(dir);
    if (mounted) await _open(entry);
  }

  Future<void> _open(VaultEntry entry) async {
    if (!entry.available) {
      await showErrorDialog(
        context,
        'Der Ordner ist nicht erreichbar:\n${entry.path}\n\nIst das Laufwerk angeschlossen?',
        title: 'Tresor nicht gefunden',
      );
      return;
    }
    await Navigator.push(
      context,
      MaterialPageRoute<void>(builder: (_) => UnlockScreen(registry: registry, entry: entry)),
    );
  }

  Future<void> _rename(VaultEntry entry) async {
    final name = await promptName(context, title: 'Anzeigename ändern', action: 'Speichern', initial: entry.name);
    if (name != null) await registry.rename(entry.path, name);
  }

  Future<void> _forget(VaultEntry entry) async {
    final ok = await confirm(
      context,
      title: '„${entry.name}“ aus der Liste nehmen?',
      message: 'Der Tresor-Ordner selbst bleibt unverändert auf der Platte. '
          'Du kannst ihn jederzeit über „Vorhandenen öffnen“ wieder hinzufügen.',
      action: 'Aus Liste nehmen',
    );
    if (ok) await registry.remove(entry.path);
  }

  @override
  Widget build(BuildContext context) {
    final entries = registry.entries;
    return Scaffold(
      appBar: AppBar(
        title: const Row(children: [Icon(Icons.shield_outlined), SizedBox(width: 10), Text('mavinator')]),
        actions: [
          if (entries.isNotEmpty)
            TextButton.icon(
              onPressed: _addExisting,
              icon: const Icon(Icons.folder_open),
              label: const Text('Vorhandenen öffnen'),
            ),
          const SizedBox(width: 8),
        ],
      ),
      floatingActionButton: entries.isEmpty
          ? null
          : FloatingActionButton.extended(
              onPressed: _create,
              icon: const Icon(Icons.add),
              label: const Text('Neuer Tresor'),
            ),
      body: entries.isEmpty ? _empty(context) : _list(context, entries),
    );
  }

  Widget _empty(BuildContext context) {
    final t = Theme.of(context).textTheme;
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(32),
        child: Narrow(
          maxWidth: 460,
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            Icon(Icons.lock_outline, size: 72, color: Theme.of(context).colorScheme.primary),
            const SizedBox(height: 16),
            Text('Noch keine Tresore', style: t.headlineSmall),
            const SizedBox(height: 12),
            Text(
              'Ein Tresor ist ein normaler Ordner, zum Beispiel auf deiner externen SSD. '
              'Alles darin ist verschlüsselt. Zum Sichern kopierst du einfach den ganzen Ordner.',
              textAlign: TextAlign.center,
              style: t.bodyLarge,
            ),
            const SizedBox(height: 28),
            FilledButton.icon(
              onPressed: _create,
              icon: const Icon(Icons.add),
              label: const Text('Neuen Tresor anlegen'),
            ),
            const SizedBox(height: 12),
            OutlinedButton.icon(
              onPressed: _addExisting,
              icon: const Icon(Icons.folder_open),
              label: const Text('Vorhandenen Tresor öffnen'),
            ),
          ]),
        ),
      ),
    );
  }

  Widget _list(BuildContext context, List<VaultEntry> entries) {
    final scheme = Theme.of(context).colorScheme;
    return ListView(
      padding: const EdgeInsets.fromLTRB(16, 8, 16, 96),
      children: [
        Narrow(
          maxWidth: 760,
          child: Column(children: [
            for (final e in entries)
              Card(
                margin: const EdgeInsets.symmetric(vertical: 6),
                child: Builder(builder: (context) {
                  final ok = e.available;
                  return ListTile(
                    contentPadding: const EdgeInsets.fromLTRB(16, 6, 8, 6),
                    leading: CircleAvatar(
                      backgroundColor: ok ? scheme.primaryContainer : scheme.surfaceContainerHighest,
                      foregroundColor: ok ? scheme.onPrimaryContainer : scheme.outline,
                      child: Icon(ok ? Icons.lock : Icons.usb_off),
                    ),
                    title: Text(e.name),
                    subtitle: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                      Text(e.path, maxLines: 1, overflow: TextOverflow.ellipsis),
                      if (!ok)
                        Text('Nicht gefunden – Laufwerk angeschlossen?', style: TextStyle(color: scheme.error))
                      else if (e.lastOpened != null)
                        Text('Zuletzt geöffnet: ${formatDateTime(e.lastOpened!)}'),
                    ]),
                    onTap: () => _open(e),
                    trailing: PopupMenuButton<String>(
                      tooltip: 'Mehr',
                      onSelected: (v) {
                        switch (v) {
                          case 'rename':
                            _rename(e);
                          case 'reveal':
                            host.reveal(e.path).catchError((Object err) {
                              if (context.mounted) showErrorDialog(context, err);
                            });
                          case 'forget':
                            _forget(e);
                        }
                      },
                      itemBuilder: (_) => [
                        const PopupMenuItem(value: 'rename', child: Text('Anzeigename ändern…')),
                        if (ok) const PopupMenuItem(value: 'reveal', child: Text('Ordner im Dateimanager zeigen')),
                        const PopupMenuItem(value: 'forget', child: Text('Aus Liste nehmen…')),
                      ],
                    ),
                  );
                }),
              ),
          ]),
        ),
      ],
    );
  }
}
