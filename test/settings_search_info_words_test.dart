// Details that moved behind a settings "i" (Dec 19) stay findable: a search
// for a word from them still lands on the row.
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/ui/settings/settings_place.dart'
    show settingsSearchHits;

void main() {
  test('words behind an "i" still find their row', () {
    const cases = {
      'meeting': 'Direct connections with non-friends',
      'server members': 'Direct connections with non-friends',
      'end-to-end': 'Always relay calls',
      'sender': 'Hold my messages',
      'invite': 'Show link previews',
      'rate limit': 'Your own KLIPY key',
      'tiktok': 'Social preview proxy',
      'seven days': 'Let restored backups join on their own',
      'headset': 'Start calls on the speaker',
    };
    for (final MapEntry(key: q, value: label) in cases.entries) {
      final hits = settingsSearchHits(q, AgeGateMode.desktop, earpiece: true);
      expect(hits.any((e) => e.label == label), isTrue, reason: q);
    }
  });
}
