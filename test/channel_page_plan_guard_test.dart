// e15-t3: the channel pane's first load and local pages plan on the time index only
// while the database has no planner statistics. After ANALYZE (or PRAGMA optimize,
// which may run it) SQLite picks idx_channel_msgs_updated and sorts the whole channel
// on every open again, silently. Nothing in the node may gather them.
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// [source] with `//` comments blanked, so a comment naming the rule is not a hit.
String _code(String source) => source
    .replaceAll('\r\n', '\n')
    .split('\n')
    .map((l) {
      final at = l.indexOf('//');
      return at < 0 ? l : l.substring(0, at);
    })
    .join('\n');

final _gathersStats = [
  RegExp(r'\banalyze\b', caseSensitive: false),
  RegExp(r'pragma\s+optimize', caseSensitive: false),
  RegExp(r'''pragma_update\([^)]*["']optimize["']''', caseSensitive: false),
  RegExp(r'sqlite_stat', caseSensitive: false),
];

List<String> planStatsHits(String path, String source) {
  final code = _code(source);
  return [
    for (final re in _gathersStats)
      for (final m in re.allMatches(code)) '$path: ${m.group(0)}',
  ];
}

void main() {
  test('nothing in the node gathers planner statistics', () {
    final root = Directory('rust/hollow_core/src');
    expect(root.existsSync(), isTrue, reason: 'run from the repo root');
    final hits = <String>[];
    for (final f in root.listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.rs')) continue;
      hits.addAll(planStatsHits(f.path, f.readAsStringSync()));
    }
    expect(hits, isEmpty,
        reason: 'ANALYZE or PRAGMA optimize flips the channel load back to a '
            'whole-channel sort (storage/messages.rs load_channel_messages)');
  });

  test('the scan sees a statistics call and skips a comment', () {
    expect(planStatsHits('x.rs', 'conn.execute_batch("ANALYZE;")?;'), isNotEmpty);
    expect(planStatsHits('x.rs', 'conn.execute_batch("PRAGMA optimize;")?;'),
        isNotEmpty);
    expect(planStatsHits('x.rs', 'c.pragma_update(None, "optimize", 0x10002)?;'),
        isNotEmpty);
    expect(planStatsHits('x.rs', '// nothing runs ANALYZE here'), isEmpty);
    expect(
        planStatsHits('x.rs',
            "conn.execute_batch(\"INSERT INTO fts(fts) VALUES('optimize');\")"),
        isEmpty);
  });
}
