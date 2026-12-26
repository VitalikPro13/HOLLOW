/// F-Droid's store page is read from `fastlane/metadata/android` at the release
/// tag. fdroidserver cuts a text that is too long without a word and drops a
/// picture it does not know, so a mistake shows only on the live page.
library;

import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';

const _root = 'fastlane/metadata/android/en-US';

/// fdroidserver's `char_limits`, in characters.
const _limits = {
  'title.txt': 50,
  'short_description.txt': 80,
  'full_description.txt': 4000,
};
const _changelogLimit = 500;

/// The documented tags F-Droid's website keeps. The app has no list of its own.
const _tags = {
  'a', 'b', 'big', 'blockquote', 'br', 'cite', 'em', 'i', 'li', 'ol', //
  'small', 'strike', 'strong', 'sub', 'sup', 'tt', 'u', 'ul',
};

/// What the F-Droid build leaves out (`kFdroidBuild`): named only in the part
/// that says so.
const _leftOut = [
  'shop', 'klipy', 'giphy', 'frankerfacez', 'ffz', 'igdb', 'twitch', //
  'search for gifs', 'firebase', 'play store',
];
const _leftOutHeading = '<b>If you know the version from our website</b>';

String _read(String name) =>
    File('$_root/$name').readAsStringSync().replaceAll('\r\n', '\n');

List<File> _changelogs() {
  final dir = Directory('$_root/changelogs');
  return dir.existsSync() ? dir.listSync().whereType<File>().toList() : [];
}

List<String> problemsIn(String text, int limit) => [
      if (text.trim().isEmpty) 'empty',
      if (text.trim().runes.length > limit)
        '${text.trim().runes.length} characters, $limit allowed',
      if (text.contains(RegExp('[\u2013\u2014]'))) 'a dash as punctuation',
      for (final m in RegExp(r'</?\s*([a-zA-Z0-9]+)[^>]*>').allMatches(text))
        if (!_tags.contains(m.group(1)!.toLowerCase())) 'tag ${m.group(0)}',
      for (final tag in ['b', 'i', 'ul', 'ol', 'li', 'a'])
        if (RegExp('<$tag[ >]').allMatches(text).length !=
            '</$tag>'.allMatches(text).length)
          'unclosed <$tag>',
    ];

List<String> leftOutClaims(String description) {
  final start = description.indexOf(_leftOutHeading);
  final end = start < 0 ? -1 : description.indexOf('\n\n', start);
  final claims = start < 0
      ? description
      : description.replaceRange(
          start, end < 0 ? description.length : end, '');
  return [
    for (final word in _leftOut)
      if (claims.toLowerCase().contains(word)) word,
  ];
}

/// Width, height and colour type of a PNG.
(int, int, int) _png(String name) {
  final bytes = File('$_root/images/$name').readAsBytesSync();
  expect(bytes.sublist(0, 8), [137, 80, 78, 71, 13, 10, 26, 10],
      reason: '$name is no PNG');
  final header = ByteData.sublistView(bytes);
  return (header.getUint32(16), header.getUint32(20), bytes[25]);
}

void main() {
  for (final MapEntry(key: name, value: limit) in _limits.entries) {
    test('$name fits F-Droid', () {
      expect(problemsIn(_read(name), limit), isEmpty);
    });
  }

  test('title and summary are one plain line', () {
    for (final name in ['title.txt', 'short_description.txt']) {
      final line = _read(name).trim();
      expect(line, isNot(contains('\n')), reason: name);
      expect(line, isNot(contains('<')), reason: name);
      expect(line, isNot(endsWith('.')), reason: name);
    }
  });

  test('the description claims nothing this build leaves out', () {
    final text = _read('full_description.txt');
    expect(text, contains(_leftOutHeading));
    expect(leftOutClaims(text), isEmpty);
    expect(leftOutClaims('${_read('short_description.txt')}\n$text'), isEmpty);
  });

  test('the description says what F-Droid and its readers must know', () {
    final text = _read('full_description.txt');
    for (final needed in [
      'UnifiedPush', // no wake-ups without one
      'relay.anonlisten.com', // the default server, and that it can change
      'run your own', // keeps the TetheredNet label off
      'https://github.com/VitalikPro13/HOLLOW',
    ]) {
      expect(text, contains(needed));
    }
  });

  test('changelogs fit and carry an F-Droid version code', () {
    final codes = RegExp(r'"[\w-]+" to (\d)')
        .allMatches(RegExp(r'val abiDigit = mapOf\((.*)\)')
            .firstMatch(File('android/app/build.gradle.kts').readAsStringSync())!
            .group(1)!)
        .map((m) => int.parse(m.group(1)!));
    final highest = codes.reduce((a, b) => a > b ? a : b);
    for (final file in _changelogs()) {
      final name = file.uri.pathSegments.last;
      expect(name, matches(RegExp('^\\d+$highest\\.txt\$')),
          reason: 'F-Droid shows the file of the highest ABI code');
      expect(problemsIn(utf8.decode(file.readAsBytesSync()), _changelogLimit),
          isEmpty,
          reason: name);
    }
  });

  test('the pictures have the sizes stores expect', () {
    final (iw, ih, _) = _png('icon.png');
    expect((iw, ih), (512, 512));
    final (gw, gh, type) = _png('featureGraphic.png');
    expect((gw, gh), (1024, 500));
    expect(type, 2, reason: 'a see-through header shows the page behind it');
  });

  test('eight slides of one size, numbered in order', () {
    final slides = Directory('$_root/images/phoneScreenshots')
        .listSync()
        .map((f) => f.uri.pathSegments.last)
        .toSet();
    expect(slides, {for (var n = 1; n <= 8; n++) '$n.png'});
    for (final slide in slides) {
      expect(_png('phoneScreenshots/$slide'), (1080, 2340, 2), reason: slide);
    }
  });

  test('the checks catch what they are for', () {
    expect(problemsIn('a' * 81, 80), hasLength(1));
    expect(problemsIn('voice \u2014 and video', 80), hasLength(1));
    expect(problemsIn('<img src="x">', 80), hasLength(1));
    expect(problemsIn('<b>open', 80), ['unclosed <b>']);
    expect(problemsIn(' ', 80), ['empty']);
    expect(leftOutClaims('Search for GIFs\n\n$_leftOutHeading\nno Twitch\n\nx'),
        ['search for gifs']);
    expect(leftOutClaims('$_leftOutHeading\nno Twitch\n\nTwitch sign-in'),
        ['twitch']);
  });
}
