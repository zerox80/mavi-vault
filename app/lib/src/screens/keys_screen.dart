import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'recovery_screen.dart';

/// Schlüssel-Slots eines entsperrten Tresors: Passwort, TPM, Wiederherstellungsschlüssel.
class KeysScreen extends StatefulWidget {
  const KeysScreen({super.key, required this.vault, required this.name});

  final OpenVault vault;
  final String name;

  @override
  State<KeysScreen> createState() => _KeysScreenState();
}

class _KeysScreenState extends State<KeysScreen> {
  VaultInfo? _info;
  TpmStatus? _tpm;
  Object? _error;

  OpenVault get vault => widget.vault;

  @override
  void initState() {
    super.initState();
    _load();
    host.tpm().then((s) {
      if (mounted) setState(() => _tpm = s);
    });
  }

  Future<void> _load() async {
    try {
      final info = await vault.info();
      if (mounted) setState(() => _info = info);
    } catch (e) {
      if (mounted) setState(() => _error = e);
    }
  }

  Future<void> _addPassword({SlotInfo? replacing}) async {
    final pw = await _askSecret(isPin: false, title: replacing == null ? 'Passwort hinzufügen' : 'Passwort ändern');
    if (pw == null || !mounted) return;
    final ok = await runBusy(context, 'Passwort wird gespeichert …', () async {
      await vault.addPassword(password: pw);
      if (replacing != null) await vault.removeSlot(id: replacing.id);
      return true;
    });
    await _load();
    if (ok == true && mounted) showMessage(context, replacing == null ? 'Passwort hinzugefügt.' : 'Passwort geändert.');
  }

  Future<void> _addTpm() async {
    final pin = await _askTpmPin();
    if (pin == null || !mounted) return;
    final ok = await runBusy(context, 'TPM-Schlüssel wird angelegt …', () async {
      await vault.addTpm(pin: pin.isEmpty ? null : pin);
      return true;
    });
    await _load();
    if (ok == true && mounted) showMessage(context, 'Dieses Gerät kann den Tresor jetzt mit dem TPM öffnen.');
  }

  Future<void> _newRecovery() async {
    final go = await confirm(
      context,
      title: 'Neuen Wiederherstellungsschlüssel erzeugen?',
      message: 'Du bekommst 24 neue Wörter. Der bisherige Schlüssel bleibt gültig, bis du ihn hier entfernst.',
      action: 'Erzeugen',
    );
    if (!go || !mounted) return;
    final words = await runBusy(context, 'Schlüssel wird erzeugt …', () => vault.newRecoveryKey());
    if (words == null || !mounted) return;
    await Navigator.push(
      context,
      MaterialPageRoute<void>(builder: (_) => RecoveryScreen(words: words, vaultName: widget.name), fullscreenDialog: true),
    );
    await _load();
  }

  Future<void> _remove(SlotInfo s) async {
    final ok = await confirm(
      context,
      title: '${_title(s)} entfernen?',
      message: 'Danach lässt sich der Tresor damit nicht mehr öffnen. '
          'Alte Kopien des Tresor-Ordners (Backups) behalten ihre damaligen Schlüssel.',
      action: 'Entfernen',
      destructive: true,
    );
    if (!ok || !mounted) return;
    await runBusy(context, 'Wird entfernt …', () => vault.removeSlot(id: s.id));
    await _load();
  }

