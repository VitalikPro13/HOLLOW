import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

/// The app's own faces, for a test that measures text or takes a picture: the test
/// face is about twice as wide.
Future<void> loadAppFonts() async {
  TestWidgetsFlutterBinding.ensureInitialized();
  final icons = await rootBundle
      .load('packages/lucide_icons_flutter/assets/lucide.ttf');
  await (FontLoader('packages/lucide_icons_flutter/Lucide')
        ..addFont(Future.value(icons)))
      .load();
  for (final (family, prefix) in [('Onest', 'Onest'), ('GeistMono', 'GeistMono')]) {
    final loader = FontLoader(family);
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf') || !name.startsWith(prefix)) continue;
      final bytes = File(face.path).readAsBytesSync();
      loader.addFont(Future.value(ByteData.view(bytes.buffer)));
    }
    await loader.load();
  }
}
