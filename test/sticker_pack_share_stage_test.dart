import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:path/path.dart' as p;

/// Review rr3 F7: a sticker pack shared into a chat stayed in plain in
/// `<cache>/pack_share` until a wipe.
class _Api implements RustLibApi {
  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  Future<BigInt> crateApiStickersExportPersonalStickerPack({
    required String pack,
    required String outputPath,
  }) async {
    File(outputPath).writeAsBytesSync([1, 2, 3]);
    return BigInt.from(3);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late Directory cache;

  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(() {
    cache = Directory.systemTemp.createTempSync('pack_share');
    debugForgetLiveStages();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (call) async => switch (call.method) {
                  'getApplicationSupportDirectory' => '${cache.path}/support',
                  _ => cache.path,
                });
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    cache.deleteSync(recursive: true);
  });

  test('a shared pack goes once the chat has read it', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    await PickedCopies.markStoredPicksKept();
    String? shared;
    final read = await withStagedFile(
      'Cats.hollow-pack',
      (path) => _Api()
          .crateApiStickersExportPersonalStickerPack(pack: 'Cats', outputPath: path),
      (path) async {
        shared = path;
        return File(path).readAsBytesSync();
      },
    );
    expect(read, [1, 2, 3], reason: 'the chat read the pack');
    expect(p.basename(p.dirname(shared!)), startsWith('.save_'),
        reason: 'not in a Save stage, which a kill leaves to the next launch');
    expect(File(shared!).existsSync(), isFalse,
        reason: 'the shared pack stayed in plain after the send');
    expect(Directory(p.dirname(shared!)).existsSync(), isFalse);
    final share = File('lib/src/ui/chat/sticker_pack_actions.dart')
        .readAsStringSync()
        .split('Future<void> shareStickerPackToChat(')[1];
    expect(share.substring(0, share.indexOf('\n}')),
        contains('await withStagedFile('));
    expect(share.substring(0, share.indexOf('\n}')),
        isNot(contains('getTemporaryDirectory')));
  });

  test('a stage a kill left goes at the next launch', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final left = File('${cache.path}/.save_17660000000000/Cats.hollow-pack')
      ..createSync(recursive: true);
    await sweepStaleSaveStages(stagesOnly: true);
    expect(left.existsSync(), isFalse);
  });

  test('a Save before the stored picks are kept spares the loose files they '
      'may be', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final loose = File('${cache.path}/old.hollow-archive')..createSync();
    await withStagedFile('x.hollow-pack', (path) async {
      File(path).writeAsBytesSync([1]);
    }, (_) async {});
    expect(loose.existsSync(), isTrue,
        reason: 'a Save swept an imported archive before it was kept');
    await PickedCopies.markStoredPicksKept();
    await withStagedFile('x.hollow-pack', (path) async {
      File(path).writeAsBytesSync([1]);
    }, (_) async {});
    expect(loose.existsSync(), isFalse);
  });
}
