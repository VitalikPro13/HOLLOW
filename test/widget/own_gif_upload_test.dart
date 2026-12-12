/// An own-GIF or sticker upload outlives the surface that started it: the
/// person closes the picker (or leaves the tab) while Rust converts, and the
/// stored file still shows everywhere at once, not after a restart.
library;

import 'dart:async';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/own_gif_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/rust/api/own_gifs.dart';
import 'package:hollow/src/rust/api/stickers.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/chat/own_gif_upload.dart';
import 'package:hollow/src/ui/chat/sticker_picker.dart';

import '../helpers/fake_vault_api.dart';

class _Api extends FakeVaultApi {
  Completer<void> gate = Completer<void>();
  int started = 0;

  @override
  Future<PersonalGif> crateApiOwnGifsProcessAndStoreOwnGif(
      {required String path, required String name}) async {
    started++;
    await gate.future;
    final g = PersonalGif(
        hash: (started.toRadixString(16).padLeft(2, '0')) * 32,
        name: '',
        w: 8,
        h: 8,
        source: 'upload');
    gifs = [g, ...gifs];
    return g;
  }

  @override
  Future<ProcessedSticker> crateApiStickersProcessAndStoreStickerFile(
      {required String path}) async {
    started++;
    await gate.future;
    return ProcessedSticker(hash: 'cd' * 32, animated: false, w: 8, h: 8);
  }
}

class _Picker extends FilePicker {
  final List<String> names;
  _Picker(this.names);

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
        for (final n in names) PlatformFile(name: n, path: '/tmp/$n', size: 10),
      ]);
}

class _Host extends StatelessWidget {
  final void Function(BuildContext) onTap;
  const _Host(this.onTap);

  @override
  Widget build(BuildContext context) => GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => onTap(context),
        child: const SizedBox(width: 100, height: 100),
      );
}

Widget _scope(ProviderContainer c, Widget child) => UncontrolledProviderScope(
    container: c,
    child: Directionality(
        textDirection: TextDirection.ltr, child: Center(child: child)));

/// Starts the upload, closes the surface while the first file converts, then
/// lets every conversion finish.
Future<void> _closeMidConvert(
    WidgetTester t, ProviderContainer c, void Function(BuildContext) start) async {
  await t.pumpWidget(_scope(c, _Host(start)));
  await t.tap(find.byType(_Host));
  for (var i = 0; i < 5; i++) {
    await t.pump(const Duration(milliseconds: 10));
  }
  expect(api.started, 1, reason: 'converting');
  await t.pumpWidget(_scope(c, const SizedBox()));
  api.gate.complete();
  await t.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 100)));
  for (var i = 0; i < 10; i++) {
    await t.pump(const Duration(milliseconds: 10));
  }
}

final api = _Api();

void main() {
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.reset();
    api.gate = Completer<void>();
    api.started = 0;
  });

  testWidgets('closing the GIF picker mid-convert still shows every new GIF',
      (t) async {
    FilePicker.platform = _Picker(['wave.gif', 'spin.gif']);
    final c = ProviderContainer();
    addTearDown(c.dispose);
    expect(await c.read(personalGifsProvider.future), isEmpty);
    await _closeMidConvert(t, c, (context) => uploadOwnGifs(context, several: true));
    expect(api.started, 2, reason: 'the rest of the batch still converts');
    expect(await c.read(personalGifsProvider.future), hasLength(2),
        reason: 'the list every surface reads shows the stored GIFs');
    expect(c.read(ownGifUploadsProvider), 0, reason: 'no Converting cell left');
    expect(t.takeException(), isNull);
  });

  testWidgets('closing the sticker picker mid-convert still keeps the sticker',
      (t) async {
    FilePicker.platform = _Picker(['cat.png']);
    final c = ProviderContainer();
    addTearDown(c.dispose);
    expect(await c.read(personalStickersProvider.future), isEmpty);
    await _closeMidConvert(t, c, (context) => uploadStickerTo(context, 'Cats'));
    expect(api.stickers.map((s) => (s.pack, s.hash)), [('Cats', 'cd' * 32)],
        reason: 'kept in its pack, not only stored as a blob');
    expect(await c.read(personalStickersProvider.future), hasLength(1));
    expect(t.takeException(), isNull);
  });
}
