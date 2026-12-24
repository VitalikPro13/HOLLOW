import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter/services.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import '../../rust/api/network.dart' as network_api;
import '../perf_sentinel.dart';
import 'desktop_capture_support.dart';
import 'ice_privacy.dart';
import 'ice_route_probe.dart';
import 'screen_audio_capturer.dart';
import 'sdp_sections.dart';
import 'mac_sck_screen_audio_capturer.dart';
import 'mobile_screen_audio_capturer.dart';
import 'macos_version.dart';
import 'remote_audio_guard.dart';
import 'setup_failure_grace.dart';
import 'share_audio_level.dart';
import 'share_blind_leg.dart';
import 'share_frame_rate.dart';
import 'share_recv_stats.dart';
import 'share_sound.dart';
import 'silent_leg.dart';

/// Method channel exposed by the forked `flutter_webrtc` for the macOS-only
/// system audio Process Tap (see `MacScreenShareAudioTap.m`).
const MethodChannel _kFlutterWebRTCChannel = MethodChannel('FlutterWebRTC.Method');

/// Log to hollow_debug.log (visible in release builds).
void _log(String msg) {
  network_api.logFromDart(message: msg);
}

/// What the shared content mostly is, which drives encoder tuning.
///
/// [text] (code, documents, UI) drops FRAMES under pressure and keeps
/// resolution, since blocky text is the visible failure mode; it prefers
/// AV1/VP9 and defaults to 15 fps. [motion] (gameplay, video) keeps
/// FRAMERATE instead, prefers VP9 and defaults to 60 fps.
enum ScreenContentProfile { text, motion }

/// A leg's build lost to a [ScreenShareService.close] that ran while it waited
/// on the native side; whatever it had made is closed again.
class ShareLegClosed implements Exception {
  const ShareLegClosed();

  @override
  String toString() => 'ShareLegClosed: the leg was closed while it was built';
}

/// Manages a dedicated RTCPeerConnection for ONE direction of screen sharing.
///
/// One instance per direction, because reusing the voice call's PC produces
/// transceiver conflicts. Outgoing: [createOffer] then [handleAnswer].
/// Incoming: [handleOffer], and the renderer appears via [remoteRenderer].
class ScreenShareService {
  final String localPeerId;
  final Map<String, dynamic> iceServers;

  /// True when this PC is a media-forwarder leg. Labels the ICE-route log:
  /// route probing cannot tell a forwarder hop from a direct pair, and on an
  /// Always-relay client the old label even read "TURN (relayed)".
  final bool forwarderLeg;

  /// Whether this leg was built relay-only (HOL-SEC-237).
  bool get relayOnly => isRelayOnlyConfig(iceServers);

  RTCPeerConnection? _pc;
  MediaStream? _screenStream; // Local screen capture (outgoing only)
  // Whether THIS service owns _screenStream and must dispose it on close().
  // False for createOfferFromStream, where one capture is SHARED across many
  // per-peer services: disposing it here kills every other peer's share and
  // double-frees it, the `corrupted size vs prev_size` abort on share stop.
  bool _ownsScreenStream = true;
  // Whether _remoteStream was SYNTHESIZED by us. We may dispose only those;
  // libwebrtc owns the event-provided streams.
  bool _remoteStreamIsSynthetic = false;
  RTCVideoRenderer? _localRenderer; // Self-preview of outgoing screen
  RTCVideoRenderer? _remoteRenderer; // Renderer for incoming screen
  MediaStream? _remoteStream;
  Timer? _screenTrackPoller;

  final List<RTCIceCandidate> _pendingCandidates = [];
  bool _remoteDescriptionSet = false;

  void Function(RTCIceCandidate candidate)? onIceCandidate;
  void Function()? onConnected;
  void Function()? onDisconnected;

  /// The pair this leg carries media on, when it changes; null while the
  /// transport is down. A forwarder leg's pair is only the hop to the
  /// forwarder; the caller names the route.
  void Function(IceRoute? route)? onRoute;
  String? _publishedRoute;
  void Function()? onRemoteTrackReady;
  void Function()? onScreenShareEnded; // Track ended (window closed)

  /// An incoming leg is connected and fed yet shows nothing ([ShareBlindLeg]);
  /// once per peer connection, with the reason. The PC stays open: the owner
  /// asks for the share again (#202).
  void Function(String why)? onBlind;

  /// An outgoing leg asked for more than a phone's software encoder can do is
  /// encoded by one ([SoftwareEncoderWatch]); once per peer connection, with
  /// its name. The leg stays as it is: the owner lowers the whole share.
  void Function(String encoder)? onSoftwareEncoder;

  /// The sound of the share we watch arrived on this leg, on [receiver]: it
  /// plays once a decryptor sits on it.
  void Function(RTCRtpReceiver receiver)? onSound;

  /// The sound this leg opened still has no decryptor.
  void Function()? onSoundUnopened;

  /// This leg offered the share's sound and its viewer's answer leaves it off.
  void Function()? onSoundRefused;

  /// Keeps the sound of the share we watch silent until it is ours to play.
  RemoteAudioGuard? _soundGuard;

  /// The audio section this leg offered with our share's sound, or opened for
  /// the sound of the share we watch.
  String? _soundMid;

  /// Whether this outgoing leg brings its viewer our share's sound, from the
  /// start of its build: what the viewer got over the data channel until then
  /// would play on under the track. False once the answer left the section off,
  /// for that viewer is served over the data channel.
  bool get carriesSound => _carriesSound;
  bool _carriesSound = false;

  /// Whether this incoming leg opened its share's sound: what comes over the
  /// data channel is the same sound a second time.
  bool get hearsSound => _soundMid != null && _soundGuard != null;

  /// The received sound with the level it plays at now, for the Windows voice
  /// redirect; empty while none arrived.
  Future<List<({RTCRtpReceiver receiver, double volume})>> heardSound() async {
    final guard = _soundGuard;
    if (guard == null) return const [];
    return [
      for (final r in await guard.voices())
        (receiver: r, volume: guard.volumeNow(r)),
    ];
  }

  /// How long a `failed` before this link's first connect is held, waiting
  /// for a late candidate, before it counts as a setup failure.
  @visibleForTesting
  set setupFailureGrace(Duration grace) => _setupFailure.grace = grace;

  late final SetupFailureGrace _setupFailure = SetupFailureGrace(onExpired: () {
    _log('[HOLLOW-SCREEN] Still failed after the setup grace — dropping the leg');
    _stopLivenessWatchdog();
    _failed = true;
    onDisconnected?.call();
  });

  /// Whether the current peer connection has reached `connected` once.
  bool _everConnected = false;

  /// Whether the transport itself gave up, so only a new leg can help. An
  /// [onDisconnected] without it is the liveness watchdog's suspicion, and that
  /// leg can still come back by itself.
  bool get failed => _failed;
  bool _failed = false;

  RTCVideoRenderer? get remoteRenderer => _remoteRenderer;
  RTCVideoRenderer? get localRenderer => _localRenderer;
  RTCPeerConnection? get pc => _pc;
  bool get isActive => _pc != null;

  /// True once the macOS system-audio tap is active, so we stop it once.
  bool _macSystemAudioActive = false;

  /// Preferred audio output device, set by CallNotifier before handleOffer.
  String? preferredAudioOutputDeviceId;

  /// Content profile of the current outgoing share, set by both offer paths.
  ScreenContentProfile _contentProfile = ScreenContentProfile.motion;

  /// Last requested resolution/fps cap for the OUTGOING share; null on an
  /// incoming-only PC.
  int? _capWidth;
  int? _capHeight;
  int? _capFps;

  /// Rate ceiling set by [limitFps], for the rest of this leg's life.
  int? _fpsLimit;
  int _limited(int fps) {
    final limit = _fpsLimit;
    return limit != null && limit < fps ? limit : fps;
  }

  /// This outgoing PC carries a 2-layer simulcast (forwarder ingest legs
  /// only). A cap change must keep BOTH layers consistent.
  bool _simulcast = false;

  /// Whether the low layer (rid q) should encode: the branch has a viewer
  /// riding it. While q encodes, libwebrtc fills it first and pauses the full
  /// layer on a small estimate dip; off, the full layer is the first active
  /// layer and keeps its floor, so a dip costs bitrate, never a layer switch.
  bool _lowLayerWanted = true;

  ScreenAudioCapturer? _screenAudioCapturer;
  MacSckScreenAudioCapturer? _macSckAudioCapturer;
  MobileScreenAudioCapturer? _mobileAudioCapturer;

  /// Bumped by every audio start and stop: a start that resumes to a newer
  /// number stops what it opened, so a stop or close during a start never
  /// leaves a capture running that no field holds.
  int _audioGen = 0;

  /// Test seam: stands in for this leg's platform share-audio capture.
  @visibleForTesting
  ShareAudioCaptureStarter? debugAudioStarter;
  ShareAudioCapture? _debugAudio;

  /// Test seams: stand in for the native peer connection and self-preview a
  /// leg builds from a shared capture.
  @visibleForTesting
  Future<RTCPeerConnection> Function(Map<String, dynamic> config)?
      debugPeerConnectionFactory;
  @visibleForTesting
  RTCVideoRenderer Function()? debugRendererFactory;

  ScreenShareService({
    required this.localPeerId,
    required this.iceServers,
    this.forwarderLeg = false,
  });

  /// Effective per-viewer resolution cap: the share's cap clamped to what
  /// THIS viewer's display can show. Compared on orientation-normalized
  /// long/short edges so a portrait phone is not over-restricted watching a
  /// landscape share, then mapped back into the share cap's orientation. A
  /// 0x0 viewer size means unknown and leaves the share cap untouched.
  ///
  /// There is deliberately NO per-viewer "Source quality" opt-out: the clamp
  /// is keyed to the viewer's largest MONITOR, so it already delivers every
  /// pixel they can display, and on a shared forwarder branch there is no
  /// per-viewer encoder for an opt-out to apply to.
  static (int, int) effectiveViewerCap(
    int shareMaxWidth,
    int shareMaxHeight,
    int viewerWidth,
    int viewerHeight,
  ) {
    if (viewerWidth <= 0 || viewerHeight <= 0) {
      return (shareMaxWidth, shareMaxHeight);
    }
    final shareLong =
        shareMaxWidth > shareMaxHeight ? shareMaxWidth : shareMaxHeight;
    final shareShort =
        shareMaxWidth > shareMaxHeight ? shareMaxHeight : shareMaxWidth;
    final viewerLong = viewerWidth > viewerHeight ? viewerWidth : viewerHeight;
    final viewerShort = viewerWidth > viewerHeight ? viewerHeight : viewerWidth;
    final effLong = shareLong < viewerLong ? shareLong : viewerLong;
    final effShort = shareShort < viewerShort ? shareShort : viewerShort;
    return shareMaxWidth >= shareMaxHeight
        ? (effLong, effShort)
        : (effShort, effLong);
  }

