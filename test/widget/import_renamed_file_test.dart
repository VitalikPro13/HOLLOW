import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/archive/imported_archives_view.dart';

import '../helpers/test_app.dart';

class _Api implements RustLibApi {
  final verified = <String>[];

  @override
  Future<Never> crateApiArchiveVerifyArchive({required String archivePath}) {
    verified.add(archivePath);
    return Completer<Never>().future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Picker extends FilePicker {
  _Picker(this.file);
  final File file;

  @override
  Future<FilePickerResult?> pickFiles({
    String? dialogTitle,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Function(FilePickerStatus)? onFileLoading,
    bool allowCompression = false,
    int compressionQuality = 0,
    bool allowMultiple = false,
    bool withData = false,
    bool withReadStream = false,
    bool lockParentWindow = false,
    bool readSequential = false,
  }) async =>
      FilePickerResult([
        PlatformFile(
            path: file.path, name: file.uri.pathSegments.last, size: 3),
      ]);
}

/// Android shows every file for an ending it has no MIME type for, and a
/// valid archive can arrive renamed by the app it came through: the archive's
/// own check decides, never its name.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory cache;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.verified.clear();
    cache = Directory.systemTemp.createTempSync('import_renamed');
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => cache.path);
  });
  tearDown(() {
    AtRest.debugSealFrom = null;
    debugDefaultTargetPlatformOverride = null;
    cache.deleteSync(recursive: true);
  });

  testWidgets('Load an archive hands a renamed archive to its check',
      (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final renamed = File('${cache.path}/file_picker/1766/chat.hollow-archive.zip')
      ..createSync(recursive: true)
      ..writeAsBytesSync([1, 2, 3]);
    FilePicker.platform = _Picker(renamed);
    // The phone keeps the pick sealed in the data root before the check.
    AtRest.debugSealFrom = (src, dest) async =>
        File(src).copySync((File(dest)..parent.createSync(recursive: true)).path);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(body: Center(child: LoadArchiveButton())),
      ),
    ));
    await tester.tap(find.text('Load an archive'));
    for (var i = 0; i < 40 && api.verified.isEmpty; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 25)));
      await tester.pump();
    }

    expect(api.verified, hasLength(1));
    expect(api.verified.single, endsWith('chat.hollow-archive.zip'));
    expect(renamed.existsSync(), isFalse, reason: 'kept, the picker copy gone');
    expect(find.textContaining("That isn't"), findsNothing);
    await tester.pump(const Duration(seconds: 10));
    debugDefaultTargetPlatformOverride = null;
  });
}
