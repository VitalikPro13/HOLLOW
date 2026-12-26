import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';

void main() {
  group('share cap math', () {
    test('a reported capture size is used as is', () {
      expect(
        ScreenShareService.captureSizeFrom(
            {'width': 2560, 'height': 1440}, 1920, 1080),
        (2560, 1440),
      );
    });

    test('an unknown size on a landscape cap assumes 1920x1080', () {
      expect(ScreenShareService.captureSizeFrom({}, 1920, 1080), (1920, 1080));
      expect(ScreenShareService.captureSizeFrom({}, 1280, 720), (1920, 1080));
    });

    // The iPhone broadcast track reports no settings and phones share with a
    // portrait 1080x1920 cap: a landscape guess scaled every frame by 1.78.
    test('an unknown size on a portrait cap assumes a portrait capture', () {
      final (w, h) = ScreenShareService.captureSizeFrom({}, 1080, 1920);
      expect((w, h), (1080, 1920));
      expect(ScreenShareService.scaleDownFor(w, h, 1080, 1920), 1.0);
    });

    test('a portrait viewer cap below the guess still scales to fit it', () {
      final (w, h) = ScreenShareService.captureSizeFrom({}, 720, 1280);
      expect(ScreenShareService.scaleDownFor(w, h, 720, 1280), 1.5);
    });

    test('scale fits the capture inside the cap box', () {
      expect(ScreenShareService.scaleDownFor(540, 1170, 1080, 1920), 1.0);
      expect(ScreenShareService.scaleDownFor(3840, 2160, 1920, 1080), 2.0);
      expect(
          ScreenShareService.scaleDownFor(1344, 2992, 1080, 1920),
          closeTo(1.558, 0.001));
    });
  });

  group('bitrate cap', () {
    int cap(int w, int h, int fps) =>
        ScreenShareService.maxBitrateKbpsFor(w, h, fps);

    test('30 fps and below keep the size tier', () {
      expect(cap(1920, 1080, 30), 6000);
      expect(cap(1920, 1080, 15), 6000);
      expect(cap(1920, 1080, 5), 6000);
      expect(cap(1280, 720, 30), 3000);
    });

    test('60 fps gets half as much again, on every size', () {
      expect(cap(854, 480, 60), 2250);
      expect(cap(1280, 720, 60), 4500);
      expect(cap(1920, 1080, 60), 9000);
      expect(cap(1080, 1920, 60), 9000);
      expect(cap(2560, 1440, 60), 13500);
      expect(cap(3840, 2160, 60), 22500);
    });

    test('a rate above 60 gets no more than 60', () {
      expect(cap(1920, 1080, 120), 9000);
    });
  });

  // A phone's capture turns with the phone: its cap box fits the long side
  // whichever way it is held, so a game played sideways is not squeezed into
  // the portrait box (2400x1080 used to leave at 1080x486).
  group('a capture that rotates', () {
    test('fills the long side held sideways', () {
      expect(
          ScreenShareService.scaleDownFor(2400, 1080, 1080, 1920,
              anyOrientation: true),
          1.25);
    });

    test('keeps one scale through a rotation', () {
      expect(
          ScreenShareService.scaleDownFor(1080, 2400, 1080, 1920,
              anyOrientation: true),
          1.25);
    });

    test('never scales up', () {
      expect(
          ScreenShareService.scaleDownFor(1280, 590, 1080, 1920,
              anyOrientation: true),
          1.0);
    });

    test('a desktop capture keeps the box as given', () {
      expect(ScreenShareService.scaleDownFor(1080, 1920, 1920, 1080), 1.7777777777777777);
    });
  });

  group('share send stats line', () {
    StatsReport r(String type, Map<String, dynamic> v) =>
        StatsReport('$type-${v['rid'] ?? ''}', type, 0, v);

    test('names the source and every encoded layer', () {
      final line = ScreenShareService.shareSendStatsLine([
        r('media-source', {
          'kind': 'video',
          'width': 540,
          'height': 1170,
          'framesPerSecond': 29,
          'frames': 900,
        }),
        r('codec', {'mimeType': 'video/H264'}),
        r('outbound-rtp', {
          'kind': 'video',
          'codecId': 'codec-',
          'frameWidth': 540,
          'frameHeight': 1170,
          'framesPerSecond': 28,
          'framesEncoded': 870,
          'framesSent': 869,
          'qualityLimitationReason': 'none',
          'encoderImplementation': 'VideoToolbox',
          'totalEncodeTime': 4.35,
          'targetBitrate': 2500000,
        }),
      ]);
      expect(line, isNotNull);
      expect(line, contains('source 540x1170@29fps frames=900'));
      expect(line, contains('-:540x1170@28fps'));
      expect(line, contains('enc=VideoToolbox'));
      expect(line, contains('codec=video/H264'));
      expect(line, contains('limit=none'));
      expect(line, contains('encoded=870'));
      expect(line, contains('encMs=5.0'));
      expect(line, contains('target=2500kbps'));
    });

    test('no video outbound and no source = nothing to log', () {
      expect(
          ScreenShareService.shareSendStatsLine([
            r('outbound-rtp', {'kind': 'audio'}),
          ]),
          isNull);
    });
  });
}
