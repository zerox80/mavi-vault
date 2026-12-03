import 'package:material_ui/material_ui.dart';

import 'rust/api/vault.dart';

const minPasswordLength = 10;
const minPinLength = 6;

/// Verständliche Fehlermeldung für alles, was aus Rust (oder Dart) kommt.
String errorText(Object e) {
  if (e is BridgeError) {
    switch (e.kind) {
      case ErrorKind.wrongKey:
        return 'Das passt nicht: falsches Passwort bzw. falscher Schlüssel.';
      case ErrorKind.wrongPin:
        return 'Falsche PIN.';
      case ErrorKind.lockedOut:
        return 'Das TPM ist nach zu vielen falschen PINs vorübergehend gesperrt. '
            'Bitte später erneut versuchen oder mit Passwort entsperren.';
      case ErrorKind.invalidRecoveryKey:
        return 'Der Wiederherstellungsschlüssel ist ungültig: ${e.message}';
      case ErrorKind.locked:
        return 'Der Tresor ist gesperrt.';
      default:
        return e.message;
    }
  }
  if (e is UnsupportedError) return e.message ?? e.toString();
  return e.toString();
}

String formatSize(int bytes) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  var v = bytes.toDouble();
  var i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  final s = i == 0 ? '$bytes' : v.toStringAsFixed(v < 10 ? 1 : 0).replaceAll('.', ',');
  return '$s ${units[i]}';
}

String _two(int n) => n.toString().padLeft(2, '0');

String formatDateTime(DateTime d) => '${_two(d.day)}.${_two(d.month)}.${d.year} ${_two(d.hour)}:${_two(d.minute)}';

String formatDate(DateTime d) => '${_two(d.day)}.${_two(d.month)}.${d.year}';

DateTime fromUnix(int seconds) => DateTime.fromMillisecondsSinceEpoch(seconds * 1000);

String filesText(int n) => n == 1 ? '1 Datei' : '$n Dateien';

void showMessage(BuildContext context, String text) {
  ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));
}

Future<void> showErrorDialog(BuildContext context, Object error, {String title = 'Fehler'}) {
  return showDialog<void>(
    context: context,
    builder: (ctx) => AlertDialog(
      icon: const Icon(Icons.error_outline),
      title: Text(title),
      content: SelectableText(errorText(error)),
      actions: [TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('OK'))],
    ),
  );
}

/// Führt [task] mit einem blockierenden Fortschrittsdialog aus. Bei einem Fehler wird er
/// angezeigt und `null` zurückgegeben – außer [rethrowIf] trifft zu.
Future<T?> runBusy<T>(
  BuildContext context,
  String label,
  Future<T> Function() task, {
  bool Function(Object e)? rethrowIf,
}) async {
  final nav = Navigator.of(context, rootNavigator: true);
  showDialog<void>(
    context: context,
    barrierDismissible: false,
    useRootNavigator: true,
    builder: (_) => PopScope(
      canPop: false,
      child: AlertDialog(
        content: Row(children: [
          const SizedBox.square(dimension: 28, child: CircularProgressIndicator()),
          const SizedBox(width: 20),
          Expanded(child: Text(label)),
        ]),
      ),
    ),
  );
  Object? error;
  T? result;
  try {
    result = await task();
  } catch (e) {
    error = e;
  } finally {
    nav.pop();
  }
  if (error != null) {
    if (rethrowIf != null && rethrowIf(error)) throw error;
    if (context.mounted) await showErrorDialog(context, error);
    return null;
  }
  return result;
}

Future<bool> confirm(
  BuildContext context, {
  required String title,
  required String message,
  required String action,
  bool destructive = false,
}) async {
  final scheme = Theme.of(context).colorScheme;
  final ok = await showDialog<bool>(
    context: context,
    builder: (ctx) => AlertDialog(
      title: Text(title),
      content: Text(message),
      actions: [
        TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Abbrechen')),
        FilledButton(
          style: destructive ? FilledButton.styleFrom(backgroundColor: scheme.error, foregroundColor: scheme.onError) : null,
          onPressed: () => Navigator.pop(ctx, true),
          child: Text(action),
        ),
      ],
    ),
  );
  return ok ?? false;
}

