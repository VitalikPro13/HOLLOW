import 'dart:async';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

/// The WebRTC plugin's native side under a real voice room: what it still
/// holds open, and every media key it was handed.
class RoomPlugin {
  final _open = <String, String>{};
  final _gates = <String, Completer<void>>{};
  var _n = 0;

  final seen = <String>[];

  /// Steps that reached their gate.
  final held = <String>[];

  /// Every shared key set, in order, by its first byte.
  final keys = <int>[];

  /// The capture-muted flag as last told, and every track switched on or off, by id.
  bool? captureMuted;
  final enabled = <String, bool>{};

  /// Every audio route asked for: true is the loudspeaker, false the earpiece.
  final routes = <bool>[];

  /// Whether an open microphone sends: a track is on until it is switched off.
  bool get micLive => _open.entries
      .any((e) => e.value == 'mic' && (enabled['t${e.key}'] ?? true));

  List<String> get open => _open.values.toList();

  void reset() {
    _open.clear();
    _gates.clear();
    seen.clear();
    held.clear();
    keys.clear();
    enabled.clear();
    routes.clear();
    captureMuted = null;
  }

  /// The next [step] waits for the returned gate, later ones pass; "x 2" is
  /// the second x from here on.
  Completer<void> hold(String step) => _gates[step] = Completer<void>();

  void install() {
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    m.setMockMethodCallHandler(
        const MethodChannel('FlutterWebRTC.Event'), (_) async => null);
    m.setMockMethodCallHandler(
        const MethodChannel('FlutterWebRTC.Method'), _answer);
  }

  Future<Object?> _answer(MethodCall c) async {
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    final a = c.arguments is Map ? c.arguments as Map : const {};
    final video = c.method == 'getUserMedia' &&
        (a['constraints'] as Map)['video'] != false;
    final step = video ? 'getUserMedia video' : c.method;
    seen.add(step);
    final gate = _gates.remove(step);
    final second = _gates.remove('$step 2');
    if (second != null) _gates[step] = second;
    if (gate != null) {
      held.add(step);
      await gate.future;
    }
    switch (c.method) {
      case 'setCaptureMuted':
        captureMuted = a['muted'] as bool?;
      case 'mediaStreamTrackSetEnable':
        enabled['${a['trackId']}'] = a['enabled'] as bool;
      case 'enableSpeakerphone':
        routes.add(a['enable'] as bool);
      case 'getSources':
        return {'sources': <Object>[]};
      case 'getUserMedia':
        final id = 's${++_n}', kind = video ? 'video' : 'audio';
        _open[id] = video ? 'camera' : 'mic';
        final track = {'id': 't$id', 'label': 'x', 'kind': kind, 'enabled': true};
        return {
          'streamId': id,
          'videoTracks': [if (video) track],
          'audioTracks': [if (!video) track],
        };
      case 'createLocalMediaStream':
        final id = 's${++_n}';
        _open[id] = 'stream';
        return {'streamId': id};
      case 'streamDispose':
        _open.remove('${a['streamId']}');
      case 'createPeerConnection':
        final id = 'pc${++_n}';
        m.setMockMethodCallHandler(
            MethodChannel('FlutterWebRTC/peerConnectionEvent$id'),
            (_) async => null);
        _open[id] = 'pc';
        return {'peerConnectionId': id};
      case 'peerConnectionDispose':
        _open.remove('${a['peerConnectionId']}');
      case 'createVideoRenderer':
        final id = ++_n;
        m.setMockMethodCallHandler(
            MethodChannel('FlutterWebRTC/Texture$id'), (_) async => null);
        _open['r$id'] = 'renderer';
        return {'textureId': id};
      case 'videoRendererDispose':
        _open.remove('r${a['textureId']}');
      case 'frameCryptorFactoryCreateKeyProvider':
        final id = 'k${++_n}';
        _open[id] = 'keys';
        return {'keyProviderId': id};
      case 'frameCryptorFactoryCreateFrameCryptor':
        final id = 'c${++_n}';
        m.setMockMethodCallHandler(
            MethodChannel('FlutterWebRTC/frameCryptorEvent$id'),
            (_) async => null);
        return {'frameCryptorId': id};
      case 'frameCryptorSetKeyIndex' ||
            'frameCryptorSetEnabled' ||
            'removeTrack':
        return {'result': true};
      case 'keyProviderDispose':
        _open.remove('${a['keyProviderId']}');
      case 'keyProviderSetSharedKey':
        keys.add((a['key'] as Uint8List).first);
      case 'getCaptureLevel':
        return {
          'levelDb': -100.0,
          'voice': {
            'state': 'ready',
            'engine': 'dpdfnet',
            'fallback': 'none',
            'rc': 0,
            'frames': 500,
            'seen': 500,
          },
        };
      case 'setVoiceChain':
        return true;
      case 'createOffer' || 'createAnswer':
        return {
          'sdp': 'v=0\r\n',
          'type': c.method == 'createOffer' ? 'offer' : 'answer',
        };
      case 'addTrack':
        return {
          'senderId': 'x',
          'ownsTrack': true,
          'track': {'id': 't', 'label': '', 'kind': 'audio', 'enabled': true},
          'dtmfSender': <String, dynamic>{},
          'rtpParameters': {
            'transactionId': '',
            'rtcp': {'cname': '', 'reducedSize': false},
            'headerExtensions': [],
            'encodings': [],
            'codecs': [],
          },
        };
      case 'getSenders':
        return {'senders': []};
      case 'getReceivers':
        return {'receivers': []};
      case 'getTransceivers':
        return {'transceivers': []};
    }
    return null;
  }
}
