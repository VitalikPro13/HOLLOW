/// The bundled app guides say only what the build they ship in does (#56).
library;

import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/providers/help_manifest_provider.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  Future<List<String>> texts({required bool twitch}) async {
    final c = ProviderContainer(
        overrides: [twitchAvailableProvider.overrideWithValue(twitch)]);
    addTearDown(c.dispose);
    final manifest = await c.read(helpManifestProvider.future);
    return [
      for (final m in manifest.modules)
        for (final l in m.lessons)
          for (final s in l.sections) s.text,
    ];
  }

  test('a build without Twitch never sends anyone to it', () async {
    final all = await texts(twitch: true);
    final without = await texts(twitch: false);
    expect(all.where((t) => t.contains('connect your Twitch account')),
        hasLength(1));
    expect(without.where((t) => t.contains('Twitch')), isEmpty);
    expect(without, [for (final t in all) if (!t.contains('Twitch')) t],
        reason: 'nothing else is lost');
  });

  test('a section names only a need the app knows', () {
    final needs = RegExp(r'"needs": "(\w+)"')
        .allMatches(File('assets/help/manifest.json').readAsStringSync())
        .map((m) => m.group(1));
    expect(needs.toSet(), {'twitch'});
  });

  test('the update check is told as a computer\'s own', () async {
    final updates =
        (await texts(twitch: true)).singleWhere((t) => t.startsWith('Updates '));
    expect(updates, contains('On a computer Hollow also checks'));
  });
}
