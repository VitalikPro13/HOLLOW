import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/ui/chat/sticker_pack_card.dart'
    show kStickerPackExtension;
import 'package:path/path.dart' as p;

/// Every Hollow file a person imports must be pickable on a phone: iOS greys
/// out a file whose ending has no type (Vitalik's iPhone, Dec 18: an exported
/// .hollow-archive), Android shows every file for an ending it has no MIME type
/// for, so the name is checked after the pick.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  // Endings iOS and Android know on their own (public.json, public.zip-archive,
  // the audio types); every other ending is Hollow's and needs an exported type.
  const systemKnown = {'json', 'zip', 'mp3', 'wav', 'ogg', 'flac', 'm4a'};

  group('iOS exports a type for every Hollow ending', () {
    final plist = File(
      'ios/Runner/Info.plist',
    ).readAsStringSync().replaceAll('\r\n', '\n');
    final exported = RegExp(
      r'<key>UTExportedTypeDeclarations</key>\s*<array>(.*?)\n\t</array>',
      dotAll: true,
    ).firstMatch(plist)?.group(1);
    final declarations = exported == null
        ? const <String>[]
        : RegExp(
            r'<dict>(.*?)\n\t\t</dict>',
            dotAll: true,
          ).allMatches(exported).map((m) => m.group(1)!).toList();

    for (final ext in {
      for (final kind in ImportKind.values) ...kind.extensions,
    }.difference(systemKnown)) {
      test('.$ext', () {
        final mine = declarations.where(
          (d) => RegExp(
            '<key>public.filename-extension</key>\\s*<array>[^<]*(<string>[^<]*</string>\\s*)*?<string>${RegExp.escape(ext)}</string>',
          ).hasMatch(d),
        );
        expect(
          mine,
          hasLength(1),
          reason: 'no UTExportedTypeDeclarations entry',
        );
        final d = mine.single;
        expect(
          RegExp(
            r'<key>UTTypeIdentifier</key>\s*<string>\$\(HOLLOW_BUNDLE_ID\)\.[a-z-]+</string>',
          ).hasMatch(d),
          isTrue,
        );
        // public.data only: a type conforming to public.zip-archive is
        // expanded by the Files app on a tap.
        expect(
          RegExp(
            r'<key>UTTypeConformsTo</key>\s*<array>\s*<string>public\.data</string>\s*</array>',
          ).hasMatch(d),
          isTrue,
        );
        expect(
          RegExp(
            r'<key>UTTypeDescription</key>\s*<string>Hollow [^<]+</string>',
          ).hasMatch(d),
          isTrue,
        );
      });
    }

    test('every exported type is one an import picks', () {
      final ours = {for (final kind in ImportKind.values) ...kind.extensions};
      for (final m in RegExp(
        r'<string>([a-z-]+)</string>',
      ).allMatches(exported ?? '')) {
        final s = m.group(1)!;
        if (s.contains('.')) continue;
        expect(ours, contains(s));
      }
    });
  });

  test('the sticker pack kind names the sticker pack ending', () {
    expect(ImportKind.stickerPack.extensions, contains(kStickerPackExtension));
  });

  test('a name passes in any case, a near miss does not', () {
    expect(ImportKind.archive.accepts('Chat.HOLLOW-ARCHIVE'), isTrue);
    expect(ImportKind.backup.accepts('me (1).hollow'), isTrue);
    expect(ImportKind.backup.accepts('me.hollow-archive'), isFalse);
    expect(ImportKind.backup.accepts('hollow'), isFalse);
    expect(ImportKind.hollowpack.accepts('art.hollow-pack'), isFalse);
    expect(ImportKind.stickerPack.accepts('cats.zip'), isTrue);
    expect(ImportKind.ringtone.accepts('ring.M4A'), isTrue);
  });

  test('the wrong-file sentence names every ending', () {
    expect(
      ImportKind.serverTemplate.wrongFile,
      "That isn't a server template. Pick a file that ends in .json.",
    );
    expect(
      ImportKind.ringtone.wrongFile,
      "That isn't a sound file. Pick a file that ends in .mp3, .wav, .ogg, "
      '.flac or .m4a.',
    );
    for (final kind in ImportKind.values.where((k) => k.refusesByName)) {
      expect(kind.wrongFile, isNot(contains('\u2014')));
    }
  });

  test('only kinds whose import reads no bytes refuse by name', () {
    expect(
      {for (final k in ImportKind.values) if (!k.refusesByName) k},
      {
        ImportKind.backup,
        ImportKind.archive,
        ImportKind.shards,
        ImportKind.hollowpack,
        ImportKind.stickerPack,
      },
    );
  });

  group('pickImport', () {
    late Directory base;
    late _Picker picker;

    setUp(() {
      base = Directory.systemTemp.createTempSync('import_kinds');
      Directory('${base.path}/cache').createSync();
      PickedCopies.debugIosTemp = Directory('${base.path}/tmp')..createSync();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (call) async => switch (call.method) {
              'getTemporaryDirectory' => '${base.path}/cache',
              _ => '${base.path}/docs',
            },
          );
      picker = _Picker();
      FilePicker.platform = picker;
    });
    tearDown(() {
      debugDefaultTargetPlatformOverride = null;
      PickedCopies.debugIosTemp = null;
      base.deleteSync(recursive: true);
    });

    File copy(String name) => File('${base.path}/cache/file_picker/1766/$name')
      ..createSync(recursive: true)
      ..writeAsBytesSync([1, 2, 3]);

    test('filters by the kind\'s endings on every platform', () async {
      for (final platform in [
        TargetPlatform.iOS,
        TargetPlatform.android,
        TargetPlatform.windows,
      ]) {
        debugDefaultTargetPlatformOverride = platform;
        for (final kind in ImportKind.values) {
          picker.files = [];
          await PickedCopies.pickImport(kind);
          expect(picker.type, FileType.custom, reason: '$platform $kind');
          expect(picker.extensions, kind.extensions, reason: '$platform $kind');
        }
      }
    });

    test(
      'Android: a file of another kind is refused and its copy goes',
      () async {
        debugDefaultTargetPlatformOverride = TargetPlatform.android;
        final wrong = copy('photo.jpg');
        picker.files = [wrong];
        final pick = await PickedCopies.pickImport(ImportKind.serverTemplate);
        expect(pick!.wrongKind, isTrue);
        expect(pick.path, isNull);
        expect(wrong.existsSync(), isFalse);
      },
    );

    test('Android: a file of the kind comes back as picked', () async {
      debugDefaultTargetPlatformOverride = TargetPlatform.android;
      final right = copy('Chat.hollow-archive');
      picker.files = [right];
      final pick = await PickedCopies.pickImport(ImportKind.archive);
      expect(pick!.wrongKind, isFalse);
      expect(pick.path, right.path);
      expect(right.existsSync(), isTrue);
    });

    // A mail or download app renames a valid file, a provider with no name
    // gives file_picker's `unamed`: the import's own check decides.
    test('Android: a renamed file of a kind that checks its bytes is picked',
        () async {
      debugDefaultTargetPlatformOverride = TargetPlatform.android;
      for (final (kind, name) in [
        (ImportKind.backup, 'me.hollow.zip'),
        (ImportKind.backup, 'unamed'),
        (ImportKind.archive, 'chat.hollow-archive.zip'),
        (ImportKind.shards, 'server.bin'),
        (ImportKind.hollowpack, 'art.hollowpack.zip'),
        (ImportKind.stickerPack, 'cats'),
      ]) {
        final renamed = copy(name);
        picker.files = [renamed];
        final pick = await PickedCopies.pickImport(kind);
        expect(pick!.wrongKind, isFalse, reason: '$kind $name');
        expect(pick.path, renamed.path, reason: '$kind $name');
        expect(renamed.existsSync(), isTrue, reason: '$kind $name');
      }
    });

    test('a cancelled pick is null', () async {
      picker.files = null;
      expect(await PickedCopies.pickImport(ImportKind.backup), isNull);
    });
  });

  test('every Hollow import picks through pickImport, never a bare picker', () {
    const sites = {
      'lib/src/ui/dialogs/welcome_dialog.dart': 'backup',
      'lib/src/ui/shell/key_missing_dialog.dart': 'backup',
      'lib/src/ui/archive/imported_archives_view.dart': 'archive',
      'lib/src/ui/dialogs/shard_bundle_dialog.dart': 'shards',
      'lib/src/ui/shop/hollowpack_import.dart': 'hollowpack',
      'lib/src/ui/chat/sticker_pack_actions.dart': 'stickerPack',
      'lib/src/ui/settings/server_template.dart': 'serverTemplate',
      'lib/src/ui/settings/verify_proof_section.dart': 'proof',
      'lib/src/ui/settings/audio_section.dart': 'ringtone',
    };
    for (final MapEntry(key: path, value: kind) in sites.entries) {
      final src = File(path).readAsStringSync();
      expect(
        src,
        contains('PickedCopies.pickImport(ImportKind.$kind'),
        reason: path,
      );
      // A kind refused by name shows why; one whose import checks the bytes
      // has no wrong pick to show.
      expect(src.contains('wrongKind'),
          ImportKind.values.byName(kind).refusesByName,
          reason: path);
    }
    // No pick names a Hollow ending past pickImport, and no site goes back to
    // showing every file on a phone.
    final hollowEnding = RegExp(
      r"allowedExtensions:[^\n;]*'(hollow|hollow-archive|hollow-shards|hollowpack|hollow-pack|json)'|kStickerPackExtension\s*,\s*'zip'",
    );
    for (final f in Directory('lib').listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.dart')) continue;
      final path = p.posix.joinAll(p.split(f.path));
      if (path.contains('lib/src/rust/')) continue;
      final src = f.readAsStringSync().replaceAll('\r\n', '\n');
      for (final call in RegExp(
        r'PickedCopies\.pickFiles\(([^;]*?)\);',
        dotAll: true,
      ).allMatches(src)) {
        expect(hollowEnding.hasMatch(call.group(1)!), isFalse, reason: path);
        expect(
          call.group(1)!,
          isNot(contains('mobile ? FileType.any')),
          reason: path,
        );
        expect(
          call.group(1)!,
          isNot(contains('isMobile ? FileType.any')),
          reason: path,
        );
      }
    }
  });
}

class _Picker extends FilePicker {
  List<File>? files;
  FileType? type;
  List<String>? extensions;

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
  }) async {
    this.type = type;
    extensions = allowedExtensions;
    final picked = files;
    if (picked == null) return null;
    return FilePickerResult([
      for (final f in picked)
        PlatformFile(path: f.path, name: p.basename(f.path), size: 3),
    ]);
  }
}
