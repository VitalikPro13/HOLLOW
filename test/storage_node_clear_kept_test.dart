import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/ui/settings/storage_section.dart';

void main() {
  group('Clear downloads says what it kept for the storage node (S7, F6)', () {
    test('nothing kept reads as before', () {
      expect(clearResultToast(0, 0), 'Nothing was cleared');
      expect(clearResultToast(2048, 0), startsWith('Freed '));
      expect(clearResultToast(2048, 0), isNot(contains('storage node')));
    });

    test('a kept file is named, with or without bytes freed', () {
      expect(clearResultToast(0, 1),
          'Kept 1 file that is still being copied to your storage node.');
      expect(clearResultToast(0, 3),
          'Kept 3 files that are still being copied to your storage node.');
      final both = clearResultToast(2048, 2);
      expect(both, startsWith('Freed '));
      expect(both,
          endsWith('. Kept 2 files that are still being copied to your storage node.'));
    });
  });
}