/// Fragt einen Datei-/Ordnernamen ab.
Future<String?> promptName(
  BuildContext context, {
  required String title,
  required String action,
  String initial = '',
}) {
  final controller = TextEditingController(text: initial);
  // Bei „Umbenennen“ nur den Namen ohne Endung markieren.
  final dot = initial.lastIndexOf('.');
  controller.selection = TextSelection(baseOffset: 0, extentOffset: dot > 0 ? dot : initial.length);
  final formKey = GlobalKey<FormState>();
  void submit(BuildContext ctx) {
    if (formKey.currentState!.validate()) Navigator.pop(ctx, controller.text.trim());
  }

  return showDialog<String>(
    context: context,
    builder: (ctx) => AlertDialog(
      title: Text(title),
      content: Form(
        key: formKey,
        child: TextFormField(
          controller: controller,
          autofocus: true,
          decoration: const InputDecoration(labelText: 'Name'),
          validator: validateName,
          onFieldSubmitted: (_) => submit(ctx),
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Abbrechen')),
        FilledButton(onPressed: () => submit(ctx), child: Text(action)),
      ],
    ),
  );
}

String? validateName(String? v) {
  final n = (v ?? '').trim();
  if (n.isEmpty) return 'Bitte einen Namen eingeben.';
  if (n == '.' || n == '..' || n.contains('/') || n.contains('\\')) return 'Der Name darf kein / oder \\ enthalten.';
  return null;
}

/// Passwort-/PIN-Feld mit Auge zum Anzeigen. Keine Autokorrektur, keine Vorschläge.
class SecretField extends StatefulWidget {
  const SecretField({
    super.key,
    required this.controller,
    required this.label,
    this.validator,
    this.onSubmitted,
    this.autofocus = false,
    this.helperText,
    this.enabled = true,
    this.focusNode,
  });

  final TextEditingController controller;
  final FocusNode? focusNode;
  final String label;
  final String? helperText;
  final FormFieldValidator<String>? validator;
  final ValueChanged<String>? onSubmitted;
  final bool autofocus;
  final bool enabled;

  @override
  State<SecretField> createState() => _SecretFieldState();
}

class _SecretFieldState extends State<SecretField> {
  bool _visible = false;

  @override
  Widget build(BuildContext context) {
    return TextFormField(
      controller: widget.controller,
      focusNode: widget.focusNode,
      obscureText: !_visible,
      enableSuggestions: false,
      autocorrect: false,
      enableIMEPersonalizedLearning: false,
      autofocus: widget.autofocus,
      enabled: widget.enabled,
      validator: widget.validator,
      onFieldSubmitted: widget.onSubmitted,
      decoration: InputDecoration(
        labelText: widget.label,
        helperText: widget.helperText,
        helperMaxLines: 3,
        suffixIcon: IconButton(
          tooltip: _visible ? 'Verbergen' : 'Anzeigen',
          icon: Icon(_visible ? Icons.visibility_off : Icons.visibility),
          onPressed: () => setState(() => _visible = !_visible),
        ),
      ),
    );
  }
}

/// Zwei Felder für ein neues Passwort bzw. eine neue PIN mit Prüfung.
class NewSecretFields extends StatelessWidget {
  const NewSecretFields({
    super.key,
    required this.first,
    required this.second,
    required this.isPin,
    this.autofocus = false,
  });

  final TextEditingController first;
  final TextEditingController second;
  final bool isPin;
  final bool autofocus;

  @override
  Widget build(BuildContext context) {
    final what = isPin ? 'PIN' : 'Passwort';
    final min = isPin ? minPinLength : minPasswordLength;
    return Column(children: [
      SecretField(
        controller: first,
        label: isPin ? 'Neue PIN' : 'Neues Passwort',
        autofocus: autofocus,
        helperText: isPin
            ? 'Mindestens $min Zeichen. Nach mehreren Fehlversuchen sperrt das TPM eine Weile.'
            : 'Mindestens $min Zeichen. Gut merkbar und lang ist besser als kurz und kompliziert, '
                'z. B. ein Satz aus mehreren Wörtern.',
        validator: (v) => (v ?? '').length < min ? '$what zu kurz (mindestens $min Zeichen).' : null,
      ),
      const SizedBox(height: 12),
      SecretField(
        controller: second,
        label: isPin ? 'PIN wiederholen' : 'Passwort wiederholen',
        validator: (v) => v != first.text ? 'Stimmt nicht überein.' : null,
      ),
    ]);
  }
}

/// Inhalt mit begrenzter Breite für große Fenster.
class Narrow extends StatelessWidget {
  const Narrow({super.key, required this.child, this.maxWidth = 560});

  final Widget child;
  final double maxWidth;

  @override
  Widget build(BuildContext context) {
    return Align(
      alignment: Alignment.topCenter,
      child: ConstrainedBox(constraints: BoxConstraints(maxWidth: maxWidth), child: child),
    );
  }
}
