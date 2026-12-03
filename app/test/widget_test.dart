import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:mavinator/src/registry.dart';
import 'package:mavinator/src/ui.dart';

void main() {
  test('formatSize', () {
    expect(formatSize(0), '0 B');
    expect(formatSize(1023), '1023 B');
    expect(formatSize(1536), '1,5 KB');
    expect(formatSize(50 * 1024 * 1024), '50 MB');
  });

  test('validateName', () {
    expect(validateName('Steuer 2026'), isNull);
    expect(validateName(''), isNotNull);
    expect(validateName('a/b'), isNotNull);
    expect(validateName('..'), isNotNull);
  });

  test('registry saves, orders and forgets', () async {
    final dir = await Directory.systemTemp.createTemp('mavinator-reg');
    addTearDown(() => dir.delete(recursive: true));
    var r = await VaultRegistry.load(dir: dir);
    expect(r.entries, isEmpty);
    await r.add('/media/ssd/A');
    await r.add('/media/ssd/B', name: 'Bilder', opened: true);
    await r.add('/media/ssd/A/../A'); // derselbe Pfad
    r = await VaultRegistry.load(dir: dir);
    expect(r.entries.map((e) => e.name), ['Bilder', 'A']);
    expect(r.entries.first.available, isFalse);
    await r.remove('/media/ssd/B');
    r = await VaultRegistry.load(dir: dir);
    expect(r.entries.map((e) => e.path), ['/media/ssd/A']);
  });
}
