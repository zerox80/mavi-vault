import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:mavinator/src/names.dart';
import 'package:mavinator/src/registry.dart';
import 'package:mavinator/src/ui.dart';

void main() {
  test('formatSize', () {
    expect(formatSize(0), '0 B');
    expect(formatSize(1023), '1023 B');
    expect(formatSize(1536), '1.5 KB');
    expect(formatSize(50 * 1024 * 1024), '50 MB');
  });

  test('validateName', () {
    expect(validateName('Taxes 2026'), isNull);
    expect(validateName(''), isNotNull);
    expect(validateName('a/b'), isNotNull);
    expect(validateName('..'), isNotNull);
  });

  test('canRunCode', () {
    for (final name in ['setup.exe', 'Invoice.pdf.EXE', 'a.lnk', 'a.js', '.bat', 'a.exe ', 'a.{3050F4D8-98B5-11CF-BB82-00AA00BDCE0B}']) {
      expect(canRunCode(name), isTrue, reason: name);
    }
    for (final name in ['Taxes 2025.pdf', 'exe', 'notes.exe.txt', 'Lease.docx', 'photo.jpg', '']) {
      expect(canRunCode(name), isFalse, reason: name);
    }
  });

  test('visibleName', () {
    expect(visibleName('Invoice\u202efdp.exe'), 'Invoice\ufffdfdp.exe');
    expect(visibleName('a\nb'), 'a\ufffdb');
    expect(visibleName('Übersicht – 2026 (שלום) 📄.pdf'), 'Übersicht – 2026 (שלום) 📄.pdf');
  });

  test('registry saves, orders and forgets', () async {
    final dir = await Directory.systemTemp.createTemp('mavinator-reg');
    addTearDown(() => dir.delete(recursive: true));
    var r = await VaultRegistry.load(dir: dir);
    expect(r.entries, isEmpty);
    await r.add('/media/ssd/A');
    await r.add('/media/ssd/B', name: 'Photos', opened: true);
    await r.add('/media/ssd/A/../A'); // same path
    r = await VaultRegistry.load(dir: dir);
    expect(r.entries.map((e) => e.name), ['Photos', 'A']);
    expect(r.entries.first.available, isFalse);
    await r.remove('/media/ssd/B');
    r = await VaultRegistry.load(dir: dir);
    expect(r.entries.map((e) => e.path), ['/media/ssd/A']);
  });
}
