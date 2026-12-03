// Klickt sich durch die echte App (mit echtem Rust-Kern) und speichert Bildschirmfotos.
//
//   flutter test integration_test/app_test.dart -d linux \
//     --dart-define=WORK_DIR=/tmp/mavinator-it
//
// Dateiauswahl und „Öffnen mit“ werden durch [FakeHost] ersetzt, das TPM wird nicht benutzt.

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
  Future<TpmStatus> tpm() async => const TpmStatus(present: true, usable: true, message: 'TPM 2.0 bereit.');

  @override
  Future<String> driveBase() async => '$workDir/mnt';
}

/// Ist ein mavinator-Laufwerk dieses Tests eingehängt? (Andere, z. B. von der echten App,
/// zählen nicht.)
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
  await shot(t, 'zz_fehler');
  throw TestFailure('Nicht erschienen: $f');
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
  // Direkt in den Controller: zuverlässiger als die simulierte Tastatur im Desktop-Test.
  t.widget<EditableText>(find.descendant(of: f, matching: find.byType(EditableText))).controller.text = text;
  await t.pump();
}

/// Tippt auf ein Element, nachdem es (falls nötig) ins Bild gescrollt wurde.
Future<void> tap(WidgetTester t, Finder f) async {
  await t.ensureVisible(f);
  await settle(t);
  await t.tap(f);
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('Tresor anlegen, befüllen, sperren, entsperren', (t) async {
    final work = Directory(workDir);
    if (work.existsSync()) work.deleteSync(recursive: true);
    final src = Directory('$workDir/quelle')..createSync(recursive: true);
    final ssd = Directory('$workDir/ssd')..createSync();
    File('${src.path}/Steuer 2025.pdf').writeAsBytesSync(List.generate(300000, (i) => i % 251));
    File('${src.path}/Urlaub.jpg').writeAsBytesSync(List.generate(1200000, (i) => (i * 7) % 256));
    Directory('${src.path}/Verträge').createSync();
    File('${src.path}/Verträge/Miete.txt').writeAsStringSync('Mietvertrag, Fassung 1\n');

    // Rest eines abgestürzten Laufs (PID über pid_max, existiert also sicher nicht).
    final stale = Directory('${Platform.environment['XDG_RUNTIME_DIR']}/mavinator-4194399-deadbeef')
      ..createSync(recursive: true);
    File('${stale.path}/geheim.txt').writeAsStringSync('Klartext');

    await RustLib.init();
    expect(stale.existsSync(), isFalse, reason: 'alter Arbeitsordner nicht aufgeräumt');
    final registry = await VaultRegistry.load(dir: Directory('$workDir/appdata'));
    final fake = FakeHost();
    host = fake;

    await t.pumpWidget(MavinatorApp(registry: registry));
    await waitFor(t, find.text('Noch keine Tresore'));
    await shot(t, '01_start');

    // ---- Anlegen ----
    await tap(t, find.text('Neuen Tresor anlegen'));
    await waitFor(t, find.text('Tresor anlegen'));
    fake.folders.add(ssd.path);
    await tap(t, find.text('Ordner wählen …'));
    await settle(t);
    await enter(t, 'Name des Tresor-Ordners', 'Privat');
    await enter(t, 'Neues Passwort', 'kurz');
    await tap(t, find.text('Tresor anlegen'));
    await settle(t);
    expect(find.textContaining('zu kurz'), findsOneWidget);
    await enter(t, 'Neues Passwort', 'Korrekt Pferd Batterie Heftklammer');
    await enter(t, 'Passwort wiederholen', 'Korrekt Pferd Batterie Heftklammer');
    await shot(t, '02_neuer_tresor');
    await tap(t, find.text('Tresor anlegen'));
    await waitFor(t, find.text('Schreib dir diese 24 Wörter auf'));
    await shot(t, '03_wiederherstellung');
    expect(File('${ssd.path}/Privat/vault.json').existsSync(), isTrue);
    await tap(t, find.byType(Checkbox));
    await settle(t);
    await tap(t, find.text('Weiter'));
    await waitFor(t, find.text('Der Tresor ist leer'));

    // ---- Laufwerk wird beim Öffnen eingehängt ----
    final drive = Directory('$workDir/mnt/Privat');
    await waitFor(t, find.text('Im Dateimanager öffnen'));
    expect(drive.existsSync(), isTrue);
    expect(anyDriveMounted(), isTrue);
    expect(drive.listSync(), isEmpty);

    // ---- Befüllen ----
    fake.files = ['${src.path}/Steuer 2025.pdf', '${src.path}/Urlaub.jpg'];
    await tap(t, find.text('Hinzufügen'));
    await settle(t);
    await tap(t, find.text('Dateien …'));
    await waitFor(t, find.text('Steuer 2025.pdf'));
    fake.folders.add('${src.path}/Verträge');
    await tap(t, find.text('Hinzufügen'));
    await settle(t);
    await tap(t, find.text('Ordner …'));
    await waitFor(t, find.text('Verträge'));
    await shot(t, '04_inhalt');

    // ---- Über das Laufwerk lesen und schreiben ----
    expect(File('${drive.path}/Steuer 2025.pdf').readAsBytesSync(),
        File('${src.path}/Steuer 2025.pdf').readAsBytesSync());
    expect(File('${drive.path}/Verträge/Miete.txt').readAsStringSync(), 'Mietvertrag, Fassung 1\n');
    Directory('${drive.path}/Notizen').createSync();
    File('${drive.path}/Notizen/Einkauf.txt').writeAsStringSync('Milch, Brot\n');
    File('${src.path}/Urlaub.jpg').copySync('${drive.path}/Notizen/Urlaub Kopie.jpg');
    await waitFor(t, find.text('Notizen'), timeout: const Duration(seconds: 10)); // App merkt es von selbst
    await shot(t, '04b_laufwerk');

    // ---- Öffnen, bearbeiten, zurückspeichern ----
    await tap(t, find.text('Verträge'));
    await waitFor(t, find.text('Miete.txt'));
    await tap(t, find.text('Miete.txt'));
    await waitFor(t, find.byType(ListTile)); // Liste steht wieder
    for (var i = 0; i < 50 && fake.opened.isEmpty; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    expect(fake.opened, hasLength(1));
    final copy = File(fake.opened.single);
    expect(copy.readAsStringSync(), 'Mietvertrag, Fassung 1\n');
    copy.writeAsStringSync('Mietvertrag, Fassung 2\n');
    copy.setLastModifiedSync(DateTime.now().add(const Duration(seconds: 5)));
    await waitFor(t, find.text('In Tresor speichern'));
    await shot(t, '05_bearbeitet');
    await tap(t, find.text('In Tresor speichern'));
    await waitFor(t, find.textContaining('gespeichert'));
    await tap(t, find.text('Miete.txt'));
    for (var i = 0; i < 50 && fake.opened.length < 2; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await t.pump();
    }
    expect(File(fake.opened.last).readAsStringSync(), 'Mietvertrag, Fassung 2\n');
    // Das Laufwerk zeigt die in der App gespeicherte Fassung.
    expect(File('${drive.path}/Verträge/Miete.txt').readAsStringSync(), 'Mietvertrag, Fassung 2\n');

    // „Im Dateimanager öffnen“ öffnet den Laufwerks-Ordner.
    await tap(t, find.text('Im Dateimanager öffnen'));
    for (var i = 0; i < 50 && fake.opened.length < 3; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await t.pump();
    }
    expect(fake.opened.last, drive.path);

    // ---- Schlüssel ----
    await tap(t, find.byTooltip('Mehr'));
    await settle(t);
    await tap(t, find.text('Schlüssel verwalten'));
    await waitFor(t, find.text('Wiederherstellungsschlüssel'));
    await shot(t, '06_schluessel');
    await tap(t, find.byType(BackButton));
    await settle(t);

    // ---- Sperren: Arbeitskopien müssen weg sein ----
    await tap(t, find.byIcon(Icons.lock));
    await waitFor(t, find.text('Privat'));
    expect(copy.existsSync(), isFalse, reason: 'Arbeitskopie nach dem Sperren noch da');
    expect(drive.existsSync(), isFalse, reason: 'Laufwerk nach dem Sperren noch da');
    expect(anyDriveMounted(), isFalse);
    await shot(t, '07_liste');

    // ---- Entsperren ----
    await tap(t, find.text('Privat'));
    await waitFor(t, find.widgetWithText(TextFormField, 'Passwort'));
    await enter(t, 'Passwort', 'falsches Passwort!!');
    await tap(t, find.byIcon(Icons.lock_open));
    await waitFor(t, find.textContaining('falsches Passwort bzw.'));
    await shot(t, '08_entsperren_falsch');
    await enter(t, 'Passwort', 'Korrekt Pferd Batterie Heftklammer');
    await tap(t, find.byIcon(Icons.lock_open));
    await waitFor(t, find.text('Steuer 2025.pdf'));
    expect(find.text('Urlaub.jpg'), findsOneWidget);
    expect(find.text('Notizen'), findsOneWidget); // über das Laufwerk Gespeichertes ist noch da
    await waitFor(t, find.text('Im Dateimanager öffnen'));
    expect(File('${drive.path}/Notizen/Einkauf.txt').readAsStringSync(), 'Milch, Brot\n');
    expect(File('${drive.path}/Notizen/Urlaub Kopie.jpg').readAsBytesSync(),
        File('${src.path}/Urlaub.jpg').readAsBytesSync());
    await tap(t, find.text('Verträge'));
    await waitFor(t, find.text('Miete.txt'));
    await shot(t, '09_unterordner');
    await tap(t, find.byIcon(Icons.lock));
    await waitFor(t, find.text('Privat'));
    expect(openVaults, isEmpty);
    expect(drive.existsSync(), isFalse);
    expect(anyDriveMounted(), isFalse);
    // Im Tresor-Ordner steht nichts im Klartext.
    final names = ssd.listSync(recursive: true).map((e) => e.path).join('\n');
    expect(names, isNot(contains('Notizen')));
    expect(names, isNot(contains('Einkauf')));
  });
}
