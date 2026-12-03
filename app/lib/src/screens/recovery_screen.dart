import 'package:material_ui/material_ui.dart';

import '../ui.dart';

/// Shows the 24 words of a new recovery key. Going back is only possible after confirming
/// they have been written down, because they are not stored anywhere.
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
        appBar: AppBar(automaticallyImplyLeading: false, title: const Text('Recovery key')),
        body: ListView(
          padding: const EdgeInsets.all(24),
          children: [
            Narrow(
              maxWidth: 720,
              child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                Text('Write down these 24 words', style: t.headlineSmall),
                const SizedBox(height: 8),
                Text(
                  'They open "${widget.vaultName}" even without the password and without this device. '
                  'Keep them on paper in a safe place, not as a photo or file. '
                  'The app shows them only this one time.',
                  style: t.bodyLarge,
                ),
                const SizedBox(height: 20),
                Card(
                  child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: LayoutBuilder(builder: (context, c) {
                      final cols = c.maxWidth > 560 ? 4 : (c.maxWidth > 360 ? 3 : 2);
                      final rows = (widget.words.length / cols).ceil();
                      // Numbered column by column (1–6 in the first column, etc.), like on paper.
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
                  title: const Text('I have written down the 24 words and stored them safely.'),
                  controlAffinity: ListTileControlAffinity.leading,
                ),
                const SizedBox(height: 12),
                FilledButton(
                  onPressed: _noted ? () => Navigator.pop(context) : null,
                  child: const Text('Continue'),
                ),
              ]),
            ),
          ],
        ),
      ),
    );
  }
}
