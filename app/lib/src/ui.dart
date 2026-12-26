import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'host.dart';
import 'location.dart';
import 'rust/api/vault.dart';

const minPasswordLength = 10;
const minPinLength = 6;

/// Readable error message for anything coming from Rust (or Dart).
String errorText(Object e) {
  if (e is BridgeError) {
    switch (e.kind) {
      case ErrorKind.wrongKey:
        return "That doesn't match: wrong password or wrong key.";
      case ErrorKind.wrongPin:
        return 'Wrong PIN.';
      case ErrorKind.lockedOut:
        return 'The TPM is temporarily locked after too many wrong PINs. '
            'Try again later or unlock with your password.';
      case ErrorKind.invalidRecoveryKey:
        // The Rust message already reads "Invalid recovery key: …".
        return e.message;
      case ErrorKind.locked:
        return 'The vault is locked.';
      default:
        return e.message;
    }
  }
  if (e is UnsupportedError) return e.message ?? e.toString();
  if (e is PlatformException) return e.message ?? e.code;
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
  final s = i == 0 ? '$bytes' : v.toStringAsFixed(v < 10 ? 1 : 0);
  return '$s ${units[i]}';
}

String _two(int n) => n.toString().padLeft(2, '0');

String formatDateTime(DateTime d) => '${formatDate(d)} ${_two(d.hour)}:${_two(d.minute)}';

String formatDate(DateTime d) => '${d.year}-${_two(d.month)}-${_two(d.day)}';

DateTime fromUnix(int seconds) => DateTime.fromMillisecondsSinceEpoch(seconds * 1000);

String filesText(int n) => n == 1 ? '1 file' : '$n files';

void showMessage(BuildContext context, String text) {
  ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));
}

/// Lets the user choose a folder, with everything that goes with it: on Android, asks for
/// "All files access" once beforehand. Errors are shown; in that case and on cancel, returns
/// `null`.
///
/// [allowDocument]: May it be a folder on a USB drive or SD card (Android)? So far only the
/// vault itself supports that; adding and decrypting files need real paths.
Future<String?> pickFolder(BuildContext context, String title, {bool allowDocument = true}) async {
  try {
    if (!await host.hasStorageAccess()) {
      if (!context.mounted) return null;
      final go = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
          icon: const Icon(Icons.folder_open),
          title: const Text('File access'),
          content: const Text(
            'A vault is a regular folder with many encrypted files, e.g. on a USB drive. '
            'To read and write it, mavinator needs "All files access".\n\n'
            'Settings will open next. Turn on the switch next to "mavinator", then press Back '
            'to return here.',
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Cancel')),
            FilledButton(onPressed: () => Navigator.pop(ctx, true), child: const Text('Open settings')),
          ],
        ),
      );
      if (go != true) return null;
      if (!await host.requestStorageAccess()) {
        if (context.mounted) {
          await showErrorDialog(
            context,
            'Without "All files access", mavinator can\'t open or create vault folders.',
            title: 'No access',
          );
        }
        return null;
      }
    }
    final dir = await host.pickFolder(title);
    if (dir != null && !allowDocument && isDocumentLocation(dir)) {
      if (context.mounted) {
        await showErrorDialog(
          context,
          "mavinator can't use folders on USB drives or SD cards for this yet. "
          'Please choose a folder in internal storage.',
          title: 'Folder not usable',
        );
      }
      return null;
    }
    return dir;
  } catch (e) {
    if (context.mounted) await showErrorDialog(context, e, title: 'Folder not usable');
    return null;
  }
}

Future<void> showErrorDialog(BuildContext context, Object error, {String title = 'Error'}) {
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

/// Runs [task] with a blocking progress dialog. On error, shows it and returns `null`,
/// unless [rethrowIf] matches.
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
        TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Cancel')),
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

/// Asks for a file or folder name.
Future<String?> promptName(
  BuildContext context, {
  required String title,
  required String action,
  String initial = '',
}) {
  final controller = TextEditingController(text: initial);
  // When renaming, select only the name without the extension.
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
        TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
        FilledButton(onPressed: () => submit(ctx), child: Text(action)),
      ],
    ),
  );
}

String? validateName(String? v) {
  final n = (v ?? '').trim();
  if (n.isEmpty) return 'Please enter a name.';
  if (n == '.' || n == '..' || n.contains('/') || n.contains('\\')) return 'The name must not contain / or \\.';
  return null;
}

/// Password or PIN field with an eye button to show it. No autocorrect, no suggestions.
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
          tooltip: _visible ? 'Hide' : 'Show',
          icon: Icon(_visible ? Icons.visibility_off : Icons.visibility),
          onPressed: () => setState(() => _visible = !_visible),
        ),
      ),
    );
  }
}

/// Two fields for a new password or PIN, with validation.
class NewSecretFields extends StatelessWidget {
  const NewSecretFields({
    super.key,
    required this.first,
    required this.second,
    required this.isPin,
    this.autofocus = false,
    this.warning = '',
  });

  final TextEditingController first;
  final TextEditingController second;
  final bool isPin;
  final bool autofocus;

  /// Shown above the fields unless empty, e.g. that the TPM does not protect a short PIN.
  final String warning;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final what = isPin ? 'PIN' : 'Password';
    final min = isPin ? minPinLength : minPasswordLength;
    return Column(children: [
      if (warning.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(bottom: 12),
          child: Text(warning, style: TextStyle(color: scheme.error)),
        ),
      SecretField(
        controller: first,
        label: isPin ? 'New PIN' : 'New password',
        autofocus: autofocus,
        helperText: isPin
            ? 'At least $min characters. After several wrong attempts, the TPM locks for a while.'
            : 'At least $min characters. Long and memorable beats short and complicated, '
                'e.g. a sentence of several words.',
        validator: (v) => (v ?? '').length < min ? '$what is too short (at least $min characters).' : null,
      ),
      const SizedBox(height: 12),
      SecretField(
        controller: second,
        label: isPin ? 'Confirm PIN' : 'Confirm password',
        validator: (v) => v != first.text ? "Doesn't match." : null,
      ),
    ]);
  }
}

/// Content with limited width for large windows.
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