  Future<String?> _askSecret({required bool isPin, required String title}) {
    final a = TextEditingController();
    final b = TextEditingController();
    final form = GlobalKey<FormState>();
    return showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: SizedBox(
          width: 420,
          child: Form(key: form, child: NewSecretFields(first: a, second: b, isPin: isPin, autofocus: true)),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Abbrechen')),
          FilledButton(
            onPressed: () {
              if (form.currentState!.validate()) Navigator.pop(ctx, a.text);
            },
            child: const Text('Speichern'),
          ),
        ],
      ),
    ).whenComplete(() {
      a.dispose();
      b.dispose();
    });
  }

  /// Gibt die PIN zurück, `''` für „ohne PIN“, `null` bei Abbruch.
  Future<String?> _askTpmPin() {
    final a = TextEditingController();
    final b = TextEditingController();
    final form = GlobalKey<FormState>();
    var withPin = true;
    return showDialog<String>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setLocal) => AlertDialog(
          title: const Text('TPM dieses Geräts hinzufügen'),
          content: SizedBox(
            width: 420,
            child: Form(
              key: form,
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  value: withPin,
                  onChanged: (v) => setLocal(() => withPin = v),
                  title: const Text('PIN verlangen (empfohlen)'),
                ),
                if (withPin) NewSecretFields(first: a, second: b, isPin: true, autofocus: true),
              ]),
            ),
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Abbrechen')),
            FilledButton(
              onPressed: () {
                if (!withPin) return Navigator.pop(ctx, '');
                if (form.currentState!.validate()) Navigator.pop(ctx, a.text);
              },
              child: const Text('Hinzufügen'),
            ),
          ],
        ),
      ),
    ).whenComplete(() {
      a.dispose();
      b.dispose();
    });
  }

  static String _title(SlotInfo s) => switch (s.slotType) {
        SlotType.password => 'Passwort',
        SlotType.recovery => 'Wiederherstellungsschlüssel',
        SlotType.tpm => 'TPM ${s.label}',
        SlotType.otherHardware => 'Geräteschlüssel ${s.label}',
      };

  static IconData _icon(SlotInfo s) => switch (s.slotType) {
        SlotType.password => Icons.password,
        SlotType.recovery => Icons.key,
        SlotType.tpm => Icons.memory,
        SlotType.otherHardware => Icons.phonelink_lock,
      };

  @override
  Widget build(BuildContext context) {
    final t = Theme.of(context).textTheme;
    final info = _info;
    final hasOwnTpm = info?.slots.any((s) => s.slotType == SlotType.tpm && s.thisDevice) ?? false;
    final tpmUsable = _tpm?.usable ?? false;
    return Scaffold(
      appBar: AppBar(title: const Text('Schlüssel')),
      body: _error != null
          ? Center(child: Text(errorText(_error!)))
          : info == null
              ? const Center(child: CircularProgressIndicator())
              : ListView(
                  padding: const EdgeInsets.all(16),
                  children: [
                    Narrow(
                      maxWidth: 720,
                      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                        Padding(
                          padding: const EdgeInsets.fromLTRB(8, 0, 8, 12),
                          child: Text(
                            'Jeder dieser Schlüssel öffnet den Tresor für sich allein. '
                            'Mindestens ein Passwort oder Wiederherstellungsschlüssel bleibt immer erhalten, '
                            'damit der Tresor auch ohne dieses Gerät zu öffnen ist.',
                            style: t.bodyMedium,
                          ),
                        ),
                        Card(
                          child: Column(children: [
                            for (final s in info.slots)
                              ListTile(
                                leading: Icon(_icon(s)),
                                title: Text(_title(s)),
                                subtitle: Text([
                                  'angelegt ${formatDate(fromUnix(s.created))}',
                                  if (s.slotType == SlotType.tpm || s.slotType == SlotType.otherHardware)
                                    s.needsPin ? 'mit PIN' : 'ohne PIN',
                                  if (s.thisDevice) 'dieses Gerät',
                                ].join(' · ')),
                                trailing: PopupMenuButton<String>(
                                  tooltip: 'Aktionen',
                                  onSelected: (v) => switch (v) {
                                    'change' => _addPassword(replacing: s),
                                    'remove' => _remove(s),
                                    _ => null,
                                  },
                                  itemBuilder: (_) => [
                                    if (s.slotType == SlotType.password)
                                      const PopupMenuItem(value: 'change', child: Text('Ändern …')),
                                    const PopupMenuItem(value: 'remove', child: Text('Entfernen …')),
                                  ],
                                ),
                              ),
                          ]),
                        ),
                        const SizedBox(height: 20),
                        Wrap(spacing: 12, runSpacing: 12, children: [
                          OutlinedButton.icon(
                            onPressed: () => _addPassword(),
                            icon: const Icon(Icons.password),
                            label: const Text('Passwort hinzufügen'),
                          ),
                          OutlinedButton.icon(
                            onPressed: tpmUsable && !hasOwnTpm ? _addTpm : null,
                            icon: const Icon(Icons.memory),
                            label: const Text('TPM dieses Geräts hinzufügen'),
                          ),
                          OutlinedButton.icon(
                            onPressed: _newRecovery,
                            icon: const Icon(Icons.key),
                            label: const Text('Neuer Wiederherstellungsschlüssel'),
                          ),
                        ]),
                        if (_tpm != null && !tpmUsable)
                          Padding(
                            padding: const EdgeInsets.only(top: 12, left: 4),
                            child: Text('TPM: ${_tpm!.message}', style: t.bodySmall),
                          ),
                      ]),
                    ),
                  ],
                ),
    );
  }
}
