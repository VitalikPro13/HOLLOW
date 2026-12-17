// The "@name" tag inside a message follows the rule the highlight and the
// notifications follow (rust node/mentions.rs): both read the same cases.
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/mention_names.dart';

/// Every tag in [text] for members called [names], as the parser walks it.
List<String> _tags(Iterable<String> names, String text) {
  final held = MemberNames(names);
  final tags = <String>[];
  for (var i = text.indexOf('@'); i >= 0; i = text.indexOf('@', i)) {
    final end = text.startsWith('@everyone', i)
        ? i + '@everyone'.length
        : held.mentionEnd(text, i);
    if (end != null) tags.add(text.substring(i, end));
    i = end ?? i + 1;
  }
  return tags;
}

void main() {
  test('the tags are the mentions Rust counts', () {
    final cases = (jsonDecode(File('test/mention_vectors.json')
        .readAsStringSync()) as Map)['cases'] as List;
    expect(cases.length, greaterThan(20));
    for (final c in cases.cast<Map<String, dynamic>>()) {
      final people = (c['people'] as Map).cast<String, List<dynamic>>();
      final tags =
          _tags(people.values.expand((n) => n.cast<String>()), c['text']);
      expect(tags, c['tags'], reason: '${c['text']}');
      if (c['everyone'] == true) continue;
      // Whoever a tag names is whoever Rust says was mentioned.
      final named = {
        for (final MapEntry(key: id, value: names) in people.entries)
          for (final name in names.cast<String>())
            for (final tag in tags)
              if (MemberNames([name]).mentionEnd(tag, 0) == tag.length) id,
      };
      expect(named, (c['named'] as List).toSet(), reason: '${c['text']}');
    }
  });

  test('the prefix search finds what a walk over every name would', () {
    final random = Random(7);
    String word(int max) => [
          for (var i = random.nextInt(max); i >= 0; i--)
            ['a', 'b', ' ', 'é', ','][random.nextInt(5)],
        ].join();
    for (var round = 0; round < 5000; round++) {
      final names = [for (var i = 0; i < 6; i++) word(4)];
      final rest = word(7);
      String? longest;
      for (final name in names.map((n) => n.trim())) {
        final whole = name.isNotEmpty &&
            rest.startsWith(name) &&
            !RegExp('^[abé]').hasMatch(rest.substring(name.length));
        if (whole && name.length > (longest?.length ?? 0)) longest = name;
      }
      expect(MemberNames(names).mentionEnd('@$rest', 0),
          longest == null ? null : longest.length + 1,
          reason: '$names in "$rest"');
    }
  });

  test('a post full of "@"s in a big server reads in bounded time', () {
    final names =
        MemberNames([for (var i = 0; i < 3000; i++) 'a ${'$i'.padLeft(5, '0')}']);
    for (final text in ['@a ' * 21000, '@' * 64000, '@a 0000' * 9000]) {
      final clock = Stopwatch()..start();
      for (var i = 0; i < text.length; i++) {
        if (text[i] == '@') names.mentionEnd(text, i);
      }
      expect(clock.elapsed, lessThan(const Duration(seconds: 2)));
    }
  });

  test('the same names are the same list, whatever their order and case', () {
    expect(MemberNames(const ['Ann', 'Bo']), MemberNames(const ['bo', 'ann ']));
    expect(MemberNames(const ['Ann']), isNot(MemberNames(const ['Bo'])));
  });
}
