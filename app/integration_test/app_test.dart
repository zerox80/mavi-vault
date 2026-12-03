// Clicks through the real app (with the real Rust core) and saves screenshots.
//
//   flutter test integration_test/app_test.dart -d linux \
//     --dart-define=WORK_DIR=/tmp/mavinator-it
//
// File pickers and "open with" are replaced by [FakeHost]; the TPM is not used.

import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mavinator/src/app.dart';
import 'package:mavinator/src/host.dart';
import 'package:mavinator/src/registry.dart';
import 'package:mavinator/src/rust/api/vault.dart';
import 'package:mavinator/src/rust/frb_generated.dart';

const workDir = String.fromEnvironment('WORK_DIR', defaultValue: '/tmp/mavinator-it');

class FakeHost extends Host {
  final folders = <String>[];
  var files = <String>[];
  final opened = <String>[];

  @override
  Future<String?> pickFolder(String title) async => folders.isEmpty ? null : folders.removeAt(0);

  @override
  Future<List<String>> pickFiles() async => files;

  @override
  Future<void> open(String path) async => opened.add(path);

  @override
  Future<TpmStatus> tpm() async => const TpmStatus(present: true, usable: true, message: 'TPM 2.0 ready.');

  @override
  Future<String> driveBase() async => '$workDir/mnt';
}

/// Is a mavinator drive of this test mounted? (Others, e.g. from the real app, don't
/// count.)
bool anyDriveMounted() => File('/proc/self/mountinfo')
    .readAsLinesSync()
    .any((l) => l.contains('fuse.mavinator') && l.contains(' $workDir/mnt/'));

Future<void> waitFor(WidgetTester t, Finder f, {Duration timeout = const Duration(seconds: 60)}) async {
  final end = DateTime.now().add(timeout);
  while (DateTime.now().isBefore(end)) {
    await Future<void>.delayed(const Duration(milliseconds: 100));
    await t.pump();
    if (f.evaluate().isNotEmpty) return;
  }
  await shot(t, 'zz_error');
  throw TestFailure('Did not appear: $f');
}

Future<void> settle(WidgetTester t) async {
  for (var i = 0; i < 10; i++) {
    await Future<void>.delayed(const Duration(milliseconds: 60));
    await t.pump();
  }
}

Future<void> shot(WidgetTester t, String name) async {
  await settle(t);
  final boundary = screenshotKey.currentContext!.findRenderObject()! as RenderRepaintBoundary;
  final image = await boundary.toImage(pixelRatio: 1);
  final png = await image.toByteData(format: ui.ImageByteFormat.png);
  final f = File('$workDir/shots/$name.png');
  await f.parent.create(recursive: true);
  await f.writeAsBytes(png!.buffer.asUint8List());
}

Future<void> enter(WidgetTester t, String label, String text) async {
  final f = find.widgetWithText(TextFormField, label).first;
  await t.ensureVisible(f);
  await t.pump();
  // Straight into the controller: more reliable than the simulated keyboard in a desktop test.
  t.widget<EditableText>(find.descendant(of: f, matching: find.byType(EditableText))).controller.text = text;
  await t.pump();
}

