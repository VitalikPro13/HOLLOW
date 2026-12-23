import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/moderation_format.dart';

final _t = DateTime(2026, 12, 23, 10);

({DateTime at, String? albumId}) _post(Duration after, [String? album]) =>
    (at: _t.add(after), albumId: album);

void main() {
  const s = Duration(seconds: 1);

  test('an album is one post, begun by its first file', () {
    expect(newestPostStart([]), isNull);
    expect(newestPostStart([_post(s), _post(s * 9)]), _t.add(s * 9));
    expect(
        newestPostStart(
            [_post(s), _post(s * 20, 'a'), _post(s * 5, 'a'), _post(s * 9, 'a')]),
        _t.add(s * 5),
        reason: 'the files come in any order');
    expect(
        newestPostStart([_post(s * 5, 'a'), _post(s * 7), _post(s * 9, 'a')]),
        _t.add(s * 7),
        reason: 'a post in the middle of an album starts its own wait');
    expect(newestPostStart([_post(s * 5, 'a'), _post(s * 7, 'b')]),
        _t.add(s * 7));
    expect(newestPostStart([_post(s * 5, ''), _post(s * 7, '')]),
        _t.add(s * 7),
        reason: 'an empty id is no album');
  });

  test('files further apart than an album lasts are posts of their own', () {
    expect(newestPostStart([_post(Duration.zero, 'a'), _post(kAlbumSpan, 'a')]),
        _t);
    final past = kAlbumSpan + s;
    expect(newestPostStart([_post(Duration.zero, 'a'), _post(past, 'a')]),
        _t.add(past));
  });

  test('the album bounds are the ones Rust judges by', () {
    final rust =
        File('rust/hollow_core/src/node/slow_mode.rs').readAsStringSync();
    expect(rust,
        contains('const MAX_ALBUM_PARTS: usize = $kMaxAlbumItems;'));
    expect(rust,
        contains('const ALBUM_SPAN_MS: i64 = ${kAlbumSpan.inMinutes} * 60 * 1000;'));
  });
}
