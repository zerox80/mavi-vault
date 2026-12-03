import 'package:material_ui/material_ui.dart';

import '../ui.dart';

/// Zeigt die 24 Wörter eines neuen Wiederherstellungsschlüssels. Zurück geht es erst, wenn
/// bestätigt wurde, dass sie notiert sind – sie werden nirgends gespeichert.
class RecoveryScreen extends StatefulWidget {
  const RecoveryScreen({super.key, required this.words, required this.vaultName});

  final List<String> words;
  final String vaultName;

  @override
  State<RecoveryScreen> createState() => _RecoveryScreenState();
}

class _RecoveryScreenState extends State<RecoveryScreen> {
  bool _noted = false;

  @override
  Widget build(BuildContext context) {
    final t = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return PopScope(
      canPop: _noted,
      child: Scaffold(
        appBar: AppBar(automaticallyImplyLeading: false, title: const Text('Wiederherstellungsschlüssel')),
        body: ListView(
          padding: const EdgeInsets.all(24),
          children: [
            Narrow(
              maxWidth: 720,
              child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                Text('Schreib dir diese 24 Wörter auf', style: t.headlineSmall),
                const SizedBox(height: 8),
                Text(
                  'Sie öffnen „${widget.vaultName}“ auch ohne Passwort und ohne dieses Gerät. '
                  'Bewahre sie auf Papier an einem sicheren Ort auf, nicht als Foto oder Datei. '
                  'Die App zeigt sie nur jetzt ein einziges Mal.',
                  style: t.bodyLarge,
                ),
                const SizedBox(height: 20),
                Card(
                  child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: LayoutBuilder(builder: (context, c) {
                      final cols = c.maxWidth > 560 ? 4 : (c.maxWidth > 360 ? 3 : 2);
                      final rows = (widget.words.length / cols).ceil();
                      // Spaltenweise nummeriert (1–6 in der ersten Spalte usw.) wie auf Papier.
                      return Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        for (var col = 0; col < cols; col++)
                          Expanded(
                            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                              for (var row = 0; row < rows; row++)
                                if (col * rows + row < widget.words.length)
                                  Padding(
                                    padding: const EdgeInsets.symmetric(vertical: 5),
                                    child: Text.rich(TextSpan(children: [
                                      TextSpan(
                                        text: '${(col * rows + row + 1).toString().padLeft(2)}. ',
                                        style: TextStyle(color: scheme.outline, fontFamily: 'monospace'),
                                      ),
                                      TextSpan(
                                        text: widget.words[col * rows + row],
                                        style: t.titleMedium?.copyWith(fontFamily: 'monospace'),
                                      ),
                                    ])),
                                  ),
                            ]),
                          ),
                      ]);
                    }),
                  ),
                ),
                const SizedBox(height: 16),
                CheckboxListTile(
                  value: _noted,
                  onChanged: (v) => setState(() => _noted = v ?? false),
                  title: const Text('Ich habe die 24 Wörter notiert und sicher aufbewahrt.'),
                  controlAffinity: ListTileControlAffinity.leading,
                ),
                const SizedBox(height: 12),
                FilledButton(
                  onPressed: _noted ? () => Navigator.pop(context) : null,
                  child: const Text('Weiter'),
                ),
              ]),
            ),
          ],
        ),
      ),
    );
  }
}