/// Taps an element after scrolling it into view (if needed).
Future<void> tap(WidgetTester t, Finder f) async {
  await t.ensureVisible(f);
  await settle(t);
  await t.tap(f);
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('create, fill, lock and unlock a vault', (t) async {
    final work = Directory(workDir);
    if (work.existsSync()) work.deleteSync(recursive: true);
    final src = Directory('$workDir/source')..createSync(recursive: true);
    final ssd = Directory('$workDir/ssd')..createSync();
    File('${src.path}/Taxes 2025.pdf').writeAsBytesSync(List.generate(300000, (i) => i % 251));
    File('${src.path}/Vacation.jpg').writeAsBytesSync(List.generate(1200000, (i) => (i * 7) % 256));
    Directory('${src.path}/Contracts').createSync();
    File('${src.path}/Contracts/Lease.txt').writeAsStringSync('Lease, version 1\n');

    // Leftover from a crashed run (PID above pid_max, so it certainly doesn't exist).
    final stale = Directory('${Platform.environment['XDG_RUNTIME_DIR']}/mavinator-4194399-deadbeef')
      ..createSync(recursive: true);
    File('${stale.path}/secret.txt').writeAsStringSync('plaintext');

    await RustLib.init();
    expect(stale.existsSync(), isFalse, reason: 'old working folder not cleaned up');
    final registry = await VaultRegistry.load(dir: Directory('$workDir/appdata'));
    final fake = FakeHost();
    host = fake;

    await t.pumpWidget(MavinatorApp(registry: registry));
    await waitFor(t, find.text('No vaults yet'));
    await shot(t, '01_start');

    // ---- Create ----
    await tap(t, find.text('Create new vault'));
    await waitFor(t, find.text('Create vault'));
    fake.folders.add(ssd.path);
    await tap(t, find.text('Choose folder…'));
    await settle(t);
    await enter(t, 'Vault folder name', 'Personal');
    await enter(t, 'New password', 'short');
    await tap(t, find.text('Create vault'));
    await settle(t);
    expect(find.textContaining('too short'), findsOneWidget);
    await enter(t, 'New password', 'Correct horse battery staple');
    await enter(t, 'Confirm password', 'Correct horse battery staple');
    await shot(t, '02_new_vault');
    await tap(t, find.text('Create vault'));
    await waitFor(t, find.text('Write down these 24 words'));
    await shot(t, '03_recovery');
    expect(File('${ssd.path}/Personal/vault.json').existsSync(), isTrue);
    await tap(t, find.byType(Checkbox));
    await settle(t);
    await tap(t, find.text('Continue'));
    await waitFor(t, find.text('The vault is empty'));

    // ---- The drive is mounted on opening ----
    final drive = Directory('$workDir/mnt/Personal');
    await waitFor(t, find.text('Open in file manager'));
    expect(drive.existsSync(), isTrue);
    expect(anyDriveMounted(), isTrue);
    expect(drive.listSync(), isEmpty);

    // ---- Fill ----
    fake.files = ['${src.path}/Taxes 2025.pdf', '${src.path}/Vacation.jpg'];
    await tap(t, find.text('Add'));
    await settle(t);
    await tap(t, find.text('Files…'));
    await waitFor(t, find.text('Taxes 2025.pdf'));
    fake.folders.add('${src.path}/Contracts');
    await tap(t, find.text('Add'));
    await settle(t);
    await tap(t, find.text('Folder…'));
    await waitFor(t, find.text('Contracts'));
    await shot(t, '04_contents');

    // ---- Read and write through the drive ----
    expect(File('${drive.path}/Taxes 2025.pdf').readAsBytesSync(),
        File('${src.path}/Taxes 2025.pdf').readAsBytesSync());
    expect(File('${drive.path}/Contracts/Lease.txt').readAsStringSync(), 'Lease, version 1\n');
    Directory('${drive.path}/Notes').createSync();
    File('${drive.path}/Notes/Shopping.txt').writeAsStringSync('Milk, bread\n');
    File('${src.path}/Vacation.jpg').copySync('${drive.path}/Notes/Vacation copy.jpg');
    await waitFor(t, find.text('Notes'), timeout: const Duration(seconds: 10)); // the app notices on its own
    await shot(t, '04b_drive');

    // ---- Open, edit, save back ----
    await tap(t, find.text('Contracts'));
    await waitFor(t, find.text('Lease.txt'));
    await tap(t, find.text('Lease.txt'));
    await waitFor(t, find.byType(ListTile)); // the list is back
    for (var i = 0; i < 50 && fake.opened.isEmpty; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    expect(fake.opened, hasLength(1));
    final copy = File(fake.opened.single);
    expect(copy.readAsStringSync(), 'Lease, version 1\n');
    copy.writeAsStringSync('Lease, version 2\n');
    copy.setLastModifiedSync(DateTime.now().add(const Duration(seconds: 5)));
    await waitFor(t, find.text('Save to vault'));
    await shot(t, '05_edited');
    await tap(t, find.text('Save to vault'));
    await waitFor(t, find.textContaining('Saved changes'));
    await tap(t, find.text('Lease.txt'));
    for (var i = 0; i < 50 && fake.opened.length < 2; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await t.pump();
    }
    expect(File(fake.opened.last).readAsStringSync(), 'Lease, version 2\n');
    // The drive shows the version saved in the app.
    expect(File('${drive.path}/Contracts/Lease.txt').readAsStringSync(), 'Lease, version 2\n');

    // "Open in file manager" opens the drive folder.
    await tap(t, find.text('Open in file manager'));
    for (var i = 0; i < 50 && fake.opened.length < 3; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await t.pump();
    }
    expect(fake.opened.last, drive.path);

    // ---- Keys ----
    await tap(t, find.byTooltip('More'));
    await settle(t);
    await tap(t, find.text('Manage keys'));
    await waitFor(t, find.text('Recovery key'));
    await shot(t, '06_keys');
    await tap(t, find.byType(BackButton));
    await settle(t);

    // ---- Lock: working copies must be gone ----
    await tap(t, find.byIcon(Icons.lock));
    await waitFor(t, find.text('Personal'));
    expect(copy.existsSync(), isFalse, reason: 'working copy still there after locking');
    expect(drive.existsSync(), isFalse, reason: 'drive still there after locking');
    expect(anyDriveMounted(), isFalse);
    await shot(t, '07_list');

    // ---- Unlock ----
    await tap(t, find.text('Personal'));
    await waitFor(t, find.widgetWithText(TextFormField, 'Password'));
    await enter(t, 'Password', 'not the password!!');
    await tap(t, find.byIcon(Icons.lock_open));
    await waitFor(t, find.textContaining('wrong password or'));
    await shot(t, '08_unlock_wrong');
    await enter(t, 'Password', 'Correct horse battery staple');
    await tap(t, find.byIcon(Icons.lock_open));
    await waitFor(t, find.text('Taxes 2025.pdf'));
    expect(find.text('Vacation.jpg'), findsOneWidget);
    expect(find.text('Notes'), findsOneWidget); // what was saved through the drive is still there
    await waitFor(t, find.text('Open in file manager'));
    expect(File('${drive.path}/Notes/Shopping.txt').readAsStringSync(), 'Milk, bread\n');
    expect(File('${drive.path}/Notes/Vacation copy.jpg').readAsBytesSync(),
        File('${src.path}/Vacation.jpg').readAsBytesSync());
    await tap(t, find.text('Contracts'));
    await waitFor(t, find.text('Lease.txt'));
    await shot(t, '09_subfolder');
    await tap(t, find.byIcon(Icons.lock));
    await waitFor(t, find.text('Personal'));
    expect(openVaults, isEmpty);
    expect(drive.existsSync(), isFalse);
    expect(anyDriveMounted(), isFalse);
    // Nothing in the vault folder is in plaintext.
    final names = ssd.listSync(recursive: true).map((e) => e.path).join('\n');
    expect(names, isNot(contains('Notes')));
    expect(names, isNot(contains('Shopping')));
  });
}