  /// Simulcast layer choice for ONE viewer on a forwarder branch: true = the
  /// low layer (rid `q`, downscaled 2x per axis), false = the full layer `f`.
  ///
  /// [viewerCapWidth]/[viewerCapHeight] is that viewer's ALREADY-EFFECTIVE
  /// cap; the caller owns that math so this stays the single half-cap
  /// comparison the field verified.
  static bool viewerWantsLowLayer(
    int fullWidth,
    int fullHeight,
    int viewerCapWidth,
    int viewerCapHeight,
  ) {
    if (viewerCapWidth <= 0 || viewerCapHeight <= 0) return false;
    final vLong =
        viewerCapWidth > viewerCapHeight ? viewerCapWidth : viewerCapHeight;
    final fLong = fullWidth > fullHeight ? fullWidth : fullHeight;
    return vLong * 2 <= fLong;
  }

  /// Live-updates the outgoing resolution cap on a negotiated sender, for a
  /// viewer whose display or wishes changed. Writes _capWidth/_capHeight
  /// FIRST so post-connect enforcement re-applies THIS cap rather than
  /// reverting it.
  ///
  /// False when the sender REJECTED the change: the caller must then tear
  /// this service down and renegotiate with the new cap in the init
  /// encodings. True when nothing changed or the update was accepted.
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async {
    if (_capFps == null) return false; // Incoming-only PC / no cap requested.
    if (_capWidth == maxWidth && _capHeight == maxHeight) return true;
    _capWidth = maxWidth;
    _capHeight = maxHeight;
    final screenPc = _pc;
    if (screenPc == null) return false;
    _log('[HOLLOW-SCREEN] Viewer-driven cap update -> ${maxWidth}x$maxHeight');
    final ok = await _reapplyResolutionCap(screenPc);
    if (!ok) {
      _log('[HOLLOW-SCREEN] Live cap update rejected — renegotiation needed');
    }
    return ok;
  }

  /// Lowers this leg to [fps] for good, with that rate's bitrate cap; a build
  /// or a cap change still running takes the limit too. False when a live
  /// sender refused it.
  Future<bool> limitFps(int fps) async {
    _fpsLimit = fps;
    final pc = _pc;
    if (pc == null || _capFps == null) return true;
    return _reapplyResolutionCap(pc);
  }

