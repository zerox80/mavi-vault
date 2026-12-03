import 'package:material_ui/material_ui.dart';

import '../host.dart';
import '../location.dart';
import '../registry.dart';
import '../rust/api/vault.dart';
import '../ui.dart';
import 'browser_screen.dart';

enum _Mode { tpm, password, recovery }

class UnlockScreen extends StatefulWidget {
  const UnlockScreen({super.key, required this.registry, required this.entry});

  final VaultRegistry registry;
  final VaultEntry entry;

  @override
  State<UnlockScreen> createState() => _UnlockScreenState();
}

class _UnlockScreenState extends State<UnlockScreen> {
  final _secret = TextEditingController();
  final _words = TextEditingController();
  final _focus = FocusNode();
  VaultInfo? _info;
  Object? _loadError;
  _Mode _mode = _Mode.password;
  bool _busy = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    _secret.clear();
    _words.clear();
    _secret.dispose();
    _words.dispose();
    _focus.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    try {
      final info = await inspectVault(path: widget.entry.path);
      if (!mounted) return;
      setState(() {
        _info = info;
        _mode = info.tpmUnlock != TpmUnlock.unavailable
            ? _Mode.tpm
            : info.hasPassword
                ? _Mode.password
                : _Mode.recovery;
      });
      // TPM ohne PIN: gleich versuchen.
      if (info.tpmUnlock == TpmUnlock.withoutPin) await _unlock();
    } catch (e) {
      if (mounted) setState(() => _loadError = e);
    }
  }

  Future<void> _unlock() async {
    if (_busy) return;
    final path = widget.entry.path;
    final Future<OpenVault> Function() attempt;
    switch (_mode) {
      case _Mode.tpm:
        final needsPin = _info!.tpmUnlock == TpmUnlock.withPin;
        if (needsPin && _secret.text.isEmpty) return setState(() => _error = 'Bitte die PIN eingeben.');
        final pin = needsPin ? _secret.text : null;
        attempt = () => OpenVault.unlockTpm(path: path, pin: pin);
      case _Mode.password:
        if (_secret.text.isEmpty) return setState(() => _error = 'Bitte das Passwort eingeben.');
        final pw = _secret.text;
        attempt = () => OpenVault.unlockPassword(path: path, password: pw);
      case _Mode.recovery:
        if (_words.text.trim().isEmpty) return setState(() => _error = 'Bitte die 24 Wörter eingeben.');
        final words = _words.text;
        attempt = () => OpenVault.unlockRecovery(path: path, words: words);
    }
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final vault = await attempt();
      openVaults.add(vault);
      _secret.clear();
      _words.clear();
      await widget.registry.touch(path);
      if (!mounted) {
        vault.lock();
        openVaults.remove(vault);
        return;
      }
      await Navigator.pushReplacement(
        context,
        MaterialPageRoute<void>(
          builder: (_) => BrowserScreen(registry: widget.registry, vault: vault, name: widget.entry.name),
        ),
      );
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _busy = false;
        _error = errorText(e);
        if (e is BridgeError && e.kind == ErrorKind.lockedOut && _info!.hasPassword) _mode = _Mode.password;
      });
      _secret.clear();
      // Nach dem Neuaufbau (Feld wieder aktiv) den Cursor zurück ins Feld setzen.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _focus.requestFocus();
      });
    }
  }

  void _switch(_Mode m) {
    _secret.clear();
    setState(() {
      _mode = m;
      _error = null;
    });
  }

  @override
  Widget build(BuildContext context) {
    final t = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('Entsperren')),
      body: ListView(
        padding: const EdgeInsets.all(24),
        children: [
          Narrow(
            maxWidth: 480,
            child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
              const SizedBox(height: 12),
              Icon(Icons.lock, size: 56, color: scheme.primary),
              const SizedBox(height: 12),
              Text(widget.entry.name, style: t.headlineSmall, textAlign: TextAlign.center),
              const SizedBox(height: 4),
              Text(locationLabel(widget.entry.path), style: t.bodySmall, textAlign: TextAlign.center),
              const SizedBox(height: 28),
              if (_loadError != null)
                Text(errorText(_loadError!), style: TextStyle(color: scheme.error))
              else if (_info == null)
                const Center(child: CircularProgressIndicator())
              else
                ..._form(context),
            ]),
          ),
        ],
      ),
    );
  }

  List<Widget> _form(BuildContext context) {
    final info = _info!;
    final scheme = Theme.of(context).colorScheme;
    final modes = [
      if (info.tpmUnlock != TpmUnlock.unavailable) _Mode.tpm,
      if (info.hasPassword) _Mode.password,
      _Mode.recovery,
    ];
    return [
      if (modes.length > 1) ...[
        SegmentedButton<_Mode>(
          showSelectedIcon: false,
          segments: [
            for (final m in modes)
              ButtonSegment(
                value: m,
                icon: Icon(switch (m) {
                  _Mode.tpm => Icons.memory,
                  _Mode.password => Icons.password,
                  _Mode.recovery => Icons.key,
                }),
                label: Text(switch (m) {
                  _Mode.tpm => info.tpmUnlock == TpmUnlock.withPin ? 'PIN' : 'TPM',
                  _Mode.password => 'Passwort',
                  _Mode.recovery => '24 Wörter',
                }),
              ),
          ],
          selected: {_mode},
          onSelectionChanged: _busy ? null : (s) => _switch(s.first),
        ),
        const SizedBox(height: 20),
      ],
      switch (_mode) {
        _Mode.tpm when info.tpmUnlock == TpmUnlock.withoutPin =>
          const Text('Dieses Gerät kann den Tresor mit seinem TPM ohne Eingabe öffnen.', textAlign: TextAlign.center),
        _Mode.tpm => SecretField(
            key: const ValueKey('pin'),
            controller: _secret,
            focusNode: _focus,
            label: 'TPM-PIN',
            autofocus: true,
            enabled: !_busy,
            onSubmitted: (_) => _unlock(),
          ),
        _Mode.password => SecretField(
            key: const ValueKey('password'),
            controller: _secret,
            focusNode: _focus,
            label: 'Passwort',
            autofocus: true,
            enabled: !_busy,
            onSubmitted: (_) => _unlock(),
          ),
        _Mode.recovery => TextField(
            controller: _words,
            focusNode: _focus,
            enabled: !_busy,
            autofocus: true,
            minLines: 4,
            maxLines: 6,
            autocorrect: false,
            enableSuggestions: false,
            enableIMEPersonalizedLearning: false,
            decoration: const InputDecoration(
              labelText: 'Wiederherstellungsschlüssel',
              hintText: '24 Wörter, durch Leerzeichen getrennt',
              alignLabelWithHint: true,
            ),
          ),
      },
      if (_error != null) ...[
        const SizedBox(height: 12),
        Text(_error!, style: TextStyle(color: scheme.error)),
      ],
      const SizedBox(height: 20),
      FilledButton.icon(
        onPressed: _busy ? null : _unlock,
        icon: _busy
            ? const SizedBox.square(dimension: 18, child: CircularProgressIndicator(strokeWidth: 2))
            : const Icon(Icons.lock_open),
        label: Text(_busy ? 'Wird entsperrt …' : 'Entsperren'),
      ),
    ];
  }
}
