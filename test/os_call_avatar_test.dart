/// The call notification's face (#154): drawn by us as raw pixels, a still
/// for an animated avatar, centre-cropped, nothing for bytes that do not decode.
library;

import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/os_call_avatar.dart';
import 'package:image/image.dart' as img;

/// RGBA at (x, y) of a rendered face.
List<int> _px(OsCallAvatar a, int x, int y) {
  final i = (y * a.side + x) * 4;
  return a.rgba.sublist(i, i + 4);
}

void _near(List<int> got, List<int> want) {
  for (var i = 0; i < 4; i++) {
    expect((got[i] - want[i]).abs(), lessThanOrEqualTo(8),
        reason: 'channel $i of $got vs $want');
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('a still is drawn into a square of raw RGBA pixels', () async {
    final png = img.encodePng(img.Image(width: 4, height: 4)
      ..clear(img.ColorRgba8(200, 20, 20, 255)));
    final a = await renderOsCallAvatar(png, side: 8);
    expect(a, isNotNull);
    expect(a!.side, 8);
    expect(a.rgba.length, 8 * 8 * 4);
    _near(_px(a, 4, 4), [200, 20, 20, 255]);
  });

  test('a wide image keeps its centre, never squashed', () async {
    // Left third blue, middle third green, right third blue.
    final wide = img.Image(width: 60, height: 20)
      ..clear(img.ColorRgba8(0, 0, 255, 255));
    img.fillRect(wide,
        x1: 20, y1: 0, x2: 39, y2: 19, color: img.ColorRgba8(0, 255, 0, 255));
    final a = await renderOsCallAvatar(img.encodePng(wide), side: 8);
    _near(_px(a!, 1, 4), [0, 255, 0, 255]);
    _near(_px(a, 6, 4), [0, 255, 0, 255]);
  });

  test('an animated avatar gives its first frame', () async {
    final first = img.Image(width: 4, height: 4)
      ..clear(img.ColorRgb8(255, 0, 0));
    final second = img.Image(width: 4, height: 4)
      ..clear(img.ColorRgb8(0, 0, 255));
    first.addFrame(second);
    final gif = img.encodeGif(first);
    final a = await renderOsCallAvatar(gif, side: 4);
    expect(a, isNotNull);
    final p = _px(a!, 2, 2);
    expect(p[0], greaterThan(200), reason: 'red, the first frame: $p');
    expect(p[2], lessThan(50));
  });

  test('bytes that do not decode give no face', () async {
    expect(await renderOsCallAvatar(Uint8List.fromList([1, 2, 3, 4])), isNull);
    expect(await renderOsCallAvatar(Uint8List(0)), isNull);
  });

  // What the face was before the decode got a size bound: a full-size decode,
  // centre-cropped and drawn the same way.
  Future<Uint8List> fullSizeRender(Uint8List bytes, int side) async {
    final codec = await ui.instantiateImageCodec(bytes);
    final frame = (await codec.getNextFrame()).image;
    final w = frame.width.toDouble(), h = frame.height.toDouble();
    final crop = w < h ? w : h;
    final recorder = ui.PictureRecorder();
    ui.Canvas(recorder).drawImageRect(
        frame,
        ui.Rect.fromLTWH((w - crop) / 2, (h - crop) / 2, crop, crop),
        ui.Rect.fromLTWH(0, 0, side.toDouble(), side.toDouble()),
        ui.Paint()..filterQuality = ui.FilterQuality.medium);
    final square = await recorder.endRecording().toImage(side, side);
    final data = await square.toByteData(format: ui.ImageByteFormat.rawRgba);
    return data!.buffer.asUint8List();
  }

  img.Image pattern(int w, int h) {
    final im = img.Image(width: w, height: h);
    for (var y = 0; y < h; y++) {
      for (var x = 0; x < w; x++) {
        im.setPixelRgba(x, y, (x * 7) % 256, (y * 5) % 256, (x + y) % 256, 255);
      }
    }
    return im;
  }

  group('the decode is bounded', () {
    tearDown(() => debugOsCallAvatarFrame = null);

    test('avatars and server icons decode at their own size, drawn as before',
        () async {
      for (final size in [128, 512]) {
        final png = img.encodePng(pattern(size, size));
        final frames = <(int, int)>[];
        debugOsCallAvatarFrame = (w, h) => frames.add((w, h));
        final a = await renderOsCallAvatar(png);
        expect(frames, [(size, size)]);
        expect(a!.rgba, await fullSizeRender(png, kOsCallAvatarSide),
            reason: 'a $size icon draws exactly as before');
      }
    });

    test('a huge still decodes at four times the side, aspect and centre kept',
        () async {
      // Left and right thirds blue, the middle green, as the wide-image test.
      final big = img.Image(width: 2400, height: 1800)
        ..clear(img.ColorRgba8(0, 0, 255, 255));
      img.fillRect(big,
          x1: 300, y1: 0, x2: 2099, y2: 1799,
          color: img.ColorRgba8(0, 255, 0, 255));
      final frames = <(int, int)>[];
      debugOsCallAvatarFrame = (w, h) => frames.add((w, h));
      final a = await renderOsCallAvatar(img.encodePng(big));
      expect(frames, [(853, 640)]);
      _near(_px(a!, 5, 80), [0, 255, 0, 255]);
      _near(_px(a, 154, 80), [0, 255, 0, 255]);
    });

    test('the decode size keeps the aspect and never upscales', () {
      expect(osCallDecodeSize(512, 512, 160), isNull);
      expect(osCallDecodeSize(640, 9000, 160), isNull);
      expect(osCallDecodeSize(16000, 1, 160), isNull);
      expect(osCallDecodeSize(6000, 4000, 160), (960, 640));
      expect(osCallDecodeSize(4000, 16000, 160), (640, 2560));
      expect(osCallDecodeSize(7071, 7071, 160), (640, 640));
    });
  });

  test('the default side fits what native accepts', () {
    // OsCallRules.AVATAR_MAX_SIDE on Android.
    expect(kOsCallAvatarSide, inInclusiveRange(1, 256));
  });
}