  /// Waits for ICE gathering and returns the full local SDP.
  ///
  /// Forwarder legs exchange COMPLETE SDPs: the forwarder sits on a fixed
  /// public host candidate and has no trickle lane. Falls back to whatever
  /// has gathered when [timeout] lapses. A leg whose SDP leaves with zero
  /// candidates can never connect and ICE then fails SILENTLY, with no state
  /// transitions at all, so the candidate count is logged here deliberately.
  Future<String?> gatheredLocalSdp(
      {Duration timeout = const Duration(seconds: 10)}) async {
    final pc = _pc;
    if (pc == null) return null;
    final deadline = DateTime.now().add(timeout);
    String? sdp;
    // Wait for CANDIDATES, not for gatheringState == complete: this fork
    // routinely sits in `gathering` indefinitely with candidates already in
    // the local description, which turned every forwarder leg into a flat
    // 10-second stall. The settle poll picks up the srflx behind the host.
    var polls = 0;
    while (DateTime.now().isBefore(deadline)) {
      sdp = (await pc.getLocalDescription())?.sdp;
      final have = sdp != null && sdp.contains('a=candidate:');
      if (have && polls >= 1) break;
      if (pc.iceGatheringState ==
          RTCIceGatheringState.RTCIceGatheringStateComplete) {
        break;
      }
      polls = have ? polls + 1 : 0;
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    sdp = (await pc.getLocalDescription())?.sdp;
    final candidates =
        sdp == null ? 0 : RegExp('a=candidate:').allMatches(sdp).length;
    _log('[HOLLOW-SCREEN] Gathered local SDP: $candidates candidate(s), '
        'gathering=${pc.iceGatheringState}');
    if (candidates == 0) {
      _log('[HOLLOW-SCREEN] WARNING: no ICE candidates gathered — this leg '
          'cannot connect');
    }
    return sdp;
  }

  /// Applies resolution, framerate and bitrate caps on the video sender's
  /// encoding. The desktop capturer can still deliver native-resolution
  /// frames despite the getDisplayMedia constraints, so this is layer two.
  ///
  /// [captureWidth]/[captureHeight] override track.getSettings() when the
  /// caller knows better: getSettings is absent for desktop captures on some
  /// platforms and the 1920x1080 fallback computes a wrong scale. Returns
  /// whether the sender ACCEPTED setParameters; a caller that needs the cap
  /// to actually change must renegotiate on false.
  Future<bool> _applyResolutionCap(
      int maxWidth, int maxHeight, int fps, ScreenContentProfile profile,
      {int? captureWidth, int? captureHeight}) async {
    _capWidth = maxWidth;
    _capHeight = maxHeight;
    _capFps = _limited(fps);
    if (_pc == null) return false;
    var applied = false;
    final senders = await _pc!.getSenders();
    for (final sender in senders) {
      if (sender.track?.kind == 'video') {
        final params = sender.parameters;
        if (params.encodings == null || params.encodings!.isEmpty) {
          params.encodings = [RTCRtpEncoding()];
        }

        // Text must stay SHARP: under pressure drop frames, never
        // resolution (maintain-resolution is the W3C mapping for
        // detail/text screen content). Motion is the opposite, since a
        // slideshow hurts more than transient blur.
        params.degradationPreference = profile == ScreenContentProfile.text
            ? RTCDegradationPreference.MAINTAIN_RESOLUTION
            : RTCDegradationPreference.MAINTAIN_FRAMERATE;

        final (capW, capH) = (captureWidth != null &&
                captureHeight != null &&
                captureWidth > 0 &&
                captureHeight > 0)
            ? (captureWidth, captureHeight)
            : _captureSizeOf(sender.track!, maxWidth, maxHeight);
        for (final encoding in params.encodings!) {
          // Simulcast ingest legs: the 'q' layer tracks the cap at half per
          // axis; everything else (incl. the 'f' layer) gets the full cap.
          final low = _simulcast && encoding.rid == 'q';
          final tw = low && maxWidth ~/ 2 >= 2 ? maxWidth ~/ 2 : maxWidth;
          final th = low && maxHeight ~/ 2 >= 2 ? maxHeight ~/ 2 : maxHeight;
          _configureVideoEncoding(encoding, capW, capH, tw, th, fps,
              lowLayer: low);
          if (low) encoding.active = _lowLayerActive;
        }
        final ok = await sender.setParameters(params);
        _log('[HOLLOW-SCREEN] setParameters(cap ${maxWidth}x$maxHeight'
            '@${_capFps}fps) -> ${ok ? 'accepted' : 'REJECTED by libwebrtc'}');
        applied = ok;
        break;
      }
    }
    return applied;
  }

  /// Capture dimensions from track.getSettings(), defaulting to 1920x1080
  /// when the platform reports nothing. Logged loudly, because a wrong
  /// assumption here computes a wrong scale factor.
  (int, int) _captureSizeOf(
      MediaStreamTrack track, int capWidth, int capHeight) {
    Map<dynamic, dynamic> settings = const {};
    try {
      settings = track.getSettings();
    } catch (_) {}
    final size = captureSizeFrom(settings, capWidth, capHeight);
    final w = settings['width'], h = settings['height'];
    if (w is! int || h is! int || w <= 0 || h <= 0) {
      _log('[HOLLOW-SCREEN] track.getSettings() has no capture size '
          '($settings) — assuming ${size.$1}x${size.$2}');
    }
    return size;
  }

  /// The capture size the cap math works from: the track's reported size,
  /// else an assumed 1920x1080 turned to the cap's orientation.
  ///
  /// Phones share with a portrait cap and the iPhone broadcast track reports
  /// no size, so a landscape guess scaled iPhone shares by 1.78, for good
  /// when the post-connect re-apply came before the broadcast's first frame.
  @visibleForTesting
  static (int, int) captureSizeFrom(
      Map<dynamic, dynamic> settings, int capWidth, int capHeight) {
    final w = settings['width'], h = settings['height'];
    if (w is int && h is int && w > 0 && h > 0) return (w, h);
    return capHeight > capWidth ? (1080, 1920) : (1920, 1080);
  }

  /// `scaleResolutionDownBy` that fits a capture inside the cap box.
  ///
  /// [anyOrientation] fits long side to long side: a phone's capture turns
  /// with the phone, and the scale then stays right through a rotation.
  @visibleForTesting
  static double scaleDownFor(
      int captureWidth, int captureHeight, int maxWidth, int maxHeight,
      {bool anyOrientation = false}) {
    if (anyOrientation) {
      final (cl, cs) = captureWidth >= captureHeight
          ? (captureWidth, captureHeight)
          : (captureHeight, captureWidth);
      final (ml, ms) =
          maxWidth >= maxHeight ? (maxWidth, maxHeight) : (maxHeight, maxWidth);
      return scaleDownFor(cl, cs, ml, ms);
    }
    if (captureWidth <= maxWidth && captureHeight <= maxHeight) return 1.0;
    final scaleW = captureWidth / maxWidth;
    final scaleH = captureHeight / maxHeight;
    return scaleW > scaleH ? scaleW : scaleH;
  }

  /// Test seam for [_captureRotates].
  @visibleForTesting
  static bool? debugCaptureRotates;

  /// A phone shares its own screen, which turns with the phone.
  static bool get _captureRotates =>
      debugCaptureRotates ?? (Platform.isAndroid || Platform.isIOS);

  /// Builds the send encoding handed to addTransceiver. Encodings supplied
  /// at transceiver-init time are the path libwebrtc reliably folds into the
  /// sender across offer/answer; a pre-negotiation setParameters is NOT,
  /// which is how the receiver ended up with native resolution. [rid] tags a
  /// simulcast layer.
  RTCRtpEncoding _buildScreenSendEncoding(
      MediaStreamTrack track, int maxWidth, int maxHeight, int fps,
      {String? rid}) {
    final encoding = RTCRtpEncoding()
      // Dart defaults this to 1, which would pin the encoder to a single
      // temporal layer; null lets libwebrtc pick per-codec.
      ..numTemporalLayers = null
      ..rid = rid;
    final (capW, capH) = _captureSizeOf(track, maxWidth, maxHeight);
    _configureVideoEncoding(encoding, capW, capH, maxWidth, maxHeight, fps,
        lowLayer: rid == 'q');
    return encoding;
  }

  /// The two simulcast layers for a forwarder ingest leg, LOW FIRST:
  /// libwebrtc's rate allocator protects encodings[0] under congestion, and
  /// the small layer is the one every branch viewer must keep receiving. Rid
  /// names are the forwarder contract: 'f' = the branch cap, 'q' = half.
  List<RTCRtpEncoding> _buildSimulcastSendEncodings(
      MediaStreamTrack track, int maxWidth, int maxHeight, int fps) {
    final qW = maxWidth ~/ 2, qH = maxHeight ~/ 2;
    return [
      _buildScreenSendEncoding(
          track, qW < 2 ? maxWidth : qW, qH < 2 ? maxHeight : qH, fps,
          rid: 'q'),
      _buildScreenSendEncoding(track, maxWidth, maxHeight, fps, rid: 'f'),
    ];
  }

  /// Configures one encoding: downscale to the cap, pin the framerate, set
  /// the bitrate tier for the target size and rate.
  ///
  /// [lowLayer] keeps the 30 fps tier at any rate: libwebrtc fills a simulcast
  /// leg's low layer first, so a dearer one pauses the full layer sooner.
  void _configureVideoEncoding(
    RTCRtpEncoding encoding,
    int captureWidth,
    int captureHeight,
    int maxWidth,
    int maxHeight,
    int askedFps, {
    required bool lowLayer,
  }) {
    final fps = _limited(askedFps);
    final scale =
        scaleDownFor(captureWidth, captureHeight, maxWidth, maxHeight,
            anyOrientation: _captureRotates);
    encoding.scaleResolutionDownBy = scale;
    if (scale != 1.0) {
      _log('[HOLLOW-SCREEN] Set scaleResolutionDownBy=$scale '
          '(${captureWidth}x$captureHeight -> ${maxWidth}x$maxHeight)');
    }

    encoding.maxFramerate = fps;

    final maxBitrateKbps =
        maxBitrateKbpsFor(maxWidth, maxHeight, lowLayer ? 30 : fps);
    encoding.maxBitrate = maxBitrateKbps * 1000; // bps
    // Floor the allocation too: after congestion the bandwidth estimator
    // ramps back slowly, and with no floor the encoder sits at a starvation
    // bitrate long after the link recovers, text turning to QP mush.
    final minBitrateKbps = _minBitrateKbpsFor(maxWidth, maxHeight);
    encoding.minBitrate = minBitrateKbps * 1000; // bps
    _log('[HOLLOW-SCREEN] Set bitrate=$minBitrateKbps-${maxBitrateKbps}kbps '
        'maxFramerate=${fps}fps for ${maxWidth}x$maxHeight');
  }

  /// Bitrate tiers, higher than camera because screen content has sharp
  /// edges and text that compress poorly. The tiers are for 30 fps; 60 gets
  /// half as much again, since neighbouring frames share most of their bits.
  @visibleForTesting
  static int maxBitrateKbpsFor(int maxWidth, int maxHeight, int fps) {
    final base = _maxBitrateKbpsAt30(maxWidth, maxHeight);
    return base + base * (fps.clamp(30, 60) - 30) ~/ 60;
  }

  static int _maxBitrateKbpsAt30(int maxWidth, int maxHeight) {
    final pixels = maxWidth * maxHeight;
    if (pixels <= 640 * 360) {
      return 800;
    } else if (pixels <= 854 * 480) {
      return 1500;
    } else if (pixels <= 1280 * 720) {
      return 3000;
    } else if (pixels <= 1920 * 1080) {
      return 6000;
    } else if (pixels <= 2560 * 1440) {
      return 9000;
    } else {
      return 15000;
    }
  }

  /// Minimum bitrate floor per tier: high enough that a stale low bandwidth
  /// estimate cannot starve the encoder into blockiness, low enough not to
  /// overrun a genuinely narrow (TURN-relayed) link.
  int _minBitrateKbpsFor(int maxWidth, int maxHeight) {
    final pixels = maxWidth * maxHeight;
    if (pixels <= 640 * 360) {
      return 300;
    } else if (pixels <= 854 * 480) {
      return 500;
    } else if (pixels <= 1280 * 720) {
      return 800;
    } else if (pixels <= 1920 * 1080) {
      return 1500;
    } else if (pixels <= 2560 * 1440) {
      return 2000;
    } else {
      return 2500;
    }
  }

  // Outgoing: we share our screen to the remote peer.

  /// Captures the screen, builds a fresh PC, and returns the SDP offer.
  Future<String> createOffer(
    String sourceId,
    int width,
    int height,
    int fps, {
    bool shareAudio = false,
    ScreenContentProfile profile = ScreenContentProfile.motion,
  }) async {
    _log('[HOLLOW-SCREEN] Creating offer: source=$sourceId '
        '${width}x$height @ ${fps}fps audio=$shareAudio '
        'profile=${profile.name}');
    _contentProfile = profile;

    // Idempotent: tear down any prior PC and stream first, so a re-share on
    // the same instance cannot strand the old PeerConnection's thread-set.
    if (_pc != null || _screenStream != null || _localRenderer != null) {
      await close();
    }

    await _requestMacCapturePermissionIfNeeded();

    // Source enumeration is desktop-only; mobile captures THE screen. A
    // Wayland portal-first share MUST NOT re-enumerate: the native side
    // resolves the sentinel id, and enumerating pops an extra portal dialog.
    if (!Platform.isAndroid &&
        !Platform.isIOS &&
        !DesktopCaptureSupport.isPortalSourceId(sourceId)) {
      await desktopCapturer.getSources(
          types: DesktopCaptureSupport.sourceTypes);
    }

    await _captureScreenStream(sourceId, width, height, fps);

    final videoTracks = _screenStream!.getVideoTracks();
    if (videoTracks.isEmpty) {
      _log('[HOLLOW-SCREEN] getDisplayMedia returned no video tracks — aborting');
      await _screenStream!.dispose();
      _screenStream = null;
      throw StateError('Screen capture returned no video tracks');
    }
    final screenTrack = videoTracks.first;
    _log('[HOLLOW-SCREEN] Got screen track: ${screenTrack.id}');

    _localRenderer = RTCVideoRenderer();
    await _localRenderer!.initialize();
    _localRenderer!.srcObject = _screenStream;

    _pc = await _newPeerConnection();
    _setupCallbacks();

    // The cap rides the transceiver INIT encodings: the only pre-negotiation
    // channel libwebrtc reliably folds into the sender at offer/answer.
    await _pc!.addTransceiver(
      track: screenTrack,
      init: RTCRtpTransceiverInit(
        direction: TransceiverDirection.SendRecv,
        streams: [_screenStream!],
        sendEncodings: [
          _buildScreenSendEncoding(screenTrack, width, height, fps),
        ],
      ),
    );
    _log('[HOLLOW-SCREEN] Added screen video transceiver '
        '(init cap ${width}x$height@${fps}fps)');

    await _applyContentHint(screenTrack);
    await _applyScreenCodecPreference(screenTrack, profile);

    // Second layer: setParameters also carries degradationPreference, which
    // transceiver init cannot. Re-applied post-connect either way.
    await _applyResolutionCap(width, height, fps, profile);

    final offer = await SilentLeg.share.createOffer(_pc!);
    await _pc!.setLocalDescription(offer);

    _log('[HOLLOW-SCREEN] Offer created, SDP length=${offer.sdp?.length}');

    // Poll for track ending (onEnded not wired on native desktop).
    _startTrackPoller();

    return sdpForLeg(offer.sdp!, iceServers);
  }

  /// macOS and Android need explicit screen-capture permission before any
  /// source enumeration. On macOS the first attempt always returns false,
  /// the user grants in System Settings, and the next launch reads granted.
  /// Web, Windows and Linux just return true.
  Future<void> _requestMacCapturePermissionIfNeeded() async {
    if (!Platform.isMacOS) return;
    try {
      final granted = await Helper.requestCapturePermission();
      _log('[HOLLOW-SCREEN] macOS screen recording permission: $granted');
      // Debug builds are ad-hoc signed and every rebuild gets a fresh
      // signature, so TCC reports granted=false until the user re-grants.
      // Try the capture anyway: ScreenCaptureKit surfaces its own error.
    } catch (e) {
      _log('[HOLLOW-SCREEN] permission probe failed: $e');
    }
  }

  /// Platform-branched getDisplayMedia into [_screenStream].
  Future<void> _captureScreenStream(
    String sourceId,
    int width,
    int height,
    int fps,
  ) async {
    if (Platform.isAndroid) {
      // The Android plugin ignores constraints (MediaProjection captures at
      // native size); the encoder cap below does the downscaling.
      _screenStream = await navigator.mediaDevices.getDisplayMedia({
        'video': true,
        'audio': false,
      });
    } else if (Platform.isIOS) {
      // 'broadcast' selects the ReplayKit Broadcast Upload Extension: whole
      // screen plus app audio, and it keeps running when Hollow is
      // backgrounded. It auto-presents RPSystemBroadcastPickerView.
      _screenStream = await navigator.mediaDevices.getDisplayMedia({
        'video': {'deviceId': 'broadcast'},
        'audio': false,
      });
    } else {
      final capture = DesktopCaptureSupport.captureOptions();
      _screenStream = await navigator.mediaDevices.getDisplayMedia({
        'video': {
          'deviceId': {'exact': sourceId},
          'hollowCapture': ?capture,
          'mandatory': {
            'frameRate': fps.toDouble(),
            'width': width,
            'height': height,
          },
        },
        // A share's sound never comes from the capture (ShareCapture.open).
        'audio': false,
      });
      // The portal grant now exists, so the next share this run can offer
      // "same as last time" without a prompt.
      if (DesktopCaptureSupport.isPortalSourceId(sourceId)) {
        DesktopCaptureSupport.portalGrantLikely = true;
      }
    }
  }

  /// Pushes the content profile down as a W3C contentHint. The hint rides
  /// our patched libwebrtc on Windows and Linux; darwin and Android capture
  /// sources already carry the screencast flag natively.
  ///
  /// text sets 'detail'; motion sets '' and defers to the source's
  /// is_screencast. We deliberately never send 'motion': it would force the
  /// CAMERA pipeline (denoising, QP quality scaler) back on.
  Future<void> _applyContentHint(MediaStreamTrack screenTrack) async {
    if (!Platform.isWindows && !Platform.isLinux) return;
    final hint = _contentProfile == ScreenContentProfile.text ? 'detail' : '';
    try {
      await Helper.setVideoContentHint(screenTrack, hint);
      _log('[HOLLOW-SCREEN] contentHint="$hint" applied '
          '(profile=${_contentProfile.name})');
    } catch (e) {
      _log('[HOLLOW-SCREEN] contentHint set failed (ignored): $e');
    }
  }

  /// Orders codec preferences for a DESKTOP screen-share sender; mobile
  /// hardware encoder support varies, so its defaults are left alone.
  ///
  /// macOS puts VP8 first because Apple's H.264 hardware encoder can emit a
  /// profile that Windows libwebrtc's software decoder renders as pure black
  /// with no error. Windows and Linux put VP9 first (about twice VP8's
  /// quality-per-bit on screen content), and AV1 leads for TEXT, which has
  /// real screen-content tools. Receivers without them fall back through SDP.
  Future<void> _applyScreenCodecPreference(
      MediaStreamTrack screenTrack, ScreenContentProfile profile,
      {bool vp8Only = false}) async {
    if (Platform.isAndroid || Platform.isIOS) return;
    try {
      final caps = await getRtpSenderCapabilities('video');
      final codecs = caps.codecs ?? [];
      if (codecs.isEmpty) return;

      int rank(RTCRtpCodecCapability c) {
        final mime = c.mimeType.toLowerCase();
        // Simulcast ingest legs are VP8-only: the forwarder's layer-switch
        // descriptor rewrite is VP8-only, and VP8 is what the lane is
        // field-proven on.
        if (vp8Only) return mime == 'video/vp8' ? 0 : 1;
        if (Platform.isMacOS) {
          if (mime == 'video/vp8') return 0;
          if (mime == 'video/vp9') return 1;
          return 2;
        }
        if (profile == ScreenContentProfile.text && mime == 'video/av1') {
          return 0;
        }
        if (mime == 'video/vp9') return 1;
        if (mime == 'video/vp8') return 2;
        return 3;
      }

      // List.sort is not stable in Dart, and rtx/red/ulpfec entries must
      // keep their relative order.
      final buckets = <int, List<RTCRtpCodecCapability>>{};
      for (final c in codecs) {
        buckets.putIfAbsent(rank(c), () => []).add(c);
      }
      final ordered = [
        for (final k in buckets.keys.toList()..sort()) ...buckets[k]!,
      ];

      final transceivers = await _pc!.getTransceivers();
      for (final t in transceivers) {
        if (t.sender.track?.id == screenTrack.id) {
          await t.setCodecPreferences(ordered);
          _log('[HOLLOW-SCREEN] Codec preference: '
              '${ordered.take(3).map((c) => c.mimeType).join(' > ')} '
              '(profile=${profile.name})');
          break;
        }
      }
    } catch (e) {
      _log('[HOLLOW-SCREEN] codec preference set failed: $e');
    }
  }

  /// Creates an offer from a pre-captured screen stream, for voice channels
  /// where one capture is shared across many peer connections. The caller
  /// manages the track poller.
  ///
  /// [simulcast] encodes TWO rid layers, 'q' first so congestion protects
  /// it, letting the forwarder engine pick per-viewer layers by packet
  /// selection. Simulcast legs are constrained to VP8.
  ///
  /// [sound] is our share's sound track, for a viewer that takes it. It enters a
  /// leg only here: an audio track in [stream] is never offered.
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
    MediaStreamTrack? sound,
  }) async {
    _log('[HOLLOW-SCREEN] Creating offer from shared stream '
        '(profile=${profile.name}${simulcast ? ', simulcast f+q' : ''}'
        '${sound != null ? ', with sound' : ''})');
    _contentProfile = profile;
    _simulcast = simulcast;

    // Idempotent: tear an existing PC down before building a new one, or its
    // libwebrtc thread-set leaks on a re-fired offer.
    if (_pc != null || _localRenderer != null || _remoteRenderer != null) {
      await close();
    }

    _carriesSound = sound != null;
    // The caller owns this shared capture stream; do NOT dispose it here.
    _ownsScreenStream = false;
    _screenStream = stream;

    // A close() while this waits on the native side wins: whatever the build
    // made after it would hold the capture's track with nothing to close it.
    final epoch = _closeEpoch;
    void ensureOpen() {
      if (epoch != _closeEpoch) throw const ShareLegClosed();
    }

    RTCVideoRenderer? renderer;
    RTCPeerConnection? pc;
    var published = false;
    try {
      final screenTrack = stream.getVideoTracks().first;
      _log('[HOLLOW-SCREEN] Using shared screen track: ${screenTrack.id}');

      renderer = debugRendererFactory?.call() ?? RTCVideoRenderer();
      _localRenderer = renderer;
      await renderer.initialize();
      ensureOpen();
      renderer.srcObject = stream;

      pc = await _newPeerConnection();
      ensureOpen();
      _pc = pc;
      published = true;
      _setupCallbacks();

      // The cap rides the transceiver init encodings (see createOffer).
      await pc.addTransceiver(
        track: screenTrack,
        init: RTCRtpTransceiverInit(
          direction: TransceiverDirection.SendRecv,
          streams: [stream],
          sendEncodings: simulcast
              ? _buildSimulcastSendEncodings(
                  screenTrack, maxWidth, maxHeight, fps)
              : [
                  _buildScreenSendEncoding(
                      screenTrack, maxWidth, maxHeight, fps),
                ],
        ),
      );
      ensureOpen();
      _log('[HOLLOW-SCREEN] Added screen video transceiver '
          '(init cap ${maxWidth}x$maxHeight@${fps}fps'
          '${simulcast ? ' + q layer' : ''})');

      await _applyContentHint(screenTrack);
      await _applyScreenCodecPreference(screenTrack, profile,
          vp8Only: simulcast);

      // Second layer: setParameters, degradationPreference and cap re-assert.
      await _applyResolutionCap(maxWidth, maxHeight, fps, profile);
      ensureOpen();

      if (sound != null) {
        // The picture's stream names both: that is what WebRTC keeps in step.
        await pc.addTransceiver(
          track: sound,
          kind: RTCRtpMediaType.RTCRtpMediaTypeAudio,
          init: RTCRtpTransceiverInit(
            direction: TransceiverDirection.SendOnly,
            streams: [stream],
          ),
        );
        ensureOpen();
      }

      var offer = await SilentLeg.share.createOffer(pc);
      ensureOpen();
      if (sound != null) {
        offer = RTCSessionDescription(shareSoundSdp(offer.sdp!), offer.type);
        _soundMid = shareSoundSection(offer.sdp!);
        if (_soundMid == null) {
          throw StateError('the share\'s sound is not one section of its offer');
        }
      }
      await pc.setLocalDescription(offer);
      ensureOpen();

      _log('[HOLLOW-SCREEN] Offer created, SDP length=${offer.sdp?.length}');

      // No track poller: the caller manages one for the shared stream.
      return sdpForLeg(offer.sdp!, iceServers);
    } catch (e) {
      if (epoch != _closeEpoch) {
        _log('[HOLLOW-SCREEN] Leg closed while it was built; releasing what '
            'the build made');
        await _releaseLostBuild(pc, renderer, published: published);
        if (e is ShareLegClosed) rethrow;
        throw const ShareLegClosed();
      }
      // Dispose the partially-built PC and renderer, but not the shared
      // stream, before propagating.
      _log('[HOLLOW-SCREEN] createOfferFromStream failed, tearing down: $e');
      await close();
      rethrow;
    }
  }

  /// Bumped by every [close], before its first await.
  int _closeEpoch = 0;

  /// Closes what a build lost to [close] made. A connection it [published]
  /// that is no longer [_pc] was taken by that close, which frees it.
  Future<void> _releaseLostBuild(
      RTCPeerConnection? pc, RTCVideoRenderer? renderer,
      {required bool published}) async {
    if (renderer != null) {
      if (identical(_localRenderer, renderer)) _localRenderer = null;
      // Idempotent: a close that disposed it first leaves nothing to free.
      try {
        await renderer.dispose();
      } catch (e) {
        _log('[HOLLOW-SCREEN] lost build renderer dispose failed: $e');
      }
    }
    if (pc == null) return;
    if (identical(_pc, pc)) {
      _pc = null;
    } else if (published) {
      return;
    }
    pc.onConnectionState = null;
    pc.onIceCandidate = null;
    try {
      await pc.close();
    } catch (_) {}
    try {
      await pc.dispose();
    } catch (_) {}
  }

  /// Moves this outgoing leg onto [stream], a share's new source (#172): the
  /// same sender, transceiver and frame cryptor carry it, so nothing is
  /// offered again and the viewer keeps the same track. The share's sound
  /// track stays; what it captures is its own matter. The caller still
  /// owns [stream] and stops the old capture only after this returns.
  ///
  /// False when the leg carries the new source but a connected sender
  /// refused the viewer's cap for its size: the caller re-offers this leg.
  /// A leg not connected yet takes the cap again once it connects.
  Future<bool> replaceCaptureStream(MediaStream stream) async {
    final pc = _pc;
    if (pc == null) return true;
    final videos = stream.getVideoTracks();
    if (videos.isEmpty) return true;
    final video = videos.first;
    _screenStream = stream;
    for (final sender in await pc.getSenders()) {
      if (sender.track?.kind == 'video') await sender.replaceTrack(video);
    }
    final preview = _localRenderer;
    if (preview != null) preview.srcObject = stream;
    await _applyContentHint(video);
    final w = _capWidth, h = _capHeight, fps = _capFps;
    var capped = true;
    if (w != null && h != null && fps != null) {
      // The scale-down was computed from the old capture's size.
      capped = await _applyResolutionCap(w, h, fps, _contentProfile);
    }
    _log('[HOLLOW-SCREEN] Leg moved to a new source (track ${video.id}, '
        'cap ${capped ? 'applied' : 'refused'})');
    return capped || !_everConnected;
  }

  /// Test seam: an outgoing leg already built on [pc] with a cap, so a test
  /// reaches the real [replaceCaptureStream].
  @visibleForTesting
  void debugAdoptOutgoingPc(RTCPeerConnection pc,
      {required int maxWidth,
      required int maxHeight,
      required int fps,
      bool connected = false,
      bool simulcast = false,
      bool answered = false}) {
    _pc = pc;
    _ownsScreenStream = false;
    _capWidth = maxWidth;
    _capHeight = maxHeight;
    _capFps = fps;
    _everConnected = connected;
    _simulcast = simulcast;
    _remoteDescriptionSet = answered;
  }

  /// Turns the simulcast low layer on while a branch viewer rides it and off
  /// otherwise. Takes effect once the answer is in: an encoding off at offer
  /// time changes the SDP (`~q`), so the offer is always made with both on.
  ///
  /// A call for the value already in flight joins that change instead of
  /// asking the platform again.
  Future<void> setLowLayerWanted(bool wanted) {
    final inFlight = _lowApply;
    if (inFlight != null && wanted == _lowLayerWanted) return inFlight;
    _lowLayerWanted = wanted;
    late final Future<void> apply;
    apply = _applyLowLayer().whenComplete(() {
      if (identical(_lowApply, apply)) _lowApply = null;
    });
    _lowApply = apply;
    return apply;
  }

  /// The low layer change in flight, if any.
  Future<void>? _lowApply;

  /// True when [wanted] is what q was last told and no change is in flight,
  /// so a caller can skip [setLowLayerWanted] (and its platform call).
  bool lowLayerSettled(bool wanted) =>
      _lowLayerWanted == wanted && _lowApply == null;

  /// q's `active` as it should be now: on until the answer is in.
  bool get _lowLayerActive => !_remoteDescriptionSet || _lowLayerWanted;

  /// Writes q's `active` to the sender when it differs. Applying an answer
  /// sets every layer it names back on, so this runs after each one.
  Future<void> _applyLowLayer() async {
    final pc = _pc;
    if (!_simulcast || pc == null || !_remoteDescriptionSet) return;
    try {
      for (final sender in await pc.getSenders()) {
        if (sender.track?.kind != 'video') continue;
        final params = sender.parameters;
        final want = _lowLayerActive;
        var changed = false;
        for (final e in params.encodings ?? const <RTCRtpEncoding>[]) {
          if (e.rid == 'q' && e.active != want) {
            e.active = want;
            changed = true;
          }
        }
        if (!changed) return;
        final ok = await sender.setParameters(params);
        _log('[HOLLOW-SCREEN] Low layer q ${want ? 'on' : 'off'} -> '
            '${ok ? 'accepted' : 'REJECTED by libwebrtc'}');
        return;
      }
    } catch (e) {
      // q stays on: today's behaviour, never a dark layer.
      _log('[HOLLOW-SCREEN] Low layer change failed: $e');
    }
  }

  /// Test seam: an incoming leg already built on [pc].
  @visibleForTesting
  void debugAdoptIncomingPc(RTCPeerConnection pc) => _pc = pc;

  /// Test seam: the liveness watchdog's clock.
  @visibleForTesting
  static DateTime Function() debugNow = DateTime.now;

  /// Ends this leg's share audio capture, so a share that changed source can
  /// start the capture for the new one.
  Future<void> stopScreenAudioCapture() => _stopScreenAudioCapture();

  /// Handles the remote peer's SDP answer on our outgoing PC.
  Future<void> handleAnswer(String sdp) async {
    if (_pc == null) {
      _log('[HOLLOW-SCREEN] handleAnswer: no PC');
      return;
    }
    checkSdpSections(sdp);

    await _pc!.setRemoteDescription(RTCSessionDescription(sdp, 'answer'));
    _remoteDescriptionSet = true;
    _log('[HOLLOW-SCREEN] Remote description set (answer)');
    if (carriesSound &&
        !sdpMediaSections(sdp).any((s) =>
            s.kind == 'audio' && s.mid == _soundMid && s.live && s.receives)) {
      _carriesSound = false;
      _log('[HOLLOW-SCREEN] The viewer leaves the sound track off');
      onSoundRefused?.call();
    }
    await _applyLowLayer();
    await _flushPendingCandidates();
  }

  // Incoming: the remote peer shares their screen to us.

  /// Handles the remote peer's SDP offer, wires onTrack for the remote
  /// screen renderer, and returns the SDP answer.
  ///
  /// [sound] opens the one section [sdp] sends the share's sound on. Without it,
  /// and for every other audio section, nothing is received.
  Future<String> handleOffer(String sdp, {ShareSoundHearing? sound}) async {
    _log('[HOLLOW-SCREEN] Handling incoming screen offer');
    // Before the prior connection closes: a refused offer changes nothing.
    checkSdpSections(sdp);

    // Idempotent: a re-fired offer for the same peer must not strand the
    // prior PC on this instance.
    if (_pc != null) {
      await close();
    }

    try {
      final pc = _pc = await _newPeerConnection();
      void ensureOpen() {
        if (!identical(_pc, pc)) throw const ShareLegClosed();
      }

      final mid = sound == null ? null : shareSoundSection(sdp);
      final guard = mid == null ? null : _guardSound(pc, sound!);
      _setupCallbacks();

      void onTrack(RTCTrackEvent event) {
        _log('[HOLLOW-SCREEN] Remote track: ${event.track.kind} '
            'id=${event.track.id} streams=${event.streams.length}');

        if (event.track.kind == 'video') {
          _handleRemoteVideoTrack(event);
        } else if (mid != null &&
            event.transceiver?.mid == mid &&
            event.receiver != null) {
          onSound?.call(event.receiver!);
        }
      }

      pc.onTrack = (event) => guard == null
          ? onTrack(event)
          : guard.track(() => onTrack(event));

      final offer = RTCSessionDescription(sdp, 'offer');
      await (guard?.setRemote(offer) ?? pc.setRemoteDescription(offer));
      ensureOpen();
      _remoteDescriptionSet = true;
      await _flushPendingCandidates();

      var answer = await SilentLeg.share.createAnswer(pc, hears: mid);
      ensureOpen();
      if (guard == null) {
        await pc.setLocalDescription(answer);
      } else {
        answer = RTCSessionDescription(shareSoundSdp(answer.sdp!), answer.type);
        await guard.setLocal(answer);
        ensureOpen();
        _soundMid = mid;
        ShareAudioLevel.attachLeg(
            this, () => unawaited(guard.refreshVolumes()));
      }
      ensureOpen();

      // Route audio to the preferred output device, as a voice call does.
      if (preferredAudioOutputDeviceId != null) {
        try {
          await Helper.selectAudioOutput(preferredAudioOutputDeviceId!);
          _log('[HOLLOW-SCREEN] Audio output set to '
              '$preferredAudioOutputDeviceId');
        } catch (e) {
          _log('[HOLLOW-SCREEN] Failed to set audio output: $e');
        }
      }

      _log('[HOLLOW-SCREEN] Answer created, SDP length=${answer.sdp?.length}');
      return sdpForLeg(answer.sdp!, iceServers);
    } catch (e) {
      // A throw here (an unsupported remote SDP codec, say) leaves a live PC
      // and its thread-set stranded. Dispose before propagating.
      _log('[HOLLOW-SCREEN] handleOffer failed, tearing down: $e');
      await close();
      rethrow;
    }
  }

  RemoteAudioGuard _guardSound(RTCPeerConnection pc, ShareSoundHearing sound) =>
      _soundGuard = RemoteAudioGuard(pc,
          name: sound.name,
          cryptors: sound.cryptors,
          kindOf: (_) => kShareSoundKind,
          volumeOf: (_) => sound.watched() ? ShareAudioLevel.legGain : 0.0,
          onUnopened: (_) => onSoundUnopened?.call(),
          log: _log);

  /// Silences the sound of the share we watch for good, landed once this
  /// answers. The first step of every end of a watch: its decryptor and its
  /// connection go after it, and a new leg may take its name.
  Future<void> hushSound() {
    ShareAudioLevel.detachLeg(this);
    return _soundGuard?.hush() ?? Future.value();
  }

  @visibleForTesting
  Future<bool> debugRefreshSound() =>
      _soundGuard?.refreshVolumes() ?? Future.value(true);

  /// A share connection. `hollowShare` starts each received sound at volume 0
  /// natively, under what the descriptions already refuse; passing constraints
  /// replaces the plugin's own, so those are here too.
  Future<RTCPeerConnection> _newPeerConnection() {
    final seam = debugPeerConnectionFactory;
    if (seam != null) return seam(iceServers);
    return createPeerConnection(iceServers, {
      'mandatory': <String, Object>{},
      'optional': [
        {'DtlsSrtpKeyAgreement': true},
      ],
      'hollowShare': true,
    });
  }

  /// Adds an ICE candidate, queued when the remote description is not set.
  Future<void> handleIceCandidate(
    String candidate,
    String? sdpMid,
    int? sdpMLineIndex,
  ) async {
    final ice = RTCIceCandidate(candidate, sdpMid, sdpMLineIndex);
    if (_remoteDescriptionSet && _pc != null) {
      await _pc!.addCandidate(ice);
    } else {
      _pendingCandidates.add(ice);
    }
  }

  // Screen audio capture, streamed over the 0x03 data channel.

  /// Starts system-audio capture and Opus encoding; packets reach [onPacket]
  /// for the data channel.
  ///
  /// Windows and Linux use the out-of-process exe, since a separate process
  /// keeps libwebrtc's AudioDeviceModule out of the WASAPI capture; on Linux
  /// a window share INCLUDEs only the shared app's process tree and an
  /// entire-screen share EXCLUDEs Hollow's own, for anti-echo. macOS 13.0+
  /// uses ScreenCaptureKit. Below that there is no capture API and the UI
  /// locks the toggle off, so this is a no-op.
  Future<void> startScreenAudioCapture(
    String streamId, {
    String mode = 'system',
    int pid = 0,
    int windowHwnd = 0,
    int excludePid = 0,
    required void Function(Uint8List packet) onPacket,
  }) async {
    final gen = ++_audioGen;
    final starter = debugAudioStarter;
    if (starter != null) {
      if (_debugAudio?.isActive == true) return;
      final capture = await starter(onPacket);
      if (gen != _audioGen) {
        await capture?.stop();
        return;
      }
      _debugAudio = capture;
      return;
    }
    if (Platform.isWindows || Platform.isLinux) {
      await _startDesktopAudioCapturer(gen,
          pid: pid,
          windowHwnd: windowHwnd,
          excludePid: excludePid,
          onPacket: onPacket);
      return;
    }

    // macOS 13.0+: ScreenCaptureKit (the Process Tap is retired).
    if (Platform.isMacOS && MacOsScreenAudioSupport.hasSckAudio) {
      await _startMacSckAudioCapturer(gen, onPacket);
      return;
    }

    // Mobile: native capture, PCM to Dart, Rust Opus encode, onPacket.
    if (Platform.isAndroid || Platform.isIOS) {
      await _startMobileAudioCapturer(gen, onPacket);
      return;
    }
  }

  Future<void> _startDesktopAudioCapturer(
    int gen, {
    required int pid,
    required int windowHwnd,
    required int excludePid,
    required void Function(Uint8List packet) onPacket,
  }) async {
    if (_screenAudioCapturer?.isActive == true) return;
    _log('[HOLLOW-AU-SCREEN] Starting system audio capture '
        '(pid=$pid hwnd=$windowHwnd excludePid=$excludePid)');
    final capturer = ScreenAudioCapturer();
    _screenAudioCapturer = capturer;
    final ok = await capturer.start(
        pid: pid,
        windowHwnd: windowHwnd,
        excludePid: excludePid,
        onPacket: onPacket);
    if (gen != _audioGen) {
      if (identical(_screenAudioCapturer, capturer)) _screenAudioCapturer = null;
      await capturer.stop();
      return;
    }
    if (!ok) {
      _log('[HOLLOW-AU-SCREEN] Failed to start system audio capturer');
      _screenAudioCapturer = null;
    }
  }

  Future<void> _startMacSckAudioCapturer(
      int gen, void Function(Uint8List packet) onPacket) async {
    if (_macSckAudioCapturer?.isActive == true) return;
    _log('[HOLLOW-AU-SCREEN] Starting ScreenCaptureKit audio capture');
    final capturer = MacSckScreenAudioCapturer();
    _macSckAudioCapturer = capturer;
    final ok = await capturer.start(onPacket: onPacket);
    if (gen != _audioGen) {
      if (identical(_macSckAudioCapturer, capturer)) _macSckAudioCapturer = null;
      await capturer.stop();
      return;
    }
    if (!ok) {
      _log('[HOLLOW-AU-SCREEN] Failed to start SCK audio capturer');
      _macSckAudioCapturer = null;
    }
  }

  Future<void> _startMobileAudioCapturer(
      int gen, void Function(Uint8List packet) onPacket) async {
    if (_mobileAudioCapturer?.isActive == true) return;
    _log('[HOLLOW-AU-SCREEN] Starting mobile screen-audio capture');
    final capturer = MobileScreenAudioCapturer();
    _mobileAudioCapturer = capturer;
    final ok = await capturer.start(onPacket: onPacket);
    if (gen != _audioGen) {
      if (identical(_mobileAudioCapturer, capturer)) _mobileAudioCapturer = null;
      await capturer.stop();
      return;
    }
    if (!ok) {
      _log('[HOLLOW-AU-SCREEN] Failed to start mobile audio capturer');
      _mobileAudioCapturer = null;
    }
  }

  Future<void> _stopScreenAudioCapture() async {
    _audioGen++;
    final debugAudio = _debugAudio;
    _debugAudio = null;
    await debugAudio?.stop();
    if (_screenAudioCapturer != null) {
      await _screenAudioCapturer!.stop();
      _screenAudioCapturer = null;
    }
    if (_macSckAudioCapturer != null) {
      await _macSckAudioCapturer!.stop();
      _macSckAudioCapturer = null;
    }
    if (_mobileAudioCapturer != null) {
      await _mobileAudioCapturer!.stop();
      _mobileAudioCapturer = null;
    }
  }

  /// Close the PC, stop tracks, dispose renderers. Safe to call multiple times.
  Future<void> close() async {
    _closeEpoch++;
    _log('[HOLLOW-SCREEN] Closing screen share service');

    // Asked for before the first await: the caller drops the decryptors next.
    final hushed = hushSound();

    // A planned teardown is not a suspected crash.
    _stopLivenessWatchdog();

    await _stopScreenAudioCapture();

    await _disableMacSystemAudioTap();

    _screenTrackPoller?.cancel();
    _screenTrackPoller = null;

    // Teardown is DEFENSIVE: each native disposal is wrapped so one failure
    // cannot abort the rest and leak the PC. On Linux `RTCVideoRenderer
    // .dispose()` throws when the texture is already gone, and that uncaught
    // throw used to crash the app on share stop. Null a field BEFORE
    // awaiting so a re-entrant close() cannot double-free.

    final localRenderer = _localRenderer;
    _localRenderer = null;
    await _disposeRendererSafely(localRenderer, 'local renderer');

    await _disposeOwnedScreenStream();

    final remoteRenderer = _remoteRenderer;
    _remoteRenderer = null;
    await _disposeRendererSafely(remoteRenderer, 'remote renderer');

    await _disposeSyntheticRemoteStream();

    await hushed.timeout(const Duration(seconds: 1), onTimeout: () {});
    await _closeAndDisposePc();

    // Restore ownership defaults so the next use of this instance is clean.
    _ownsScreenStream = true;
    _remoteStreamIsSynthetic = false;

    _pendingCandidates.clear();
    _remoteDescriptionSet = false;
    _capWidth = null;
    _capHeight = null;
    _capFps = null;
    _simulcast = false;
  }

  /// Tears down the macOS system audio tap first, so the system default
  /// input reverts before we stop the streams.
  Future<void> _disableMacSystemAudioTap() async {
    if (!_macSystemAudioActive) return;
    try {
      await PerfSentinel.timedChannelCall<bool>(
          _kFlutterWebRTCChannel, 'disableScreenShareSystemAudio');
      _log('[HOLLOW-SCREEN] macOS Process Tap disabled');
    } catch (e) {
      _log('[HOLLOW-SCREEN] disableScreenShareSystemAudio failed: $e');
    }
    _macSystemAudioActive = false;
  }

  /// Defensive renderer disposal: the caller has already nulled the field.
  Future<void> _disposeRendererSafely(
      RTCVideoRenderer? renderer, String label) async {
    if (renderer == null) return;
    // Apart: a renderer still initializing refuses a srcObject, and must
    // still be disposed.
    try {
      renderer.srcObject = null;
    } catch (e) {
      _log('[HOLLOW-SCREEN] $label detach failed (ignored): $e');
    }
    try {
      await renderer.dispose();
    } catch (e) {
      _log('[HOLLOW-SCREEN] $label dispose failed (ignored): $e');
    }
  }

  /// Stops local screen capture ONLY if we own it. For createOfferFromStream
  /// the capture is shared and owned by the provider: disposing it here
  /// kills every other peer's share AND double-frees it.
  Future<void> _disposeOwnedScreenStream() async {
    final screenStream = _screenStream;
    final ownsScreenStream = _ownsScreenStream;
    _screenStream = null;
    if (screenStream != null && ownsScreenStream) {
      try {
        for (final track in screenStream.getTracks()) {
          await track.stop();
        }
        await screenStream.dispose();
      } catch (e) {
        _log('[HOLLOW-SCREEN] screen stream dispose failed (ignored): $e');
      }
    }
  }

  /// Disposes the remote stream ONLY if we synthesized it; libwebrtc owns
  /// the event-provided ones and disposing those double-frees. The reference
  /// is nulled either way.
  Future<void> _disposeSyntheticRemoteStream() async {
    final remoteStream = _remoteStream;
    final remoteSynthetic = _remoteStreamIsSynthetic;
    _remoteStream = null;
    if (remoteStream != null && remoteSynthetic) {
      try {
        await remoteStream.dispose();
      } catch (e) {
        _log('[HOLLOW-SCREEN] remote stream dispose failed (ignored): $e');
      }
    }
  }

  /// close() and dispose() get SEPARATE guards: if close() throws on an
  /// already-failing native PC, dispose() must still run, or the libwebrtc
  /// threads leak.
  Future<void> _closeAndDisposePc() async {
    _setupFailure.cancel();
    final pc = _pc;
    _pc = null;
    _soundGuard?.close();
    _soundGuard = null;
    _soundMid = null;
    _carriesSound = false;
    if (pc == null) return;
    try {
      await pc.close();
    } catch (e) {
      _log('[HOLLOW-SCREEN] pc close failed (ignored): $e');
    }
    try {
      await pc.dispose();
    } catch (e) {
      _log('[HOLLOW-SCREEN] pc dispose failed (ignored): $e');
    }
  }

  /// Get available screen/window sources for the picker dialog.
  static Future<List<DesktopCapturerSource>> getDesktopSources() async {
    return desktopCapturer.getSources(
      types: DesktopCaptureSupport.sourceTypes,
    );
  }

  void _setupCallbacks() {
    _everConnected = false;
    _failed = false;
    _setupFailure.cancel();
    _pc!.onIceCandidate = (candidate) {
      if (candidate.candidate == null || candidate.candidate!.isEmpty) return;
      // A relay-only leg (HOL-SEC-237) sends no host or server-reflexive one.
      final relayOnly = isRelayOnlyConfig(iceServers);
      final leaving =
          candidateForLeg(candidate.candidate!, relayOnly: relayOnly);
      if (leaving == null) return;
      void send() => onIceCandidate?.call(relayOnly
          ? RTCIceCandidate(leaving, candidate.sdpMid, candidate.sdpMLineIndex)
          : candidate);
      final guard = _soundGuard;
      guard == null ? send() : guard.candidate(send);
    };

    _pc!.onConnectionState = (state) {
      _log('[HOLLOW-SCREEN] Connection state: $state');
      _onConnectionStateChanged(state);
    };
  }

  @visibleForTesting
  void debugConnectionState(RTCPeerConnectionState state) =>
      _onConnectionStateChanged(state);

  void _onConnectionStateChanged(RTCPeerConnectionState state) {
    if (!_everConnected) {
      final wasHolding = _setupFailure.isHolding;
      if (_setupFailure.note(state)) {
        if (!wasHolding) {
          _log('[HOLLOW-SCREEN] Failed before connect — holding '
              '${_setupFailure.grace.inSeconds}s for a late candidate');
        }
        return;
      }
    }
    switch (state) {
      case RTCPeerConnectionState.RTCPeerConnectionStateConnected:
        _everConnected = true;
        onConnected?.call();
        unawaited(_soundGuard?.refreshVolumes());
        _scheduleIceRouteLog();
        _scheduleResolutionCapEnforcement();
        _startLivenessWatchdog();
      case RTCPeerConnectionState.RTCPeerConnectionStateFailed:
      case RTCPeerConnectionState.RTCPeerConnectionStateClosed:
        _stopLivenessWatchdog();
        _publishRoute(null);
        _failed = true;
        onDisconnected?.call();
      case RTCPeerConnectionState.RTCPeerConnectionStateDisconnected:
        _publishRoute(null);
        // Hold, do not tear down. `disconnected` means ICE consent has gone
        // unanswered for a couple of seconds, which a Wi-Fi stutter produces
        // routinely and which clears itself most of the time; rebuilding
        // here costs a visible blink and a fresh SFrame binding for nothing.
        //
        // Nothing is lost by waiting: the consent watchdog above is the
        // STRICTER test and declares a genuinely dead leg in about three
        // seconds, still ahead of libwebrtc's own 5 to 7 second expiry.
        _log('[HOLLOW-SCREEN] transport disconnected — holding the leg while '
            'the consent watchdog decides');
      default:
        break;
    }
  }

  // Fast failover: when the peer at the other end CRASHES the recovery is
  // same-second, but libwebrtc only gives up when ICE consent expires, about
  // 5 to 7 seconds of frozen picture. This watchdog shortens that to under
  // 3.5 s.
  //
  // CRITICAL: the signal is ICE CONSENT, never media bytes. A static screen
  // share is legitimately silent for minutes, so "no frames" says nothing
  // about liveness, while consent checks run continuously regardless of
  // media. Two consecutive stale polls are required, and a false positive
  // costs one blink rather than a lost stream.

  Timer? _livenessTimer;

  /// The highest inbound counters seen on each candidate pair, and OUR clock
  /// reading when any of them last ROSE. Never a comparison against a
  /// timestamp the stats report: this fork reports them in MICROseconds, and
  /// an earlier version compared one against `millisecondsSinceEpoch`, went
  /// permanently negative and read as "always fresh" without ever firing.
  final Map<String, Map<String, num>> _livenessSeen = {};
  DateTime? _livenessLastMovement;

  /// Timer.periodic does not await, so a slow `getStats()` could otherwise
  /// overlap the next tick.
  bool _livenessPollInFlight = false;

  /// Logged once per PC: which inbound counters this build actually exposes.
  /// If none are, the watchdog disables itself loudly rather than pretending.
  bool _livenessMembersLogged = false;

  /// How long every inbound counter must sit still before the leg is called
  /// dead. Consent checks run about every 2.5 s and RTCP receiver reports
  /// about every 1 s, so 3 s is well past normal quiet while still beating
  /// libwebrtc's own 5 to 7 second consent expiry.
  static const _kConsentStaleAfter = Duration(seconds: 3);

  /// Inbound counters, most decisive first; a rise in any of them on any
  /// pair is a sign of life. Deliberately not media-only counters: a static
  /// screen share is legitimately silent, so ICE consent is the primary
  /// signal.
  static const _kLivenessMembers = <String>[
    'responsesReceived',
    'requestsReceived',
    'packetsReceived',
    'bytesReceived',
  ];

  void _startLivenessWatchdog() {
    _stopLivenessWatchdog();
    final watched = _pc;
    if (watched == null) return;
    _livenessTimer = Timer.periodic(const Duration(seconds: 1), (t) async {
      if (watched != _pc) {
        // Torn down or replaced meanwhile (close() nulls _pc).
        t.cancel();
        return;
      }
      if (_livenessPollInFlight) return;
      _livenessPollInFlight = true;
      final bool stale;
      try {
        stale = await _consentLooksStale(watched);
      } finally {
        _livenessPollInFlight = false;
      }
      if (watched != _pc) {
        // Torn down or replaced meanwhile (close() nulls _pc).
        t.cancel();
        return;
      }
      if (!stale) return;
      t.cancel();
      _livenessTimer = null;
      _log('[HOLLOW-SCREEN] suspect-fast: no inbound activity on any candidate '
          'pair for ${_kConsentStaleAfter.inSeconds}s — declaring the leg dead '
          'ahead of libwebrtc');
      // Deliberately does NOT close the PC: the callback owner decides what
      // recovery means for its role, exactly as for a real ICE death.
      onDisconnected?.call();
    });
  }

  void _stopLivenessWatchdog() {
    _livenessTimer?.cancel();
    _livenessTimer = null;
    _livenessSeen.clear();
    _livenessLastMovement = null;
    _livenessPollInFlight = false;
    _livenessMembersLogged = false;
  }

  /// True when NOTHING has arrived on any of the leg's candidate pairs for
  /// [_kConsentStaleAfter], measured on OUR clock.
  ///
  /// Every pair, never one picked: a peer with several adapters holds several
  /// succeeded (and nominated) relay pairs, and one that carries nothing sat
  /// still and called every healthy relayed Windows leg dead 3 s after it
  /// connected. A dead peer sends nothing on any pair. Only a counter that
  /// ROSE counts: a pair dropping out of the reading is no sign of life.
  Future<bool> _consentLooksStale(RTCPeerConnection pc) async {
    try {
      final stats = await pc.getStats();
      if (pc == _pc) {
        _noteRouteIn(stats);
        _noteSendStatsIn(stats);
        _noteEncoderIn(stats);
        _noteRecvStatsIn(stats);
        _noteBlindIn(stats);
      }
      final pairs = [
        for (final r in stats)
          if (r.type == 'candidate-pair') r,
      ];
      if (pairs.isEmpty) return false; // nothing to judge yet

      final now = debugNow();
      var counters = 0;
      var rose = false;
      for (final pair in pairs) {
        final seen = _livenessSeen.putIfAbsent(pair.id, () => {});
        for (final name in _kLivenessMembers) {
          final v = pair.values[name];
          if (v is! num) continue;
          counters++;
          final before = seen[name];
          if (before == null ? v > 0 : v > before) rose = true;
          // The LAST value, not the highest: a connection re-made for the
          // same candidates keeps its pair id and restarts its counters.
          seen[name] = v;
        }
      }

      if (counters == 0) {
        // This build exposes none of the counters we can reason about. Say
        // so ONCE and stand down: a watchdog that silently never fires is
        // worse than none, because it looks like it is working.
        if (!_livenessMembersLogged) {
          _livenessMembersLogged = true;
          _log('[HOLLOW-SCREEN] liveness watchdog DISABLED — candidate-pair '
              'exposes none of $_kLivenessMembers (available: '
              '${pairs.first.values.keys.toList()})');
          _stopLivenessWatchdog();
        }
        return false;
      }

      if (!_livenessMembersLogged) {
        _livenessMembersLogged = true;
        _log('[HOLLOW-SCREEN] liveness watchdog armed on ${pairs.length} '
            'candidate pair(s), $counters counter(s)');
      }

      final since = _livenessLastMovement;
      if (rose || since == null) {
        _livenessLastMovement = now;
        return false;
      }
      return now.difference(since) >= _kConsentStaleAfter;
    } catch (_) {
      // getStats throws once the PC is closed; the state handler owns that.
      return false;
    }
  }

  /// Post-connect enforcement and verification of the resolution cap, for
  /// outgoing shares only.
  ///
  /// A live setParameters on a NEGOTIATED sender is the one path the spec
  /// requires to work, so 2s after connect the cap is re-applied with the
  /// true capture size from media-source stats (getSettings can be empty for
  /// desktop captures) and read back; 3s later what the encoder ACTUALLY
  /// emits is logged with an applied/not-applied verdict.
  void _scheduleResolutionCapEnforcement() {
    final screenPc = _pc;
    if (screenPc == null || _capWidth == null) return;
    Future.delayed(const Duration(seconds: 2), () async {
      if (screenPc != _pc) return; // Torn down or replaced meanwhile.
      await _reapplyResolutionCap(screenPc);
      await Future.delayed(const Duration(seconds: 3));
      if (screenPc != _pc) return;
      await _logEncodedResolution(screenPc);
    });
  }

  Future<bool> _reapplyResolutionCap(RTCPeerConnection screenPc) async {
    try {
      int? srcW, srcH;
      final stats = await screenPc.getStats();
      for (final report in stats) {
        final kind = report.values['kind'] ?? report.values['mediaType'];
        if (report.type == 'media-source' && kind == 'video') {
          srcW = (report.values['width'] as num?)?.toInt();
          srcH = (report.values['height'] as num?)?.toInt();
          break;
        }
      }
      _log('[HOLLOW-SCREEN] Post-connect cap re-apply: capture=${srcW}x$srcH '
          'cap=${_capWidth}x$_capHeight@${_capFps}fps');
      final applied = await _applyResolutionCap(
          _capWidth!, _capHeight!, _capFps!, _contentProfile,
          captureWidth: srcW, captureHeight: srcH);

      // Read back what the sender now reports — did the scale survive?
      final senders = await screenPc.getSenders();
      for (final sender in senders) {
        if (sender.track?.kind == 'video') {
          final encodings = sender.parameters.encodings ?? const [];
          final desc = encodings
              .map((e) => 'scale=${e.scaleResolutionDownBy} '
                  'maxBr=${e.maxBitrate} minBr=${e.minBitrate} '
                  'maxFps=${e.maxFramerate}')
              .join(' | ');
          _log('[HOLLOW-SCREEN] Sender params readback: '
              '${encodings.isEmpty ? 'NO ENCODINGS' : desc}');
          break;
        }
      }
      return applied;
    } catch (e) {
      _log('[HOLLOW-SCREEN] Post-connect cap re-apply failed: $e');
      return false;
    }
  }

  Future<void> _logEncodedResolution(RTCPeerConnection screenPc) async {
    try {
      final stats = await screenPc.getStats();
      // SIMULCAST has one outbound-rtp per LAYER. Reporting only the first
      // is how a dead `f` layer hid behind a healthy-looking "CAP APPLIED"
      // for the q layer, so every layer is reported and the cap judged
      // against the LARGEST one that is actually encoding.
      final layers = <String>[];
      int? bestLong;
      int? bestW, bestH;
      String? limit;
      for (final report in stats) {
        final kind = report.values['kind'] ?? report.values['mediaType'];
        if (report.type != 'outbound-rtp' || kind != 'video') continue;
        final w = (report.values['frameWidth'] as num?)?.toInt();
        final h = (report.values['frameHeight'] as num?)?.toInt();
        final fps = report.values['framesPerSecond'];
        final rid = report.values['rid'] as String?;
        limit ??= report.values['qualityLimitationReason'] as String?;
        layers.add('${rid ?? '-'}:${w ?? '?'}x${h ?? '?'}@${fps ?? '?'}fps');
        if (w != null && h != null) {
          final long = w > h ? w : h;
          if (bestLong == null || long > bestLong) {
            bestLong = long;
            bestW = w;
            bestH = h;
          }
        }
      }
      if (layers.isEmpty) {
        _log('[HOLLOW-SCREEN] Encoded output: no outbound-rtp video stats');
        return;
      }
      final capW = _capWidth, capH = _capHeight;
      // Compare LONG edges so portrait window shares do not false-fail;
      // small tolerance for encoder rounding.
      final capLongEdge = (capW ?? 0) > (capH ?? 0) ? capW : capH;
      final verdict = bestLong == null
          ? 'no frames encoded yet'
          : (capLongEdge != null && bestLong <= capLongEdge * 1.05 + 16)
              ? 'CAP APPLIED'
              : 'CAP NOT APPLIED';
      final top = bestW == null ? '?' : '${bestW}x$bestH';
      _log('[HOLLOW-SCREEN] Encoded output: ${layers.length} layer(s) '
          '[${layers.join(', ')}] top=$top limit=$limit '
          'cap=${capW}x$capH -> $verdict');
    } catch (e) {
      _log('[HOLLOW-SCREEN] Encoded resolution check failed: $e');
    }
  }

  /// Logs which ICE route (TURN/STUN/LAN) the connected PC ended up on.
  void _scheduleIceRouteLog() {
    if (_pc == null) return;
    _logIceRoute();
  }

  Future<void> _logIceRoute() async {
    // Resolve _pc per attempt — a renegotiation can replace it mid-probe.
    final route = await probeIceRoute(() => _pc);
    // Forwarder legs get their own label: the probe's TURN/STUN/LAN taxonomy
    // describes DIRECT lanes and mislabels a blind-forwarder hop, worst case
    // as "TURN (relayed)" on a client whose forwarder legs are in fact
    // exempt from forced TURN.
    final prefix = forwarderLeg
        ? '[HOLLOW-SCREEN] ICE route: Forwarder leg (blind relay hop) — '
        : '[HOLLOW-SCREEN] ICE route: ';
    _log(route == null
        ? '${prefix}no succeeded candidate pair found'
        : forwarderLeg
            ? '${prefix}pair ${route.detail}'
            : '$prefix$route');
    if (route != null && _pc != null) _publishRoute(route);
  }

  void _publishRoute(IceRoute? route) {
    final key = route?.detail;
    if (key == _publishedRoute) return;
    _publishedRoute = key;
    onRoute?.call(route);
  }

  /// A stats reading the leg already takes; one with no selected pair keeps
  /// the last route, the state handler clears it.
  void _noteRouteIn(List<StatsReport> stats) {
    final route = iceRouteFromStats(stats);
    if (route != null) _publishRoute(route);
  }

  @visibleForTesting
  void debugStatsReading(List<StatsReport> stats) => _noteRouteIn(stats);

  DateTime? _sendStatsLoggedAt;

  /// A watched leg's received video, every 5 s from the liveness reading;
  /// fresh per peer connection.
  ShareRecvStats? _recvStats;
  RTCPeerConnection? _recvStatsPc;

  void _noteRecvStatsIn(List<StatsReport> stats) {
    if (_capFps != null) return; // Outgoing leg.
    final pc = _pc;
    if (!identical(pc, _recvStatsPc)) {
      _recvStatsPc = pc;
      _recvStats = ShareRecvStats();
    }
    final line = _recvStats?.note(stats, debugNow());
    if (line != null) _log('[HOLLOW-SCREEN] Recv stats: $line');
  }

  ShareBlindLeg? _blind;
  RTCPeerConnection? _blindPc;

  void _noteBlindIn(List<StatsReport> stats) {
    if (_capFps != null) return; // Outgoing leg.
    final pc = _pc;
    if (!identical(pc, _blindPc)) {
      _blindPc = pc;
      _blind = ShareBlindLeg();
    }
    final why = _blind?.note(stats, debugNow());
    if (why == null) return;
    _log('[HOLLOW-SCREEN] Blind leg: $why');
    onBlind?.call(why);
  }

  SoftwareEncoderWatch? _encoder;
  RTCPeerConnection? _encoderPc;

  void _noteEncoderIn(List<StatsReport> stats) {
    // Phones only: a computer encodes 60 fps in software and keeps up.
    final fps = _capFps;
    if (fps == null || fps <= PhoneShareRate.steady) return;
    if (!PhoneShareRate.onAndroid) return;
    final pc = _pc;
    if (!identical(pc, _encoderPc)) {
      _encoderPc = pc;
      _encoder = SoftwareEncoderWatch();
    }
    final encoder = _encoder?.note(stats);
    if (encoder == null) return;
    _log('[HOLLOW-SCREEN] A $fps fps share is encoded in software: $encoder');
    onSoftwareEncoder?.call(encoder);
  }

  /// How often an outgoing leg logs what it sends, from the stats reading the
  /// liveness watchdog already takes (never a poll of its own).
  static const _kSendStatsEvery = Duration(seconds: 10);

  void _noteSendStatsIn(List<StatsReport> stats) {
    if (_capFps == null) return; // Incoming leg.
    final now = DateTime.now();
    final last = _sendStatsLoggedAt;
    if (last != null && now.difference(last) < _kSendStatsEvery) return;
    _sendStatsLoggedAt = now;
    final line = shareSendStatsLine(stats);
    if (line != null) _log('[HOLLOW-SCREEN] Send stats: $line');
  }

  /// One line naming what reaches the share's video source and what each
  /// encoded layer sends, so one log tells where frames are lost: before the
  /// source (capture), at the encoder (`limit`, `encMs`) or on the wire.
  @visibleForTesting
  static String? shareSendStatsLine(Iterable<StatsReport> stats) {
    String fmt(Object? v) => v is num
        ? (v == v.roundToDouble() ? '${v.toInt()}' : v.toStringAsFixed(1))
        : '?';
    final codecs = <String, String>{};
    for (final r in stats) {
      if (r.type == 'codec') {
        final mime = r.values['mimeType'];
        if (mime is String) codecs[r.id] = mime;
      }
    }
    String? source;
    String? bwe;
    String? sound;
    final layers = <String>[];
    for (final r in stats) {
      final v = r.values;
      if (r.type == 'candidate-pair' && v['nominated'] == true) {
        final b = v['availableOutgoingBitrate'];
        if (b is num) bwe = 'bwe=${(b / 1000).round()}kbps';
      }
      final kind = v['kind'] ?? v['mediaType'];
      if (kind == 'audio' && r.type == 'outbound-rtp') {
        final target = v['targetBitrate'];
        sound = 'sound packets=${fmt(v['packetsSent'])} '
            'target=${target is num ? '${(target / 1000).round()}kbps' : '?'}';
      }
      if (kind != 'video') continue;
      if (r.type == 'media-source') {
        source = 'source ${fmt(v['width'])}x${fmt(v['height'])}'
            '@${fmt(v['framesPerSecond'])}fps frames=${fmt(v['frames'])}';
      } else if (r.type == 'outbound-rtp') {
        final encoded = v['framesEncoded'];
        final encTime = v['totalEncodeTime'];
        final encMs = encoded is num && encoded > 0 && encTime is num
            ? (encTime * 1000 / encoded).toStringAsFixed(1)
            : '?';
        final target = v['targetBitrate'];
        if (v['active'] == false) {
          layers.add('${v['rid'] ?? '-'}:off');
          continue;
        }
        layers.add('${v['rid'] ?? '-'}:${fmt(v['frameWidth'])}x'
            '${fmt(v['frameHeight'])}@${fmt(v['framesPerSecond'])}fps '
            'enc=${v['encoderImplementation'] ?? '?'} '
            'codec=${codecs[v['codecId']] ?? '?'} '
            'limit=${v['qualityLimitationReason'] ?? '?'} '
            'encoded=${fmt(encoded)} sent=${fmt(v['framesSent'])} '
            'encMs=$encMs '
            'target=${target is num ? '${(target / 1000).round()}kbps' : '?'}');
      }
    }
    if (source == null && layers.isEmpty) return null;
    return [source ?? 'source ?', ?bwe, ...layers, ?sound].join(' | ');
  }

  Future<void> _handleRemoteVideoTrack(RTCTrackEvent event) async {
    // Dispose any previously-synthesized remote stream before replacing it;
    // a track-replace on renegotiation re-enters here. libwebrtc-owned
    // streams must NOT be disposed.
    final priorStream = _remoteStream;
    final priorSynthetic = _remoteStreamIsSynthetic;
    _remoteStreamIsSynthetic = false;

    await _resolveRemoteStream(event);

    await _disposePriorSyntheticStream(priorStream, priorSynthetic);

    // Null the field BEFORE awaiting dispose, so a Linux "texture not
    // found!" throw cannot leave a half-disposed renderer that close()
    // would then double-dispose.
    final oldRenderer = _remoteRenderer;
    _remoteRenderer = null;
    if (oldRenderer != null) {
      oldRenderer.srcObject = null;
      try {
        await oldRenderer.dispose();
      } catch (e) {
        _log('[HOLLOW-SCREEN] old remote renderer dispose failed (ignored): $e');
      }
    }

    _remoteRenderer = RTCVideoRenderer();
    await _remoteRenderer!.initialize();
    _remoteRenderer!.srcObject = _remoteStream;
    _log('[HOLLOW-SCREEN] Remote renderer initialized, '
        'track=${event.track.id}, stream=${_remoteStream?.id}');

    await Future.delayed(const Duration(milliseconds: 100));
    onRemoteTrackReady?.call();
  }

  /// Picks the remote stream for the incoming video track: the event's
  /// stream, a PC remote stream with video, or a synthetic stream we own.
  Future<void> _resolveRemoteStream(RTCTrackEvent event) async {
    if (event.streams.isNotEmpty) {
      _remoteStream = event.streams.first;
      _log('[HOLLOW-SCREEN] Using stream from onTrack '
          '(streams=${event.streams.length})');
    } else {
      // Windows/libwebrtc may fire onTrack with streams=0; look for the
      // stream among the PC's remote streams instead.
      _log('[HOLLOW-SCREEN] onTrack streams=0, checking PC remote streams');
      final found = _findRemoteVideoStream();
      if (found != null) {
        _remoteStream = found;
      } else {
        // Last resort: create synthetic stream (we own this one).
        _remoteStream = await createLocalMediaStream(
          'screen-remote-${event.track.id}',
        );
        _remoteStream!.addTrack(event.track);
        _remoteStreamIsSynthetic = true;
        _log('[HOLLOW-SCREEN] Created synthetic stream (last resort)');
      }
    }
  }

  MediaStream? _findRemoteVideoStream() {
    if (_pc == null) return null;
    final remoteStreams = _pc!.getRemoteStreams();
    for (final s in remoteStreams) {
      if (s == null) continue;
      if (s.getVideoTracks().isNotEmpty) {
        _log('[HOLLOW-SCREEN] Found remote stream ${s.id}');
        return s;
      }
    }
    return null;
  }

  /// Dispose the prior synthetic stream now that it's been replaced.
  Future<void> _disposePriorSyntheticStream(
      MediaStream? priorStream, bool priorSynthetic) async {
    if (priorStream != null && priorSynthetic && !identical(priorStream, _remoteStream)) {
      try {
        await priorStream.dispose();
      } catch (e) {
        _log('[HOLLOW-SCREEN] prior synthetic remote stream dispose failed (ignored): $e');
      }
    }
  }

  Future<void> _flushPendingCandidates() async {
    final pc = _pc;
    if (pc == null || _pendingCandidates.isEmpty) return;
    final ready = List.of(_pendingCandidates);
    _pendingCandidates.clear();
    _log('[HOLLOW-SCREEN] Flushing ${ready.length} pending ICE candidates');
    for (final c in ready) {
      // A teardown or a replacement mid-flush owns its own candidates.
      if (!identical(_pc, pc)) return;
      await pc.addCandidate(c);
    }
  }


  void _startTrackPoller() {
    _screenTrackPoller?.cancel();
    _screenTrackPoller = Timer.periodic(
      const Duration(seconds: 2),
      (_) {
        if (_screenStream == null) {
          _screenTrackPoller?.cancel();
          return;
        }
        final tracks = _screenStream!.getVideoTracks();
        if (tracks.isEmpty || !tracks.first.enabled) {
          _log('[HOLLOW-SCREEN] Screen track ended (window closed?)');
          _screenTrackPoller?.cancel();
          onScreenShareEnded?.call();
        }
      },
    );
  }
}
