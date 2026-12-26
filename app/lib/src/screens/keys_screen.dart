import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'recovery_screen.dart';

/// Key slots of an unlocked vault: password, TPM, recovery key.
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
    final pw = await _askSecret(isPin: false, title: replacing == null ? 'Add password' : 'Change password');
    if (pw == null || !mounted) return;
    final ok = await runBusy(context, 'Saving password…', () async {
      await vault.addPassword(password: pw);
      if (replacing != null) await vault.removeSlot(id: replacing.id);
      return true;
    });
    await _load();
    if (ok == true && mounted) showMessage(context, replacing == null ? 'Password added.' : 'Password changed.');
  }

  Future<void> _addTpm() async {
    final pin = await _askTpmPin();
    if (pin == null || !mounted) return;
    final ok = await runBusy(context, 'Creating TPM key…', () async {
      await vault.addTpm(pin: pin.isEmpty ? null : pin);
      return true;
    });
    await _load();
    if (ok == true && mounted) showMessage(context, 'This device can now open the vault with its TPM.');
  }

  Future<void> _newRecovery() async {
    final go = await confirm(
      context,
      title: 'Create a new recovery key?',
      message: 'You get 24 new words. The current key stays valid until you remove it here.',
      action: 'Create',
    );
    if (!go || !mounted) return;
    final words = await runBusy(context, 'Creating key…', () => vault.newRecoveryKey());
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
      title: 'Remove "${_title(s)}"?',
      message: 'The vault can no longer be opened with it afterwards. '
          'Old copies of the vault folder (backups) keep the keys they had back then.',
      action: 'Remove',
      destructive: true,
    );
    if (!ok || !mounted) return;
    await runBusy(context, 'Removing…', () => vault.removeSlot(id: s.id));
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
          TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
          FilledButton(
            onPressed: () {
              if (form.currentState!.validate()) Navigator.pop(ctx, a.text);
            },
            child: const Text('Save'),
          ),
        ],
      ),
    ).whenComplete(() {
      a.dispose();
      b.dispose();
    });
  }

  /// Returns the PIN, `''` for "no PIN", `null` on cancel.
  Future<String?> _askTpmPin() {
    final a = TextEditingController();
    final b = TextEditingController();
    final form = GlobalKey<FormState>();
    var withPin = true;
    return showDialog<String>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setLocal) => AlertDialog(
          title: const Text("Add this device's TPM"),
          content: SizedBox(
            width: 420,
            child: Form(
              key: form,
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  value: withPin,
                  onChanged: (v) => setLocal(() => withPin = v),
                  title: const Text('Require PIN (recommended)'),
                ),
                if (withPin)
                  NewSecretFields(first: a, second: b, isPin: true, autofocus: true, warning: _tpm?.message ?? ''),
              ]),
            ),
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
            FilledButton(
              onPressed: () {
                if (!withPin) return Navigator.pop(ctx, '');
                if (form.currentState!.validate()) Navigator.pop(ctx, a.text);
              },
              child: const Text('Add'),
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
        SlotType.password => 'Password',
        SlotType.recovery => 'Recovery key',
        SlotType.tpm => 'TPM ${s.label}',
        SlotType.otherHardware => 'Device key ${s.label}',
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
      appBar: AppBar(title: const Text('Keys')),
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
                            'Each of these keys opens the vault on its own. '
                            'At least one password or recovery key always remains, '
                            'so the vault can be opened without this device too.',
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
                                  'created ${formatDate(fromUnix(s.created))}',
                                  if (s.slotType == SlotType.tpm || s.slotType == SlotType.otherHardware)
                                    s.needsPin ? 'with PIN' : 'without PIN',
                                  if (s.thisDevice) 'this device',
                                ].join(' · ')),
                                trailing: PopupMenuButton<String>(
                                  tooltip: 'Actions',
                                  onSelected: (v) => switch (v) {
                                    'change' => _addPassword(replacing: s),
                                    'remove' => _remove(s),
                                    _ => null,
                                  },
                                  itemBuilder: (_) => [
                                    if (s.slotType == SlotType.password)
                                      const PopupMenuItem(value: 'change', child: Text('Change…')),
                                    const PopupMenuItem(value: 'remove', child: Text('Remove…')),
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
                            label: const Text('Add password'),
                          ),
                          OutlinedButton.icon(
                            onPressed: tpmUsable && !hasOwnTpm ? _addTpm : null,
                            icon: const Icon(Icons.memory),
                            label: const Text("Add this device's TPM"),
                          ),
                          OutlinedButton.icon(
                            onPressed: _newRecovery,
                            icon: const Icon(Icons.key),
                            label: const Text('New recovery key'),
                          ),
                        ]),
                        if (_tpm != null && _tpm!.message.isNotEmpty)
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
