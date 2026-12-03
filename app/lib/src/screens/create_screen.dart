import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../location.dart';
import '../registry.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'browser_screen.dart';
import 'recovery_screen.dart';

/// Neuen Tresor-Ordner anlegen.
class CreateScreen extends StatefulWidget {
  const CreateScreen({super.key, required this.registry});

  final VaultRegistry registry;

  @override
  State<CreateScreen> createState() => _CreateScreenState();
}

class _CreateScreenState extends State<CreateScreen> {
  final _form = GlobalKey<FormState>();
  final _name = TextEditingController(text: 'Tresor');
  final _pw1 = TextEditingController();
  final _pw2 = TextEditingController();
  final _pin1 = TextEditingController();
  final _pin2 = TextEditingController();
  String? _parent;
  bool _usePassword = true;
  bool _useTpm = false;
  bool _tpmPin = true;
  TpmStatus? _tpm;
  bool _pickedOnce = false;

  @override
  void initState() {
    super.initState();
    host.tpm().then((s) {
      if (mounted) setState(() => _tpm = s);
    });
  }

  @override
  void dispose() {
    for (final c in [_name, _pw1, _pw2, _pin1, _pin2]) {
      c.clear();
      c.dispose();
    }
    super.dispose();
  }

  Future<void> _pickParent() async {
    final dir = await pickFolder(context, 'Wo soll der Tresor liegen?');
    if (dir != null) setState(() => _parent = dir);
    setState(() => _pickedOnce = true);
  }

  Future<void> _create() async {
    setState(() => _pickedOnce = true);
    if (!_form.currentState!.validate() || _parent == null) return;
    final name = _name.text.trim();
    final vault = await runBusy(
      context,
      _usePassword ? 'Tresor wird angelegt … (das Passwort wird absichtlich langsam verarbeitet)' : 'Tresor wird angelegt …',
      () => OpenVault.create(
        parentDir: _parent!,
        name: name,
        password: _usePassword ? _pw1.text : null,
        useTpm: _useTpm,
        tpmPin: _useTpm && _tpmPin ? _pin1.text : null,
      ),
    );
    if (vault == null || !mounted) return;
    openVaults.add(vault);
    final words = vault.takeRecoveryWords();
    await widget.registry.add(vault.path(), name: name, opened: true);
    if (!mounted) return;
    await Navigator.push(
      context,
      MaterialPageRoute<void>(builder: (_) => RecoveryScreen(words: words, vaultName: name), fullscreenDialog: true),
    );
    if (!mounted) return;
    await Navigator.pushReplacement(
      context,
      MaterialPageRoute<void>(builder: (_) => BrowserScreen(registry: widget.registry, vault: vault, name: name)),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final tpmUsable = _tpm?.usable ?? false;
    final target = _parent == null ? null : childLabel(_parent!, _name.text.trim());
    return Scaffold(
      appBar: AppBar(title: const Text('Neuer Tresor')),
      body: Form(
        key: _form,
        child: ListView(
          padding: const EdgeInsets.all(24),
          children: [
            Narrow(
              child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                Text('Speicherort', style: t.titleMedium),
                const SizedBox(height: 8),
                Text(
                  'Der Tresor wird als neuer Ordner angelegt, z. B. auf der externen SSD. '
                  'Zum Sichern kannst du diesen Ordner später einfach kopieren.',
                  style: t.bodyMedium,
                ),
                const SizedBox(height: 12),
                OutlinedButton.icon(
                  onPressed: _pickParent,
                  icon: const Icon(Icons.folder_open),
                  label: Text(_parent == null ? 'Ordner wählen …' : locationLabel(_parent!), overflow: TextOverflow.ellipsis),
                ),
                if (_pickedOnce && _parent == null)
                  Padding(
                    padding: const EdgeInsets.only(top: 6, left: 12),
                    child: Text('Bitte einen Speicherort wählen.', style: t.bodySmall?.copyWith(color: scheme.error)),
                  ),
                const SizedBox(height: 16),
                TextFormField(
                  controller: _name,
                  decoration: const InputDecoration(labelText: 'Name des Tresor-Ordners'),
                  validator: validateName,
                  onChanged: (_) => setState(() {}),
                ),
                if (target != null) ...[
                  const SizedBox(height: 8),
                  Text('Wird angelegt: $target', style: t.bodySmall),
                ],
                const SizedBox(height: 28),
                Text('Entsperren mit', style: t.titleMedium),
                const SizedBox(height: 4),
                CheckboxListTile(
                  contentPadding: EdgeInsets.zero,
                  value: _usePassword,
                  onChanged: _useTpm ? (v) => setState(() => _usePassword = v ?? true) : null,
                  title: const Text('Passwort'),
                  subtitle: const Text('Funktioniert auf jedem Gerät.'),
                ),
                if (_usePassword) ...[
                  NewSecretFields(first: _pw1, second: _pw2, isPin: false),
                  const SizedBox(height: 8),
                ],
                CheckboxListTile(
                  contentPadding: EdgeInsets.zero,
                  value: _useTpm,
                  onChanged: tpmUsable
                      ? (v) => setState(() {
                            _useTpm = v ?? false;
                            if (!_useTpm) _usePassword = true;
                          })
                      : null,
                  title: const Text('TPM dieses Geräts (optional)'),
                  subtitle: Text(
                    _tpm == null
                        ? 'TPM wird gesucht …'
                        : tpmUsable
                            ? 'Im Alltag genügt dann eine kurze PIN. Funktioniert nur auf diesem Gerät.'
                            : _tpm!.message,
                  ),
                ),
                if (_useTpm) ...[
                  SwitchListTile(
                    contentPadding: EdgeInsets.zero,
                    value: _tpmPin,
                    onChanged: (v) => setState(() => _tpmPin = v),
                    title: const Text('PIN verlangen (empfohlen)'),
                    subtitle: const Text('Ohne PIN öffnet sich der Tresor auf diesem Gerät für jeden, der es benutzt.'),
                  ),
                  if (_tpmPin) NewSecretFields(first: _pin1, second: _pin2, isPin: true),
                ],
                const SizedBox(height: 20),
                Card(
                  color: scheme.secondaryContainer,
                  child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
                      Icon(Icons.key, color: scheme.onSecondaryContainer),
                      const SizedBox(width: 12),
                      Expanded(
                        child: Text(
                          'Zusätzlich bekommst du einen Wiederherstellungsschlüssel aus 24 Wörtern. '
                          'Damit öffnest du den Tresor, falls du das Passwort vergisst oder nach einem '
                          'Zurücksetzen bzw. auf einem neuen Gerät.',
                          style: TextStyle(color: scheme.onSecondaryContainer),
                        ),
                      ),
                    ]),
                  ),
                ),
                const SizedBox(height: 24),
                FilledButton.icon(
                  onPressed: _create,
                  icon: const Icon(Icons.lock),
                  label: const Text('Tresor anlegen'),
                ),
              ]),
            ),
          ],
        ),
      ),
    );
  }
}
