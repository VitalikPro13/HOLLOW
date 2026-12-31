import 'dart:async';
import 'dart:convert';
import 'dart:developer' as developer;
import 'dart:io';
import 'dart:ui' as ui;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' as webrtc_helper;
import 'package:hollow/src/core/providers/custom_themes_provider.dart'
    show customThemesProvider;
import 'package:hollow/src/core/providers/channel_provider.dart'
    show selectedChannelProvider;
import 'package:hollow/src/core/providers/server_provider.dart'
    show selectedServerProvider;
import 'package:hollow/src/core/services/attachment_export.dart'
    show exportAttachmentTo;
import 'package:hollow/src/core/providers/display_scale_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart'
    show voiceChannelProvider;
import 'package:hollow/src/core/providers/settings_provider.dart'
    show
        inputThresholdDbProvider,
        inputThresholdEnabledProvider,
        voiceChainSettingsProvider;
import 'package:hollow/src/core/viewer_display.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/core/providers/overlay_mic_provider.dart';
import 'package:hollow/src/core/providers/profile_draft_provider.dart';
import 'package:hollow/src/core/providers/overlay_runtime_provider.dart';
import 'package:hollow/src/core/providers/overlay_settings_provider.dart';
import 'package:hollow/src/core/models/overlay_look.dart';
import 'package:hollow/src/core/services/image_pick.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/deep_link_service.dart';
import 'package:hollow/src/core/services/tray_service.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart'
    show fullscreenProvider;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage;
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/call/call_stage.dart' show CallFullscreenRoute;
import 'package:hollow/src/ui/chat/audio_message_bubble.dart'
    show AudioMessageBubble;
import 'package:hollow/src/ui/chat/chat_drop_zone.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart'
    show FileAttachmentWidget;
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/dialogs/mnemonic_dialog.dart' show RecoveryPhraseGrid;
import 'package:hollow/src/ui/chat/video_message_bubble.dart'
    show InlineVideoPlayer, VideoMessageBubble;
import 'package:video_player/video_player.dart' show VideoPlayer;
import 'package:vm_service/vm_service.dart' as vm;
import 'package:vm_service/vm_service_io.dart' as vm;
import 'package:hollow/src/ui/shop/hollowpack_import.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'probe_app_quit.dart';
import 'probe_audio_ops.dart';
import 'probe_dump.dart';
import 'probe_env.dart';
import 'probe_session_ops.dart';
import 'probe_setenv.dart';
import 'probe_targets.dart';

/// Executes probe steps. A step is a JSON object, so the same runner serves a
/// scenario file, an inline scenario, and the live command loop, and adding a
/// scenario never means rebuilding the app.
///
/// ## The ops
///
/// | op | args | does |
/// |---|---|---|
/// | `open_server` | `name` | clicks a server icon in the strip |
/// | `open_channel` | `name` | clicks a channel row in the sidebar |
/// | `tap` | `target`, `index` | primary click |
/// | `right_click` | `target`, `index` | secondary click (context menus) |
/// | `long_press` | `target`, `index` | long press (mobile-style actions) |
/// | `hover` | `target`, `index` | parks a mouse pointer on it (hover bars) |
/// | `hover_at` | same as `tap_at` | parks a mouse pointer on a POINT |
/// | `tap_at` | `x`,`y` or `of`+`align`+`dx`,`dy` | click a POINT, for empty space |
/// | `right_click_at` | same as `tap_at` | secondary click on a point |
/// | `enter_text` | `value`, `target` (default `field`) | types into a field |
/// | `key` | `value` (`escape`, `enter`, `tab`, ...) | one key press |
/// | `system_back` | | Android's back, as the OS hands it to the app |
/// | `scroll` | `target`, `dy`, `dx` | drags a scrollable |
/// | `wait` | `ms` or `frames` | pumps frames |
/// | `shot` | `name` | writes a PNG |
/// | `dump` | `name` | writes the navigation map + provider state |
/// | `expect_text` | `value` | fails unless the text is on screen |
/// | `expect_no_text` | `value` | fails when the text IS on screen |
/// | `expect_count` | `target`, `value` | fails unless the count matches |
/// | `look` | `filter`, `max` | what is on screen, IN the answer |
/// | `wait_for` | `target` or `gone`, `timeout_ms`, `count` | polls until it holds |
/// | `capture` | `as`, `target` or `from` | reads a value out of the app |
/// | `import_pack` | `path` | imports a `.hollowpack` into the running app |
/// | `kill_deposit` | `target`, `value` | parks a kill blob on the relay for a device |
/// | `attach_file` | `path` or `paths` | stages files on the composer, as a drop does |
/// | `arm_image_pick` | `path` | answers the next image pick with that file |
/// | `channel_rows` | `serverId`, `channelId`, `limit` | the DB behind a channel |
/// | `window_state` | `name`, `expect` | the OS window: fullscreen, style, rect |
/// | `focus_state` | | who owns the keyboard, in Flutter and in Win32 |
/// | `expect_window_same` | `name` | fails unless the window matches a snapshot |
/// | `zoom` | `value` (1.5 = 150%) | sets the interface zoom, not saved |
/// | `text_scale` | `value` (2.0 = 200%) | the OS text size as the app sees it |
/// | `overlay_listen` | `value` (`on`, `off`) | listening for the stream overlay |
/// | `overlay_server` | `value` (`on`, `off`) | the OBS overlay server; links in the dump |
/// | `overlay_look` | `value` (`set`, `clear`), `images`, `effects` | our own look from fixture files |
/// | `overlay_person` | `value` (`add`, `remove`), `master` | a person on our overlay |
/// | `share_frames` | `advancing_ms` | frames decoded per watched room share; with a window, fails unless each moved |
/// | `call_video` | `ms`, `grab` | the DM call's pictures: size, rate, the blur filter's reading; `grab` = a PNG of the received one |
/// | `log` | `message` | a note in the results |
/// | `quit` | | ends a live session |
///
/// The relay-session ops (`lifecycle`, `health`, `stream_*`, ...) are in
/// [SessionOps].
///
/// Targets use the [ProbeTargets] grammar. Any step may carry `"soft": true`
/// to record a failure and keep going, and a pointer step may carry
/// `"allowMiss": true` to skip the check that its click actually lands on the
/// widget it found (see [ProbeRunner._requireHittable]). A cleanup's `tap`
/// may carry `"ifPresent": true` (with `"soft": true`): nothing on screen to
/// tap is then a pass (leaving a call the run already ended). fleet.ps1
/// refuses it in `steps`.
///
/// Every string in a step is `${VAR}`-substituted before it runs, from values
/// captured by [captured] first and the environment second. That is what lets
/// a fleet scenario pull an invite link out of one instance and paste it into
/// another (see `scripts/fleet.ps1`).
class ProbeRunner {
  ProbeRunner({
    required this.tester,
    required this.outDir,
    required this.shotKey,
    required this.container,
    this.autoShot = false,
  });

  final WidgetTester tester;
  final String outDir;
  final GlobalKey shotKey;
  final ProviderContainer? container;
  late final ProbeAudioOps _audioOps = ProbeAudioOps(outDir);

  /// Screenshot after every step. On in the live loop, where looking at the
  /// result IS the point; off for scripts, which ask for shots by name.
  final bool autoShot;

  final List<Map<String, dynamic>> results = [];
  int _seq = 0;

  /// Values pulled out of the app by the `capture` op, substituted into later
  /// steps as `${NAME}`. In a fleet run the orchestrator also reads them out
  /// of the answer and substitutes them into the OTHER instance's steps, which
  /// is how an invite link crosses from one app to another.
  final Map<String, String> captured = {};

  /// Window shapes taken by `window_state`, compared later by
  /// `expect_window_same`. A fullscreen round trip that comes back 8px
  /// short, or without its resize border, looks identical in a screenshot.
  final Map<String, Map<String, Object?>> windowSnapshots = {};

  /// Which instance this is, when there is more than one (`UI_PROBE_PEER`).
  /// Stamped on every answer so a tail of several outboxes stays readable.
  final String? peer = probeEnv['UI_PROBE_PEER'];

  bool get failed => results.any((r) => r['ok'] == false);

  late final SessionOps _session = SessionOps(tester, container);

  // ---------------------------------------------------------------------------
  // Frames and pictures
  // ---------------------------------------------------------------------------

  /// Pumps [frames] frames.
  ///
  /// Never `pumpAndSettle`: the typing dots, ambient and GIF tickers are
  /// perpetual, so "wait until nothing animates" is a deadlock by
  /// construction.
  Future<void> settle({
    int frames = 30,
    Duration step = const Duration(milliseconds: 50),
  }) async {
    for (var i = 0; i < frames; i++) {
      await tester.pump(step);
    }
  }

  /// Writes a PNG of the current frame to `<outDir>/<name>.png`.
  ///
  /// Deliberately NOT `binding.takeScreenshot`: that goes through the
  /// integration_test plugin's `captureScreenshot` channel, which has no
  /// Windows desktop implementation and throws MissingPluginException.
  /// Painting the root RepaintBoundary works everywhere and needs no driver
  /// support. Platform views (WebRTC video surfaces) do not appear in the
  /// result, which is fine for chrome, menus and dialogs.
  /// [crops] names regions (`name` -> targets, or `{targets, pad}`) whose
  /// rects, in logical px of the shot, go to `<name>.crops.json` beside it,
  /// so a before|after sheet can cut the part that matters from each frame.
  Future<String?> shot(String name,
      {Map<String, dynamic>? crops, double ratio = 1.0}) async {
    final boundary =
        shotKey.currentContext?.findRenderObject() as RenderRepaintBoundary?;
    if (boundary == null) return null;
    final regions = crops == null ? null : _cropRects(boundary, crops);
    String? path;
    final trace = probeEnv['UI_PROBE_TRACE'] == '1';
    if (trace) debugPrint('[ui-probe] trace: shot $name -> toImage');
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: ratio);
      if (trace) debugPrint('[ui-probe] trace: shot $name <- toImage');
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final dir = Directory(outDir);
      if (!dir.existsSync()) dir.createSync(recursive: true);
      final file = File('$outDir/$name.png');
      file.writeAsBytesSync(data.buffer.asUint8List());
      if (regions != null) {
        File('$outDir/$name.crops.json').writeAsStringSync(jsonEncode({
          'ratio': ratio,
          'width': boundary.size.width,
          'height': boundary.size.height,
          'crops': regions,
        }));
      }
      path = file.path;
      debugPrint('[ui-probe] screenshot -> ${file.absolute.path}');
    });
    return path;
  }

  /// Each crop is the union of every on-stage match of its targets, padded
  /// and clamped to the shot; null when none of them is on screen.
  Map<String, List<double>?> _cropRects(
      RenderRepaintBoundary boundary, Map<String, dynamic> crops) {
    final out = <String, List<double>?>{};
    for (final entry in crops.entries) {
      final spec = entry.value;
      final targets = spec is Map ? spec['targets'] : spec;
      final pad = spec is Map ? (spec['pad'] as num?)?.toDouble() ?? 12 : 12.0;
      Rect? union;
      for (final target in (targets as List? ?? const [])) {
        for (final element in ProbeTargets.resolve('$target').evaluate()) {
          final box = element.renderObject;
          if (box is! RenderBox || !box.attached || !box.hasSize) continue;
          final global = MatrixUtils.transformRect(
              box.getTransformTo(null), Offset.zero & box.size);
          final rect = Rect.fromPoints(boundary.globalToLocal(global.topLeft),
              boundary.globalToLocal(global.bottomRight));
          union = union == null ? rect : union.expandToInclude(rect);
        }
      }
      if (union == null) {
        out[entry.key] = null;
        continue;
      }
      final r = union.inflate(pad).intersect(Offset.zero & boundary.size);
      out[entry.key] = [r.left, r.top, r.right, r.bottom];
    }
    return out;
  }

  Map<String, dynamic>? _crops(Map<String, dynamic> step) =>
      (step['crops'] as Map?)?.cast<String, dynamic>();

  double _ratio(Map<String, dynamic> step) =>
      (step['ratio'] as num?)?.toDouble() ?? 1.0;

  // ---------------------------------------------------------------------------
  // Script mode
  // ---------------------------------------------------------------------------

  /// Runs [steps] in order. Stops at the first hard failure; a step marked
  /// `"soft": true` records its failure and lets the rest run.
  Future<void> runScript(List<dynamic> steps) async {
    for (final raw in steps) {
      if (raw is! Map) {
        _record({'op': '?'}, false, 'step is not an object: $raw');
        break;
      }
      final step = raw.cast<String, dynamic>();
      final result = await runStep(step);
      if (result['ok'] == false && step['soft'] != true) {
        debugPrint('[ui-probe] stopping: step ${result['i']} failed');
        break;
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Live mode
  // ---------------------------------------------------------------------------

  /// Reads commands from `<outDir>/inbox.jsonl` as they are appended and
  /// answers into `outbox.jsonl`, so a session can drive the app one command
  /// at a time: write a command, look at the screenshot, decide the next one.
  ///
  /// Ends on `{"op":"quit"}` or after [idleTimeout] with no new command, so a
  /// forgotten session cannot hold the app open forever.
  Future<void> runLive({
    Duration idleTimeout = const Duration(minutes: 20),
  }) async {
    final inbox = File('$outDir/inbox.jsonl');
    if (!inbox.existsSync()) inbox.writeAsStringSync('');
    final outbox = File('$outDir/outbox.jsonl');
    outbox.writeAsStringSync('');

    _appendJson(outbox, {
      'op': 'ready',
      'ok': true,
      'message': 'live loop is listening on ${inbox.path}',
    });
    // A marker a shell can wait on without parsing anything.
    File('$outDir/live-ready').writeAsStringSync(
        DateTime.now().toIso8601String());
    debugPrint('[ui-probe] LIVE. append commands to ${inbox.absolute.path}');

    var consumed = 0;
    var lastActivity = DateTime.now();

    while (true) {
      final lines = inbox.existsSync() ? inbox.readAsLinesSync() : const [];
      var progressed = false;
      while (consumed < lines.length) {
        final line = lines[consumed].trim();
        if (line.isEmpty) {
          consumed++;
          continue;
        }
        Map<String, dynamic>? command;
        try {
          command = (jsonDecode(line) as Map).cast<String, dynamic>();
        } catch (e) {
          // The writer may be mid-append. Only the LAST line can be partial,
          // so wait for it to finish; anything earlier is genuinely malformed.
          if (consumed == lines.length - 1) break;
          consumed++;
          _appendJson(outbox, {'ok': false, 'message': 'bad JSON: $e', 'line': line});
          continue;
        }
        consumed++;
        progressed = true;
        final result = await runStep(command);
        _appendJson(outbox, result);
        if (command['op'] == 'quit') {
          debugPrint('[ui-probe] live loop: quit');
          return;
        }
      }

      if (progressed) lastActivity = DateTime.now();
      if (DateTime.now().difference(lastActivity) > idleTimeout) {
        debugPrint('[ui-probe] live loop: idle for ${idleTimeout.inMinutes}m, '
            'ending');
        _appendJson(outbox, {
          'op': 'timeout',
          'ok': true,
          'message': 'idle for ${idleTimeout.inMinutes} minutes',
        });
        return;
      }
      // Keep the app alive and animating while waiting for the next command.
      await settle(frames: 4, step: const Duration(milliseconds: 50));
    }
  }

  void _appendJson(File file, Map<String, dynamic> value) {
    file.writeAsStringSync('${jsonEncode(value)}\n', mode: FileMode.append);
  }

  // ---------------------------------------------------------------------------
  // One step
  // ---------------------------------------------------------------------------

  Future<Map<String, dynamic>> runStep(Map<String, dynamic> rawStep) async {
    final step = _substitute(rawStep).cast<String, dynamic>();
    final op = '${step['op']}';
    final started = DateTime.now();
    var ok = true;
    var message = '';
    final extra = <String, dynamic>{};

    try {
      message = await _dispatch(op, step, extra);
    } on _ProbeFailure catch (e) {
      ok = false;
      message = e.message;
    } catch (e, stack) {
      ok = false;
      message = '$e';
      debugPrint('[ui-probe] step "$op" threw: $e\n$stack');
    }

    final result = _record(step, ok, message, extra: extra);
    final index = result['i'];

    if (!ok) {
      // "Not found" on its own is not worth reading. Leave behind the picture
      // and the map of what WAS there, which is what names the mistake.
      result['shot'] = await shot('fail-$index-$op');
      await _safeDump('fail-$index');
    } else if (autoShot && _visualOp(op)) {
      result['shot'] = await shot('live-$index-$op');
    }
    result['ms'] = DateTime.now().difference(started).inMilliseconds;
    _rewriteResults();
    return result;
  }

  /// Ops worth an automatic screenshot. `dump`, `log` and `expect_*` change
  /// nothing, so a shot of them only duplicates the previous frame, and `shot`
  /// has already written one under the name that was asked for.
  bool _visualOp(String op) => !SessionOps.ops.contains(op) && !const {
        'arm_image_pick',
        'dump',
        'log',
        'shot',
        'capture',
        'look',
        'video_state',
        'share_frames',
        'call_video',
        'display',
        'audio_state',
        'window_state',
        'expect_window_same',
        'focus_state',
        'mem',
        'voice_pref',
        'export_attachment',
        'kill_deposit',
        'expect_text',
        'expect_no_text',
        'expect_count',
        'quit',
      }.contains(op);

  /// Puts a theme in use, so several are shot on the same app state:
  /// `{"op":"theme","value":"light"}`, `dark`, or a built-in's key (`b:plum`).
  Future<String> _theme(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('theme needs the provider container');
    final value = step['value'] as String? ?? 'dark';
    final themes = c.read(customThemesProvider.notifier);
    await (value.startsWith('b:')
        ? themes.use(value)
        : themes.useFixed(value == 'light' ? ThemeMode.light : ThemeMode.dark));
    await settle(frames: step['frames'] as int? ?? 20);
    return 'theme $value';
  }

  /// Memory census for leak soaks (#176): process RSS plus the Dart heap from
  /// this isolate's own VM service, so native growth = RSS minus Dart.
  /// `gc: true` (default) collects first; `classes: N` adds the top N Dart
  /// classes by retained bytes, the diff that names a Dart-side leak.
  Future<String> _mem(Map<String, dynamic> step) async {
    final rss = ProcessInfo.currentRss;
    final out = <String, Object?>{
      'rssMb': (rss / 1048576).toStringAsFixed(1),
      'maxRssMb': (ProcessInfo.maxRss / 1048576).toStringAsFixed(1),
    };
    final info = await developer.Service.getInfo();
    final ws = info.serverWebSocketUri;
    if (ws == null) {
      out['dart'] = 'no vm service';
      return 'mem ${jsonEncode(out)}';
    }
    final svc = await vm.vmServiceConnectUri(ws.toString());
    try {
      var used = 0, cap = 0, ext = 0;
      final top = <vm.ClassHeapStats>[];
      final topN = step['classes'] as int? ?? 0;
      final theVm = await svc.getVM();
      for (final iso in theVm.isolates ?? const <vm.IsolateRef>[]) {
        final prof =
            await svc.getAllocationProfile(iso.id!, gc: step['gc'] != false);
        used += prof.memoryUsage?.heapUsage ?? 0;
        cap += prof.memoryUsage?.heapCapacity ?? 0;
        ext += prof.memoryUsage?.externalUsage ?? 0;
        if (topN > 0) top.addAll(prof.members ?? const []);
      }
      out['heapUsedMb'] = (used / 1048576).toStringAsFixed(1);
      out['heapCapMb'] = (cap / 1048576).toStringAsFixed(1);
      out['externalMb'] = (ext / 1048576).toStringAsFixed(1);
      if (topN > 0) {
        top.sort((a, b) => (b.bytesCurrent ?? 0).compareTo(a.bytesCurrent ?? 0));
        out['classes'] = [
          for (final m in top.take(topN))
            '${m.classRef?.name}:${m.instancesCurrent}:${m.bytesCurrent}',
        ];
      }
    } finally {
      await svc.dispose();
    }
    final voice = container?.read(voiceChannelProvider.notifier).service;
    if (voice != null) out['voice'] = await voice.debugMediaCensus();
    return 'mem ${jsonEncode(out)}';
  }

  /// Median and 90th percentile of [values], one decimal.
  static Map<String, double> _spread(List<double> values) {
    if (values.isEmpty) return const {'median': -100, 'p90': -100};
    final sorted = [...values]..sort();
    double at(double q) =>
        (sorted[((sorted.length - 1) * q).round()] * 10).round() / 10;
    return {'median': at(0.5), 'p90': at(0.9)};
  }

  /// Drives the voice settings a soak cycles, through the same notifiers the
  /// Settings page writes: `{"op":"voice_pref","key":"noise_ai","value":true}`.
  /// Keys: noise_ai, noise_engine (auto|dpdfnet|rnnoise), ns_strength (0..1),
  /// enhance, enhance_dynamic (automatic level), gain_db,
  /// preset (default|natural|broadcast), chain (the whole settings JSON),
  /// input_threshold (bool), input_threshold_db (dBFS).
  Future<String> _voicePref(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('voice_pref needs the provider container');
    final key = '${step['key']}';
    final value = step['value'];
    final chain = c.read(voiceChainSettingsProvider.notifier);
    switch (key) {
      case 'noise_ai':
        await chain.edit((s) => s.copyWith(ns: s.ns.copyWith(on: value == true)));
      case 'noise_engine':
        final engine =
            NsEngine.values.where((e) => e.wire == '$value').firstOrNull;
        if (engine == null) {
          throw _ProbeFailure('voice_pref: noise_engine "$value" is not '
              'auto, dpdfnet or rnnoise (dfn3 went with chain v2)');
        }
        await chain.edit((s) => s.copyWith(ns: s.ns.copyWith(engine: engine)));
      case 'ns_strength':
        await chain.edit((s) => s.copyWith(
            ns: s.ns.copyWith(strength: (value as num).toDouble())));
      case 'enhance':
        await chain.edit((s) => s.withEnhancement(value == true));
      case 'enhance_dynamic':
        await chain.edit((s) =>
            s.copyWith(leveler: s.leveler.copyWith(on: value == true)));
      case 'gain_db':
        await chain.edit((s) => s.copyWith(gainDb: (value as num).toDouble()));
      case 'preset':
        await chain.applyPreset(VoicePreset.fromWire('$value'));
      case 'chain':
        await chain.set(value is String
            ? VoiceChainSettings.fromJsonString(value)
            : VoiceChainSettings.fromJson(value));
      case 'enhance_strength' || 'mic_gain':
        throw _ProbeFailure('voice_pref: "$key" is gone with chain v2 '
            '(use gain_db, ns_strength or chain)');
      case 'input_threshold':
        await c
            .read(inputThresholdEnabledProvider.notifier)
            .setEnabled(value == true);
      case 'input_threshold_db':
        await c
            .read(inputThresholdDbProvider.notifier)
            .setThreshold((value as num).toDouble());
      default:
        throw _ProbeFailure('voice_pref: unknown key "$key"');
    }
    await settle(frames: step['frames'] as int? ?? 4);
    return 'voice_pref $key=$value';
  }

  /// "Listen to my mic now" without the Settings tab: `on` starts the overlay
  /// server when it is off, then listening. The dump's `overlayMic` key says
  /// off, paused or listening.
  Future<String> _overlayListen(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('overlay_listen needs the provider container');
    if (step['value'] == 'on') {
      if (!c.read(overlayServerRunningProvider)) {
        await c.read(overlayServerProvider.notifier).setEnabled(true);
      }
      await c.read(overlayMicProvider.notifier).turnOn();
    } else {
      await c.read(overlayMicProvider.notifier).turnOff();
    }
    await settle(frames: step['frames'] as int? ?? 10);
    final s = c.read(overlayMicProvider);
    return 'overlay mic on=${s.on} listening=${s.listening}';
  }

  /// "Run the overlay for OBS". The answer and the dump's `overlay` key carry
  /// the links, so a runner can curl `/events` on this machine.
  Future<String> _overlayServer(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('overlay_server needs the provider container');
    final on = step['value'] == 'on';
    await c.read(overlayServerProvider.notifier).setEnabled(on);
    await settle(frames: step['frames'] as int? ?? 10);
    final s = c.read(overlayServerProvider);
    return 'overlay server running=${s.status.running} port=${s.status.port} '
        'room=${s.links?.room ?? '-'}';
  }

  /// Our own look: `set` processes each `images` entry (state name -> file
  /// path) and saves them with optional `effects` (manifest keys); `clear`
  /// saves an empty look.
  Future<String> _overlayLook(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('overlay_look needs the provider container');
    final own = c.read(overlayOwnProvider.notifier);
    var look = OverlayLook.empty();
    if (step['value'] != 'clear') {
      final images = (step['images'] as Map?)?.cast<String, dynamic>() ?? {};
      for (final e in images.entries) {
        final state = OverlayLookState.values.where((s) => s.name == e.key);
        if (state.isEmpty) throw _ProbeFailure('overlay_look: no state ${e.key}');
        final img = await own.processImage(e.value as String);
        look = look.withState(state.first, img.hash);
      }
      final effects = (step['effects'] as Map?)?.cast<String, dynamic>();
      if (effects != null) {
        look = look.copyWith(effects: OverlayEffects.fromMap(effects));
      }
    }
    final saved = await own.saveLook(look);
    await settle(frames: step['frames'] as int? ?? 10);
    return 'overlay look stamp=${saved.stamp} images=${saved.hashes.length}';
  }

  /// Adds or removes a person by `master` (a captured peer id).
  Future<String> _overlayPerson(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('overlay_person needs the provider container');
    final master = step['master'] as String?;
    if (master == null || master.isEmpty) {
      throw _ProbeFailure('overlay_person needs a master');
    }
    final people = c.read(overlayPeopleProvider.notifier);
    if (step['value'] == 'remove') {
      final removed = await people.remove(master);
      return 'overlay person removed=$removed';
    }
    final slot = await people.add(master);
    await settle(frames: step['frames'] as int? ?? 10);
    return 'overlay person slot=$slot';
  }

  /// The interface zoom for this run only: the state, never the saved setting,
  /// so a probe cannot leave a fixture zoomed.
  Future<String> _zoom(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('zoom needs the provider container');
    final value = (step['value'] as num?)?.toDouble() ?? kUiScaleDefault;
    c.read(uiScaleProvider.notifier).state = value;
    await settle(frames: step['frames'] as int? ?? 20);
    return 'zoom ${(value * 100).round()}%';
  }

  /// The chat text size for this run only, like [_zoom]: messages and the
  /// composer grow while the interface stays put.
  Future<String> _chatText(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) throw _ProbeFailure('chat_text needs the provider container');
    final value = (step['value'] as num?)?.toDouble() ?? kChatTextScaleDefault;
    c.read(chatTextScaleProvider.notifier).state = value;
    await settle(frames: step['frames'] as int? ?? 20);
    return 'chat text ${(value * 100).round()}%';
  }

  Future<String> _dispatch(
      String op, Map<String, dynamic> step, Map<String, dynamic> extra) async {
    switch (op) {
      case 'overlay_listen':
        return _overlayListen(step);

      case 'overlay_server':
        return _overlayServer(step);

      case 'overlay_look':
        return _overlayLook(step);

      case 'overlay_person':
        return _overlayPerson(step);

      case 'zoom':
        return _zoom(step);

      case 'text_scale':
        // The OS text size, as the platform reports it; 1 (or none) clears it.
        final value = (step['value'] as num?)?.toDouble() ?? 1.0;
        if (value == 1.0) {
          tester.platformDispatcher.clearTextScaleFactorTestValue();
        } else {
          tester.platformDispatcher.textScaleFactorTestValue = value;
        }
        await settle(frames: step['frames'] as int? ?? 20);
        return 'text scale x$value';

      case 'chat_text':
        return _chatText(step);

      case 'open_server':
        return _openServer('${step['name']}');

      case 'open_channel':
        final name = '${step['name']}';
        final finder = _finder(step, fallbackTarget: 'channel:$name');
        await tester.tap(finder, warnIfMissed: false);
        await settle(frames: step['frames'] as int? ?? 30);
        return 'opened channel "$name"';

      case 'tap':
        if (step['ifPresent'] == true) {
          // A cleanup's tap only: a check that may find nothing proves nothing.
          if (step['soft'] != true) {
            throw _ProbeFailure('"ifPresent" needs "soft": true (cleanups only)');
          }
          if (ProbeTargets.resolve('${step['target']}').evaluate().isEmpty) {
            return 'nothing to tap: ${step['target']}';
          }
        }
        final finder = _finder(step);
        _requireHittable(finder, step);
        await tester.tap(finder, warnIfMissed: false);
        await settle(frames: step['frames'] as int? ?? 25);
        return 'tapped ${step['target']}';

      case 'right_click':
        final finder = _finder(step);
        _requireHittable(finder, step);
        await tester.tap(finder,
            buttons: kSecondaryButton, warnIfMissed: false);
        await settle(frames: step['frames'] as int? ?? 25);
        return 'right-clicked ${step['target']}';

      case 'long_press':
        final finder = _finder(step);
        _requireHittable(finder, step);
        await tester.longPress(finder, warnIfMissed: false);
        await settle(frames: step['frames'] as int? ?? 25);
        return 'long-pressed ${step['target']}';

      case 'hold':
        // A press held for `ms` with a shot taken while still down, then let
        // go: what a hold-to-preview shows only while held (#159). `mouse`
        // presses the left button instead of a finger.
        final finder = _finder(step);
        _requireHittable(finder, step);
        final gesture = await tester.startGesture(tester.getCenter(finder),
            kind: step['mouse'] == true
                ? PointerDeviceKind.mouse
                : PointerDeviceKind.touch);
        await settle(frames: (step['ms'] as int? ?? 900) ~/ 50);
        final held = step['shot'] == null
            ? null
            : await shot('${step['shot']}',
                crops: _crops(step), ratio: _ratio(step));
        if (held != null) extra['shot'] = held;
        await gesture.up();
        await settle(frames: step['frames'] as int? ?? 25);
        return 'held ${step['target']}${held == null ? '' : ', wrote $held'}';

      case 'name_color':
        // Sets the profile draft's name colour field as if picked (#140): the
        // editor offers swatches and a hue bar only, and a reported colour
        // such as #C92222 is neither. Settings > Profile's Save then saves it.
        final host = _consumerElement();
        if (host == null) {
          throw _ProbeFailure('no ConsumerWidget is mounted to set it through');
        }
        (host as WidgetRef)
            .read(profileDraftProvider.notifier)
            .setNameColor('${step['field'] ?? ''}');
        await settle(frames: step['frames'] as int? ?? 20);
        return 'name colour ${step['field']}';

      case 'hover':
        final finder = _finder(step);
        await _hover(tester.getCenter(finder));
        await settle(frames: step['frames'] as int? ?? 25);
        return 'hovering ${step['target']}';

      case 'hover_at':
        final point = _point(step);
        await _hover(point);
        await settle(frames: step['frames'] as int? ?? 25);
        return 'hovering ${point.dx.round()},${point.dy.round()}';

      case 'system_back':
        // Android's back button or gesture, as the OS hands it to the app.
        await tester.binding.handlePopRoute();
        await settle(frames: step['frames'] as int? ?? 25);
        return 'system back';

      case 'drag_at':
        // A drag from a fixed point, for gestures that care where they start
        // (the iOS back swipe from the screen's left edge).
        final from = _point(step);
        final delta = Offset((step['dx'] as num?)?.toDouble() ?? 0,
            (step['dy'] as num?)?.toDouble() ?? 0);
        await tester.timedDragFrom(from, delta,
            Duration(milliseconds: step['duration_ms'] as int? ?? 400));
        await settle(frames: step['frames'] as int? ?? 25);
        return 'dragged from ${from.dx.round()},${from.dy.round()} by '
            '${delta.dx.round()},${delta.dy.round()}';

      case 'drag_shots':
        // A mouse drag from a point (`of` + `align` + `dx`/`dy`, or `x`/`y`)
        // in `steps` moves of `move_dx`/`move_dy`, a shot named `shot`-NN
        // after each, then let go: a scrollbar thumb drag frame by frame
        // (#158), where the list must follow the pointer one way.
        final from = _point(step);
        final move = Offset((step['move_dx'] as num?)?.toDouble() ?? 0,
            (step['move_dy'] as num?)?.toDouble() ?? 0);
        final steps = step['steps'] as int? ?? 10;
        final name = '${step['shot'] ?? 'drag'}';
        final drag = await tester.startGesture(from,
            kind: PointerDeviceKind.mouse);
        await settle(frames: 4);
        final shots = <String>[];
        for (var i = 0; i < steps; i++) {
          await drag.moveBy(move);
          await settle(frames: step['frames'] as int? ?? 6);
          final taken = await shot('$name-${'$i'.padLeft(2, '0')}',
              crops: _crops(step), ratio: _ratio(step));
          if (taken != null) shots.add(taken);
        }
        await drag.up();
        await settle(frames: 10);
        extra['shots'] = shots;
        return 'dragged from ${from.dx.round()},${from.dy.round()} in $steps '
            'moves of ${move.dx.round()},${move.dy.round()}';

      case 'frame_shots':
        return _frameShots(step, extra);

      case 'tap_at':
      case 'right_click_at':
        final point = _point(step);
        if (op == 'tap_at') {
          await tester.tapAt(point);
        } else {
          final gesture = await tester.startGesture(point,
              buttons: kSecondaryButton);
          await gesture.up();
        }
        await settle(frames: step['frames'] as int? ?? 25);
        return '$op at ${point.dx.round()},${point.dy.round()}';

      case 'enter_text':
        final finder = _finder(step, fallbackTarget: 'field');
        // The binding asks for the keyboard only when the field differs from
        // the one it last focused, so a field that lost focus since (a button
        // press) would take the text nowhere. Forget it, so the field is
        // focused again as a click would.
        tester.binding.focusedEditable = null;
        await tester.enterText(finder, '${step['value']}');
        await settle(frames: step['frames'] as int? ?? 10);
        return 'typed "${step['value']}"';

      case 'key':
        // What Enter does in a single-line field: the engine sends the
        // field's action, which a synthetic key event never produces.
        if (step['value'] == 'submit') {
          final name = '${step['action'] ?? 'done'}';
          final action = TextInputAction.values
              .where((a) => a.name == name)
              .firstOrNull;
          if (action == null) {
            throw _ProbeFailure('unknown action "$name". Known: '
                '${TextInputAction.values.map((a) => a.name).join(", ")}');
          }
          await tester.testTextInput.receiveAction(action);
          await settle(frames: step['frames'] as int? ?? 15);
          return 'submitted the focused field ($action)';
        }
        final parts = '${step['value']}'.split('+');
        final modifiers = [
          for (final m in parts.take(parts.length - 1)) _modifier(m),
        ];
        final key = _key(parts.last);
        final held = <LogicalKeyboardKey>[];
        final bool handled;
        try {
          for (final m in modifiers) {
            await tester.sendKeyDownEvent(m);
            held.add(m);
          }
          handled = await tester.sendKeyEvent(key);
        } finally {
          // A modifier left down would ride every later step of the run.
          for (final m in held.reversed) {
            await tester.sendKeyUpEvent(m);
          }
        }
        await settle(frames: step['frames'] as int? ?? 15);
        return 'pressed ${step['value']} (${handled ? 'handled' : 'unhandled'})';

      case 'ime':
        // What an input method sends the focused field: `value` as marked
        // text when `composing` is true, else as committed text.
        final text = '${step['value']}';
        tester.testTextInput.updateEditingValue(TextEditingValue(
          text: text,
          selection: TextSelection.collapsed(offset: text.length),
          composing: step['composing'] == true
              ? TextRange(start: 0, end: text.length)
              : TextRange.empty,
        ));
        await settle(frames: step['frames'] as int? ?? 10);
        return step['composing'] == true
            ? 'composing "$text"'
            : 'committed "$text"';

      case 'wheel':
        final finder = _finder(step);
        final dy = (step['dy'] as num?)?.toDouble() ?? -200;
        final dx = (step['dx'] as num?)?.toDouble() ?? 0;
        final at = tester.getCenter(finder);
        // A pointer SIGNAL, not a drag: a mouse wheel is what zooms an
        // InteractiveViewer, and a trackpad pan is a different event.
        await tester.sendEventToBinding(PointerScrollEvent(
          position: at,
          scrollDelta: Offset(dx, dy),
          kind: PointerDeviceKind.mouse,
        ));
        await settle(frames: step['frames'] as int? ?? 20);
        return 'wheeled ${step['target']} by $dx,$dy';

      case 'middle_hold':
        // Holds the middle mouse button at the target's centre, moves `dy`
        // and keeps holding for `ms` (#188), then lets go. One mouse at a
        // time: the hover pointer leaves first and comes back on next hover.
        final finder = _finder(step);
        final at = tester.getCenter(finder);
        await _hoverGesture?.removePointer();
        _hoverGesture = null;
        final g = await tester.createGesture(
            kind: PointerDeviceKind.mouse, buttons: kMiddleMouseButton);
        await g.addPointer(location: at);
        await g.down(at);
        await settle(frames: 2);
        await g.moveBy(Offset(0, (step['dy'] as num?)?.toDouble() ?? -120));
        final ms = step['ms'] as int? ?? 1000;
        final end = DateTime.now().add(Duration(milliseconds: ms));
        // `shot` names a capture taken half way through the hold (the anchor).
        final shotName = step['shot'] as String?;
        final shotAt = DateTime.now().add(Duration(milliseconds: ms ~/ 2));
        var shotTaken = shotName == null;
        while (DateTime.now().isBefore(end)) {
          await settle(frames: 1);
          if (!shotTaken && DateTime.now().isAfter(shotAt)) {
            shotTaken = true;
            extra['shot'] = await shot(shotName!, crops: _crops(step));
          }
        }
        await g.up();
        await g.removePointer();
        await settle(frames: step['frames'] as int? ?? 10);
        return 'middle held over ${step['target']} for $ms ms';

      case 'reveal':
        // Scrolls every scroller around the target until it is on screen,
        // for a control at the foot of a long page.
        final finder = _finder(step);
        await tester.ensureVisible(finder);
        await settle(frames: step['frames'] as int? ?? 20);
        return 'revealed ${step['target']}';

      case 'scroll':
        final finder = _finder(step);
        final dx = (step['dx'] as num?)?.toDouble() ?? 0;
        final dy = (step['dy'] as num?)?.toDouble() ?? -200;
        await tester.drag(finder, Offset(dx, dy), warnIfMissed: false);
        await settle(frames: step['frames'] as int? ?? 20);
        return 'scrolled ${step['target']} by $dx,$dy';

      case 'view':
        return _view(step);

      case 'theme':
        return _theme(step);

      case 'wait':
      case 'pump':
        final ms = step['ms'] as int?;
        final frames = step['frames'] as int? ?? (ms == null ? 30 : ms ~/ 50);
        await settle(frames: frames);
        return 'waited ${frames * 50}ms';

      case 'shot':
        final name = '${step['name'] ?? 'shot'}';
        final path =
            await shot(name, crops: _crops(step), ratio: _ratio(step));
        extra['shot'] = path;
        return path == null ? 'no boundary to paint' : 'wrote $path';

      case 'dump':
        final name = '${step['name'] ?? 'map'}';
        final map = await _safeDump(name);
        extra['overlays'] = map?['overlays'];
        return 'wrote map-$name.json and map-$name.md';

      case 'expect_text':
        final value = '${step['value']}';
        if (find.text(value, findRichText: true).evaluate().isNotEmpty) {
          return 'found "$value"';
        }
        if (find.textContaining(value, findRichText: true).evaluate().isNotEmpty) {
          return 'found "$value" (as a substring)';
        }
        throw _ProbeFailure('"$value" is not on screen');

      case 'expect_no_text':
        final value = '${step['value']}';
        final hits =
            find.textContaining(value, findRichText: true).evaluate().length;
        if (hits > 0) {
          throw _ProbeFailure('"$value" is still on screen ($hits matches)');
        }
        return '"$value" is gone';

      case 'expect_count':
        final target = '${step['target']}';
        final want = step['value'] as int? ?? 0;
        final got = ProbeTargets.resolve(target).evaluate().length;
        if (got != want) {
          throw _ProbeFailure('$target matched $got widgets, expected $want');
        }
        return '$target matched $got';

      case 'look':
        return _look(step);

      case 'hit':
        return _hitPath(_finder(step));

      case 'wait_for':
        return _waitFor(step);

      case 'capture':
        return _capture(step, extra);

      case 'answer_phrase':
        return _answerPhrase(step);

      case 'import_pack':
        return _importPack(step);

      case 'attach_file':
        return _attachFile(step);

      case 'arm_image_pick':
        return _armImagePick(step);

      case 'arm_file_pick':
        return _armFilePick(step);

      case 'channel_rows':
        return _channelRows(step);

      case 'window_state':
        return _windowState(step);

      case 'focus_state':
        return _focusState();

      case 'expect_window_same':
        return _expectWindowSame(step);

      case 'video_state':
        return _videoState(step);

      case 'audio_state':
        return _audioState(step);

      case 'webrtc_log':
        return _audioOps.webrtcLog();

      case 'capture_status':
        return _audioOps.captureStatus();

      case 'capture_record':
        return _audioOps.captureRecord(step);

      case 'mic_take':
        return _audioOps.micTake(step);

      case 'audio_device':
        final c = container;
        if (c == null) throw _ProbeFailure('audio_device needs the provider container');
        return _audioOps.audioDevice(c, step);

      case 'call_video':
        final seen = container;
        if (seen == null) throw _ProbeFailure('call_video needs the provider container');
        return _audioOps.callVideo(seen, step);

      case 'call_volume':
        final cv = container;
        if (cv == null) throw _ProbeFailure('call_volume needs the provider container');
        return _audioOps.callVolume(cv, step);

      case 'spawn':
        return _audioOps.spawn(step);

      case 'spawn_stop':
        return _audioOps.spawnStop(step);

      case 'share_frames':
        return _shareFrames(step);

      case 'display':
        // The display this peer's screen watches report, e.g. a small one
        // that rides a forwarder's low layer: {"op":"display","w":800,"h":450}.
        final w = step['w'] as int, h = step['h'] as int;
        debugLargestDisplay = (w, h);
        return 'display ${w}x$h';

      case 'mem':
        return _mem(step);

      case 'capture_level':
        // The capture processor's live readings (#160): levelDb, vad,
        // gateOpen, inputDb. With `ms`, polls that long and reports the
        // median and 90th percentile of inputDb and levelDb instead.
        final pollMs = step['ms'] as int?;
        if (pollMs == null) {
          return 'capture_level '
              '${jsonEncode(await webrtc_helper.Helper.getCaptureLevel())}';
        }
        final inputs = <double>[], levels = <double>[];
        final until = DateTime.now().add(Duration(milliseconds: pollMs));
        while (DateTime.now().isBefore(until)) {
          final r = await webrtc_helper.Helper.getCaptureLevel();
          inputs.add((r['inputDb'] as num?)?.toDouble() ?? -100);
          levels.add((r['levelDb'] as num?)?.toDouble() ?? -100);
          await Future<void>.delayed(const Duration(milliseconds: 50));
        }
        return 'capture_level_stats ${jsonEncode({
              'n': inputs.length,
              'inputDb': _spread(inputs),
              'levelDb': _spread(levels),
            })}';

      case 'mic_level':
        // The raw device level the Settings bar reads outside a call (#160),
        // per 10 ms chunk for `ms`: median and 90th percentile. Out of a call
        // only: it opens the mic itself.
        final chunks = <double>[];
        final meter = MicLevelCapture();
        await meter.start(onChunk: (_, db) => chunks.add(db));
        await Future<void>.delayed(
            Duration(milliseconds: step['ms'] as int? ?? 5000));
        await meter.stop();
        return 'mic_level ${jsonEncode({
              'n': chunks.length,
              'db': _spread(chunks),
            })}';

      case 'voice_pref':
        return _voicePref(step);

      case 'export_attachment':
        return _exportAttachment(step);

      case 'kill_deposit':
        return _killDeposit(step);

      case 'tray':
        return _tray(step);

      case 'deep_link':
        final url = step['value'] as String?;
        if (url == null) throw _ProbeFailure('deep_link needs a "value" (a link)');
        final app = container;
        if (app == null) throw _ProbeFailure('deep_link needs the app, not a widget page');
        // The probe never ran main(), so the service has no container yet.
        DeepLinkService.instance
          ..attachContainer(app)
          ..handleUrl(url);
        await settle(frames: 20);
        return 'deep link opened';

      case 'log':
        return '${step['message'] ?? ''}';

      case 'setenv':
        return probeSetEnv(step);

      case 'app_quit':
        return probeAppQuit();

      case 'quit':
        _session.dispose();
        return 'bye';

      default:
        if (SessionOps.ops.contains(op)) return _session.run(op, step, extra);
        throw _ProbeFailure('unknown op "$op"');
    }
  }

  // ---------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------

  /// Imports a `.hollowpack` through the app's own import path, so the probe
  /// exercises exactly what a drop or a file pick does.
  ///
  /// Deliberately NOT awaited: the import ends in a dialog, and
  /// `showHollowDialog` does not complete until that dialog is dismissed, so
  /// awaiting it would wedge the runner before the scenario could tap Done.
  Future<String> _importPack(Map<String, dynamic> step) async {
    final path = '${step['path'] ?? ''}';
    if (path.isEmpty) throw _ProbeFailure('import_pack needs a "path"');
    if (!File(path).existsSync()) {
      throw _ProbeFailure('no file at "$path"');
    }
    final host = _consumerElement();
    if (host == null) {
      throw _ProbeFailure('no ConsumerWidget is mounted to import through');
    }
    unawaited(
      importHollowpackAt(host, host as WidgetRef, path).catchError((Object e) {
        debugPrint('[ui-probe] import_pack failed: $e');
      }),
    );
    await settle(frames: step['frames'] as int? ?? 40);
    return 'imported $path';
  }

  /// Stages files on the open composer through the SAME callback a
  /// drag-and-drop lands on ([ChatDropZone.onFilesDropped]), so the probe
  /// exercises the pane's own staging, album cap, size confirmation and
  /// media-only rules. `path` stages one file, `paths` several (an album).
  ///
  /// Deliberately NOT `FilePicker`: the native picker is a modal owned by the
  /// OS, which a widget test can neither open nor answer.
  Future<String> _attachFile(Map<String, dynamic> step) async {
    final paths = [
      if (step['path'] != null) '${step['path']}',
      for (final p in (step['paths'] as List<dynamic>? ?? const [])) '$p',
    ].where((p) => p.isNotEmpty).toList();
    if (paths.isEmpty) throw _ProbeFailure('attach_file needs a "path" or "paths"');
    for (final path in paths) {
      if (!File(path).existsSync()) throw _ProbeFailure('no file at "$path"');
    }
    final zones = find.byType(ChatDropZone).evaluate();
    if (zones.isEmpty) {
      throw _ProbeFailure('no chat composer is open to attach a file to');
    }
    final zone = zones.first.widget as ChatDropZone;
    final files = [for (final path in paths) StagedAttachment.fromPath(path)];
    // Async on the pane side (it may await a confirmation dialog), so it is
    // fired and pumped rather than awaited.
    zone.onFilesDropped(files);
    await settle(frames: step['frames'] as int? ?? 30);
    return 'attached ${files.map((f) => '${f.name} (${f.sizeBytes} bytes)').join(', ')}';
  }

  /// Answers the NEXT image pick (emote or sticker upload) with this file.
  ///
  /// Deliberately NOT `FilePicker`: the native picker is a modal owned by the
  /// OS, which a widget test can neither open nor answer.
  Future<String> _armImagePick(Map<String, dynamic> step) async {
    final path = '${step['path'] ?? ''}';
    if (path.isEmpty) throw _ProbeFailure('arm_image_pick needs a "path"');
    final file = File(path);
    if (!file.existsSync()) throw _ProbeFailure('no file at "$path"');
    // Rust reads it by path, under its own size cap.
    debugArmedImagePick = () async => path;
    final name = path.split(RegExp(r'[\\/]')).last;
    return 'armed $name (${file.lengthSync()} bytes)';
  }

  /// Answers the NEXT file pick or save with `path`: Welcome's backup restore
  /// and Settings' backup export. The native picker is a modal owned by the OS,
  /// which a widget test can neither open nor answer.
  Future<String> _armFilePick(Map<String, dynamic> step) async {
    final path = '${step['path'] ?? ''}';
    if (path.isEmpty) throw _ProbeFailure('arm_file_pick needs a "path"');
    FilePicker.platform = _ProbeFilePicker(path, FilePicker.platform);
    return 'armed a file pick at $path';
  }

  /// Reads the channel's rows straight out of the local database, so a
  /// "nothing rendered" can be told apart from a "nothing arrived".
  ///
  /// Read-only, and only through FFI the app already calls: the messages, the
  /// files row behind each one, and what the server-scoped missing-file sweep
  /// would ask a peer for.
  Future<String> _channelRows(Map<String, dynamic> step) async {
    final probeContainer = container;
    if (probeContainer == null) {
      throw _ProbeFailure('channel_rows needs the provider container');
    }
    final serverId = '${step['serverId'] ?? ''}'.isNotEmpty
        ? '${step['serverId']}'
        : probeContainer.read(selectedServerProvider);
    final channelId = '${step['channelId'] ?? ''}'.isNotEmpty
        ? '${step['channelId']}'
        : probeContainer.read(selectedChannelProvider);
    if (serverId == null || channelId == null) {
      throw _ProbeFailure('no server or channel is open, and none was named');
    }
    final limit = step['limit'] as int? ?? 20;
    final lines = <String>['channel_rows $serverId / $channelId'];
    await tester.runAsync(() async {
      final rows = await storage.loadChannelMessages(
        serverId: serverId,
        channelId: channelId,
        limit: limit,
      );
      lines.add('messages: ${rows.length}');
      for (final row in rows) {
        final mid = row.messageId ?? '(no mid)';
        final body = row.text.replaceAll('\n', ' ');
        lines.add(
          'msg ${mid.length > 12 ? mid.substring(0, 12) : mid} '
          'ts=${row.timestamp} mine=${row.isMine} fileId=${row.fileId ?? "-"} '
          'text="${body.length > 60 ? '${body.substring(0, 60)}...' : body}"',
        );
        if (row.messageId == null) continue;
        final files = await storage.getFilesForMessage(
          messageId: row.messageId!,
        );
        for (final f in files) {
          lines.add(
            '  file ${f.fileId.length > 12 ? f.fileId.substring(0, 12) : f.fileId} '
            'name=${f.fileName} size=${f.sizeBytes} image=${f.isImage} '
            'chunks=${f.chunksReceived}/${f.chunkCount} '
            'completed=${f.completedAt ?? "-"} disk=${f.diskPath ?? "-"}',
          );
        }
        if (files.isEmpty && row.fileId != null) {
          lines.add('  file row MISSING for fileId ${row.fileId}');
        }
      }
      final missing = await storage.getMissingFileIdsForServer(
        serverId: serverId,
      );
      lines.add('missing for server: ${missing.length} ${missing.join(", ")}');
      // Files rows whose message row never arrived. They are invisible to the
      // loop above (it walks messages) and to the missing-file sweep (which is
      // message-driven too), and an orphan is exactly what a delivered header
      // with no delivered caption looks like in the database.
      final seen = rows.map((r) => r.messageId).whereType<String>().toSet();
      final orphans = (await storage.getIncompleteFiles()).where(
        (f) =>
            f.contextType == 'channel' &&
            f.contextId == '$serverId:$channelId' &&
            (f.messageId == null || !seen.contains(f.messageId)),
      );
      for (final f in orphans) {
        lines.add(
          'ORPHAN file ${f.fileId.length > 12 ? f.fileId.substring(0, 12) : f.fileId} '
          'name=${f.fileName} size=${f.sizeBytes} mid=${f.messageId ?? "-"} '
          'completed=${f.completedAt ?? "-"}',
        );
      }
    });
    return lines.join('\n');
  }

  /// What the first visible video bubble's player actually holds: whether the
  /// controller initialised, how long the clip is and where playback is.
  ///
  /// A screenshot cannot answer any of that - platform views do not paint into
  /// one - so a video that plays and a video that failed to open look the same
  /// in a picture. `timeout_ms` polls until a player is mounted AND initialised,
  /// which is what a gate wants after tapping play.
  Future<String> _videoState(Map<String, dynamic> step) async {
    final index = step['index'] as int? ?? 0;
    final ms = step['timeout_ms'] as int? ?? 0;
    final deadline = DateTime.now().add(Duration(milliseconds: ms));

    // The TEXTURE, not the inline player: the media viewer draws the texture
    // on its own and owns the transport, so only this widget is common to both
    // surfaces.
    String? describe({required bool requireInitialised}) {
      final players = find.byType(VideoPlayer).evaluate().toList();
      if (index >= players.length) return null;
      final controller = (players[index].widget as VideoPlayer).controller;
      final value = controller.value;
      if (requireInitialised && !value.isInitialized) return null;
      return 'video initialized=${value.isInitialized} '
          'durationMs=${value.duration.inMilliseconds} '
          'positionMs=${value.position.inMilliseconds} '
          'size=${value.size.width.round()}x${value.size.height.round()} '
          'playing=${value.isPlaying} buffering=${value.isBuffering} '
          'error=${value.errorDescription ?? "-"}';
    }

    var answer = describe(requireInitialised: ms > 0);
    while (answer == null && DateTime.now().isBefore(deadline)) {
      await settle(frames: 6, step: const Duration(milliseconds: 100));
      answer = describe(requireInitialised: true);
    }
    if (answer != null) return answer;

    final bubbles = find.byType(VideoMessageBubble).evaluate().length;
    final textures = find.byType(VideoPlayer).evaluate().length;
    final inline = find.byType(InlineVideoPlayer).evaluate().length;
    throw _ProbeFailure('no initialised video player at index $index '
        '($textures texture(s), $inline inline player(s), $bubbles video '
        'bubble(s) on screen). The texture only exists while something is '
        'playing, so tap the play control first.');
  }

  /// Frames decoded on every share we watch in a voice room. With
  /// `advancing_ms` it reads again after that long and fails unless every one
  /// moved: a frozen share keeps its last picture, so a screenshot (which
  /// leaves video out anyway) cannot tell (#194).
  Future<String> _shareFrames(Map<String, dynamic> step) async {
    final c = container;
    if (c == null) {
      throw _ProbeFailure('share_frames needs the provider container');
    }
    final vc = c.read(voiceChannelProvider.notifier);
    final watched =
        c.read(voiceChannelProvider).watchingScreenShares.toList()..sort();
    if (watched.isEmpty) throw _ProbeFailure('no share is being watched');
    Future<Map<String, int?>> read() async => {
          for (final origin in watched)
            origin: await vc.incomingShareFramesDecoded(origin),
        };
    final first = await read();
    final ms = step['advancing_ms'] as int? ?? 0;
    if (ms <= 0) return 'share frames ${jsonEncode(first)}';
    await settle(frames: ms ~/ 100, step: const Duration(milliseconds: 100));
    final second = await read();
    // No decoder at the first read is a share that started late (a forwarder
    // leg waits 2.5 s on a dry layer), not a stall, if frames came since.
    final stalled = [
      for (final origin in watched)
        if (second[origin] == null ||
            second[origin]! <= (first[origin] ?? 0))
          origin,
    ];
    final report = 'share frames before=${jsonEncode(first)} '
        'after=${jsonEncode(second)} over ${ms}ms';
    if (stalled.isNotEmpty) {
      throw _ProbeFailure('$report: stalled ${stalled.join(', ')}');
    }
    return report;
  }

  /// Whether a voice note is actually moving, read off the playing row itself:
  /// its scrubber carries the position and the duration in milliseconds, and
  /// the pause icon is the bubble's own answer to "am I playing".
  ///
  /// With `timeout_ms` the op only succeeds once the position has ADVANCED past
  /// its first reading, which is the difference between a player that started
  /// and a player that opened a source and sat there. A clip that runs out
  /// while polling counts: the row returns to its idle shape, and having seen
  /// it move is the proof.
  Future<String> _audioState(Map<String, dynamic> step) async {
    final index = step['index'] as int? ?? 0;
    final ms = step['timeout_ms'] as int? ?? 0;
    final deadline = DateTime.now().add(Duration(milliseconds: ms));

    List<int>? reading;
    String file = '';
    List<int>? read() {
      final bubbles = find.byType(AudioMessageBubble).evaluate().toList();
      if (index >= bubbles.length) return null;
      file = (bubbles[index].widget as AudioMessageBubble).attachment.fileName;
      Slider? scrubber;
      var playing = 0;
      void visit(Element element) {
        final widget = element.widget;
        if (widget is Slider) scrubber ??= widget;
        if (widget is Icon && widget.icon == LucideIcons.pause) playing = 1;
        element.visitChildren(visit);
      }

      bubbles[index].visitChildren(visit);
      final found = scrubber;
      if (found == null) return null;
      return [playing, found.value.round(), found.max.round()];
    }

    String describe(List<int> value, String note) =>
        'audio playing=${value[0] == 1} positionMs=${value[1]} '
        'durationMs=${value[2]} file=$file $note';

    reading = read();
    if (ms <= 0) {
      if (reading == null) {
        final bubbles = find.byType(AudioMessageBubble).evaluate().length;
        throw _ProbeFailure('no audio is playing ($bubbles audio bubble(s) on '
            'screen). The scrubber only exists while the bubble plays, so tap '
            'the play control first.');
      }
      return describe(reading, '');
    }

    var best = reading;
    while (DateTime.now().isBefore(deadline)) {
      await settle(frames: 4, step: const Duration(milliseconds: 100));
      final now = read();
      if (now == null) {
        if (best != null && best[1] > 0) {
          return describe(best, '(the clip finished while polling)');
        }
        continue;
      }
      if (best == null) {
        best = now;
        continue;
      }
      if (now[1] > best[1]) return describe(now, '(advanced from ${best[1]}ms)');
    }
    if (best == null) {
      final bubbles = find.byType(AudioMessageBubble).evaluate().length;
      throw _ProbeFailure('no audio ever started playing ($bubbles audio '
          'bubble(s) on screen)');
    }
    throw _ProbeFailure('${describe(best, "")} - the position never advanced');
  }

  static const List<String> _windowRectKeys = ['left', 'top', 'right', 'bottom'];
  static const List<String> _monitorRectKeys = [
    'monLeft',
    'monTop',
    'monRight',
    'monBottom',
  ];

  /// The OS window as the Windows runner sees it.
  ///
  /// Inside `tester.runAsync` because a platform-channel reply arrives on the
  /// real event loop, which the test zone's fake clock never pumps.
  Future<Map<String, Object?>?> _queryWindow() async {
    Map<String, Object?>? out;
    await tester.runAsync(() async {
      final raw = await const MethodChannel('hollow/window')
          .invokeMapMethod<String, Object?>('queryWindow');
      if (raw != null) out = Map<String, Object?>.of(raw);
    });
    return out;
  }

  String _rectOf(Map<String, Object?> q, List<String> keys) =>
      keys.map((k) => '${q[k] ?? '?'}').join(',');

  bool _matchesMonitor(Map<String, Object?> q) {
    for (final key in [..._windowRectKeys, ..._monitorRectKeys]) {
      if (q[key] == null) return false;
    }
    return _rectOf(q, _windowRectKeys) == _rectOf(q, _monitorRectKeys);
  }

  /// One action (`action`: tap, click, double_click or escape on `target`),
  /// then `count` frames `step_ms` apart, each painted to `<shot>-NN.png`:
  /// the frames a transition draws, which a shot after `settle` never sees
  /// (#170: a fullscreen enter or leave must draw no in-between frame). Every
  /// frame is painted first and encoded afterwards, so encoding does not
  /// stretch the gaps; `<shot>.frames.txt` lists each frame's view size,
  /// fullscreen flag and the fullscreen stage route's animation value.
  Future<String> _frameShots(
      Map<String, dynamic> step, Map<String, dynamic> extra) async {
    final name = '${step['shot'] ?? 'frame'}';
    final count = step['count'] as int? ?? 20;
    final gap = Duration(milliseconds: step['step_ms'] as int? ?? 8);
    final ratio = _ratio(step);
    final action = '${step['action'] ?? 'tap'}';
    switch (action) {
      case 'tap':
        final finder = _finder(step);
        _requireHittable(finder, step);
        await tester.tap(finder, warnIfMissed: false);
      case 'click':
      case 'double_click':
        final at = tester.getCenter(_finder(step));
        final first =
            await tester.startGesture(at, kind: PointerDeviceKind.mouse);
        await first.up();
        if (action == 'double_click') {
          await tester.pump(const Duration(milliseconds: 80));
          final second =
              await tester.startGesture(at, kind: PointerDeviceKind.mouse);
          await second.up();
        }
      case 'escape':
        await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      default:
        throw _ProbeFailure('frame_shots action "$action": tap, click, '
            'double_click or escape');
    }
    final boundary =
        shotKey.currentContext?.findRenderObject() as RenderRepaintBoundary?;
    if (boundary == null) throw _ProbeFailure('no boundary to paint');
    final images = <ui.Image>[];
    final lines = <String>[];
    final clock = Stopwatch()..start();
    for (var i = 0; i < count; i++) {
      await tester.pump(gap);
      final view = tester.view;
      final size = view.physicalSize / view.devicePixelRatio;
      final probeContainer = container;
      final full =
          probeContainer != null && probeContainer.exists(fullscreenProvider)
              ? '${probeContainer.read(fullscreenProvider)}'
              : '-';
      final stages = find
          .byType(CallFullscreenRoute, skipOffstage: false)
          .evaluate()
          .map((e) => ModalRoute.of(e)?.animation?.value.toStringAsFixed(2))
          .join(',');
      lines.add('${'$i'.padLeft(2, '0')} t=${clock.elapsedMilliseconds}ms '
          'size=${size.width.round()}x${size.height.round()} '
          'fullscreen=$full stage=${stages.isEmpty ? 'none' : stages}');
      await tester.runAsync(() async {
        images.add(await boundary.toImage(pixelRatio: ratio));
      });
    }
    final shots = <String>[];
    await tester.runAsync(() async {
      final dir = Directory(outDir);
      if (!dir.existsSync()) dir.createSync(recursive: true);
      for (var i = 0; i < images.length; i++) {
        final data =
            await images[i].toByteData(format: ui.ImageByteFormat.png);
        images[i].dispose();
        if (data == null) continue;
        final file = File('$outDir/$name-${'$i'.padLeft(2, '0')}.png');
        file.writeAsBytesSync(data.buffer.asUint8List());
        shots.add(file.path);
      }
      File('$outDir/$name.frames.txt').writeAsStringSync('${lines.join('\n')}\n');
    });
    extra['shots'] = shots;
    extra['frames'] = lines;
    return '$action then ${shots.length} frames ${gap.inMilliseconds}ms apart';
  }

  /// The window's fullscreen state, style and rect, plus what Dart believes.
  /// The native flag and the provider are printed side by side because a
  /// fullscreen the window never entered and a provider that missed it look
  /// the same from the app.
  Future<String> _windowState(Map<String, dynamic> step) async {
    if (!Platform.isWindows) return 'unsupported';
    final q = await _queryWindow();
    if (q == null) {
      throw _ProbeFailure('the hollow/window channel answered nothing');
    }
    final name = step['name'];
    if (name != null) windowSnapshots['$name'] = q;

    final probeContainer = container;
    final provider =
        probeContainer != null && probeContainer.exists(fullscreenProvider)
            ? '${probeContainer.read(fullscreenProvider)}'
            : '-';
    final line = 'fullscreen=${q['fullscreen']} provider=$provider '
        'zoomed=${q['zoomed']} thickFrame=${q['thickFrame']} '
        'rect=${_rectOf(q, _windowRectKeys)} '
        'monitor=${_rectOf(q, _monitorRectKeys)}';

    final want = step['expect'];
    if (want is Map) {
      final actual = <String, Object?>{
        'fullscreen': q['fullscreen'],
        'thickFrame': q['thickFrame'],
        'zoomed': q['zoomed'],
        'matchesMonitor': _matchesMonitor(q),
      };
      for (final entry in want.entries) {
        final field = '${entry.key}';
        if (!actual.containsKey(field)) {
          throw _ProbeFailure('window_state cannot check "$field" '
              '(known: ${actual.keys.join(', ')})');
        }
        if (actual[field] != entry.value) {
          throw _ProbeFailure(
              '$field is ${actual[field]}, expected ${entry.value}  ($line)');
        }
      }
    }
    return line;
  }

  /// Who owns the keyboard, on both sides of the embedder.
  ///
  /// `FocusManager._handleKeyMessage` returns early when `primaryFocus` is
  /// null, so a dropped focus makes every focus-routed shortcut (Escape into a
  /// dialog, every `Shortcuts` binding) silently do nothing, while a
  /// HardwareKeyboard handler like F11 keeps working. That asymmetry is what
  /// this op exists to tell apart.
  Future<String> _focusState() async {
    final focus = FocusManager.instance;
    final primary = focus.primaryFocus;
    final label = primary == null
        ? 'none'
        : '${primary.debugLabel ?? primary.runtimeType}'
            '${primary.hasPrimaryFocus ? '' : ' (not primary)'}';
    // Which ROUTE owns the focused node decides whether Escape reaches a
    // dialog at all: `DismissIntent` is looked up from the focused node's
    // context, so focus left behind in the route underneath finds that route's
    // disabled action instead of the dialog's.
    final ctx = primary?.context;
    final route = ctx == null ? null : ModalRoute.of(ctx);
    var native = '';
    if (Platform.isWindows) {
      final q = await _queryWindow();
      native = ' nativeFocused=${q?['focused']} foreground=${q?['foreground']}';
    }
    return 'primaryFocus=$label '
        'route=${route?.runtimeType ?? 'none'} '
        'routeIsCurrent=${route?.isCurrent} '
        'rootScopeHasFocus=${focus.rootScope.hasFocus}$native';
  }

  /// Whether the window came back to a shape taken earlier. This is the check
  /// the "squished on restore" bug fails.
  Future<String> _expectWindowSame(Map<String, dynamic> step) async {
    if (!Platform.isWindows) return 'unsupported';
    final name = '${step['name'] ?? ''}';
    final before = windowSnapshots[name];
    if (before == null) {
      throw _ProbeFailure('no window snapshot named "$name" (take one with '
          '{"op":"window_state","name":"$name"})');
    }
    final now = await _queryWindow();
    if (now == null) {
      throw _ProbeFailure('the hollow/window channel answered nothing');
    }
    const fields = [
      'left',
      'top',
      'right',
      'bottom',
      'thickFrame',
      'maximizeBox',
      'zoomed',
      'fullscreen',
    ];
    final drifted = <String>[];
    for (final field in fields) {
      if (before[field] != now[field]) {
        drifted.add('$field ${before[field]} to ${now[field]}');
      }
    }
    if (drifted.isNotEmpty) {
      throw _ProbeFailure(
          'the window did not come back to "$name": ${drifted.join(', ')}');
    }
    return 'window matches "$name" (rect=${_rectOf(now, _windowRectKeys)} '
        'thickFrame=${now['thickFrame']} zoomed=${now['zoomed']})';
  }

  /// Saves an attachment out through the app's OWN export path
  /// ([exportAttachmentTo]), which is the only thing that turns a protected
  /// file back into a plaintext copy.
  ///
  /// The attachment is named the way a user sees it (`file`), and its disk path
  /// comes from the card on screen, falling back to the file row. An explicit
  /// `path` skips the lookup.
  Future<String> _exportAttachment(Map<String, dynamic> step) async {
    final dest = '${step['dest'] ?? ''}';
    if (dest.isEmpty) throw _ProbeFailure('export_attachment needs a "dest"');

    var diskPath = '${step['path'] ?? ''}';
    var label = diskPath;
    if (diskPath.isEmpty) {
      final wanted = '${step['file'] ?? ''}';
      if (wanted.isEmpty) {
        throw _ProbeFailure('export_attachment needs a "file" or a "path"');
      }
      final cards = find
          .byType(FileAttachmentWidget)
          .evaluate()
          .map((element) => (element.widget as FileAttachmentWidget).attachment)
          .toList();
      final matches = cards
          .where((a) => a.fileName == wanted || a.fileName.contains(wanted))
          .toList();
      if (matches.isEmpty) {
        final names = cards.map((a) => a.fileName).join(', ');
        throw _ProbeFailure('no attachment named "$wanted" on screen. '
            'Visible: ${names.isEmpty ? "(none)" : names}');
      }
      final attachment = matches[step['index'] as int? ?? 0];
      label = attachment.fileName;
      diskPath = attachment.diskPath ?? '';
      if (diskPath.isEmpty) {
        final row = await tester.runAsync(
            () => storage.getFileMetadata(fileId: attachment.fileId));
        diskPath = row?.diskPath ?? '';
      }
      if (diskPath.isEmpty) {
        throw _ProbeFailure('"$label" has no bytes on disk to export');
      }
    }

    // Real I/O over FFI, so it runs outside the test's fake async.
    await tester.runAsync(() => exportAttachmentTo(diskPath, dest));
    final written = File(dest);
    if (!written.existsSync()) {
      throw _ProbeFailure('the export reported success but wrote nothing to '
          '$dest');
    }
    return 'exported $label from $diskPath to $dest '
        '(${written.lengthSync()} bytes)';
  }

  /// Parks an opaque kill blob on the relay for one device id, which is what
  /// the relay-restart journey needs to prove the list survives a restart and
  /// reaches a peer that was closed when it was deposited.
  ///
  /// `target` is a DEVICE id (`devicePeerId` in the dump, not `peerId`) and
  /// `value` is the base64 blob. The relay stores it opaquely, so a journey can
  /// deposit a blob the receiver will reject and still observe the delivery.
  Future<String> _killDeposit(Map<String, dynamic> step) async {
    final target = '${step['target'] ?? ''}';
    final blob = '${step['value'] ?? ''}';
    if (target.isEmpty) throw _ProbeFailure('kill_deposit needs a "target"');
    if (blob.isEmpty) throw _ProbeFailure('kill_deposit needs a "value"');
    final issuedAtMs = (step['issued_at_ms'] as num?)?.toInt() ??
        DateTime.now().millisecondsSinceEpoch;

    // Real FFI, so it runs outside the test's fake async.
    await tester.runAsync(() => network_api.depositKillSignal(
          targets: [target],
          issuedAtMs: issuedAtMs,
          blob: blob,
        ));
    return 'deposited a kill blob for $target';
  }

  /// A mounted `ConsumerWidget`/`ConsumerStatefulWidget` element, which is
  /// both a [BuildContext] and a [WidgetRef]. Searched from the app's
  /// Navigator down, so whatever is handed it can push a dialog and toast.
  Element? _consumerElement() {
    Element? found;
    void visit(Element el) {
      if (found != null) return;
      if (el is WidgetRef) {
        found = el;
        return;
      }
      el.visitChildren(visit);
    }

    final navContext = hollowNavigatorKey.currentContext;
    if (navContext is Element) visit(navContext);
    if (found == null) {
      final root = WidgetsBinding.instance.rootElement;
      if (root != null) visit(root);
    }
    return found;
  }

  /// Resolves a step's target, failing with what the screen DOES hold rather
  /// than with a bare "not found".
  Finder _finder(Map<String, dynamic> step, {String? fallbackTarget}) {
    final target = (step['target'] as String?) ?? fallbackTarget;
    if (target == null) {
      throw _ProbeFailure('step needs a "target"');
    }
    final finder = ProbeTargets.resolve(target);
    final count = finder.evaluate().length;
    if (count == 0) {
      throw _ProbeFailure('nothing matches "$target".\n${_nearby(target)}');
    }
    final index = step['index'] as int?;
    if (index != null) {
      if (index >= count) {
        throw _ProbeFailure('"$target" matched $count widgets, no index $index');
      }
      return finder.at(index);
    }
    // No index given and several matches: the first one a finger could
    // actually reach. The mobile shell keeps every tab mounted (faded out and
    // ignoring pointers), so a friend's name exists once per tab at nearly
    // the same coordinates, and tree order says nothing about which one is
    // showing. An explicit index stays literal.
    if (count > 1) {
      for (var i = 0; i < count; i++) {
        if (_hitBlockers(finder.at(i)) == null) return finder.at(i);
      }
    }
    return finder.first;
  }

  /// What a failed target might have meant: the visible text and labels that
  /// are actually there, so the next attempt is informed rather than another
  /// guess.
  String _nearby(String target) {
    final value = target.contains(':') ? target.split(':').last : target;
    final texts = tester
        .widgetList<Text>(find.byType(Text))
        .map((t) => t.data ?? '')
        .where((s) => s.trim().isNotEmpty)
        .toSet()
        .toList()
      ..sort();
    final close = texts
        .where((t) => t.toLowerCase().contains(value.toLowerCase()))
        .toList();
    final buffer = StringBuffer();
    if (close.isNotEmpty) {
      buffer.writeln('Text containing "$value": ${close.join(" | ")}');
    }
    final shown = texts.take(60).toList();
    buffer.write('Visible text (${texts.length}): ${shown.join(" | ")}'
        '${texts.length > shown.length ? " ..." : ""}');
    return buffer.toString();
  }

  /// What is on screen right now, as the answer's message.
  ///
  /// The same list `dump` writes to disk, filtered to the things a step can
  /// actually address and small enough to read in a terminal. `dump` is still
  /// the right tool for a real diagnosis - it carries the provider state and
  /// the layout outline - but most of the time the only question is "what do I
  /// click next", and answering that by writing a file and then reading and
  /// grepping it costs a whole extra round trip. Batch it after the step that
  /// changed the screen: `[{"op":"tap",...},{"op":"look"}]`.
  ///
  /// `filter` narrows to targets or labels containing a substring; `max` caps
  /// the control list (default 45).
  /// Resizes the FRAMEWORK viewport, which is what "the user maximized the
  /// window" looks like to every widget: MediaQuery changes, the tree relays
  /// out, and anything that captured a coordinate at open time (an anchored
  /// popup) has to notice. The OS window is left alone deliberately — driving
  /// window_manager against a window the probe never took through main()'s
  /// setAsFrameless dance takes the whole process down with no Dart error.
  Future<String> _view(Map<String, dynamic> step) async {
    final frames = step['frames'] as int? ?? 25;
    if (step['reset'] == true) {
      tester.view.resetPhysicalSize();
      await settle(frames: frames);
      return 'view reset';
    }
    final width = (step['width'] as num?)?.toDouble();
    final height = (step['height'] as num?)?.toDouble();
    if (width == null || height == null) {
      throw _ProbeFailure('view needs "width" and "height", or "reset": true');
    }
    final dpr = tester.view.devicePixelRatio;
    tester.view.physicalSize = Size(width * dpr, height * dpr);
    await settle(frames: frames);
    return 'view is ${width.round()}x${height.round()} logical';
  }

  Future<String> _look(Map<String, dynamic> step) async {
    final filter = (step['filter'] as String?)?.toLowerCase();
    final max = step['max'] as int? ?? 45;
    final entries =
        ProbeDump.collect(tester, tester.view.physicalSize / tester.view.devicePixelRatio);

    // The kinds a step can act on. `text` is handled separately because half
    // the app's rows ARE their label; `keyed` and `surface` are out because
    // there are hundreds of them and a scenario almost never wants one.
    const actionable = {
      'semantics', 'pressable', 'button', 'field', 'input', 'tooltip', 'icon',
    };
    final controls = <String>[];
    final texts = <String>[];
    for (final entry in entries) {
      final target = entry['target'] as String?;
      if (target == null || target.isEmpty) continue;
      final label = '${entry['label'] ?? ''}';
      if (filter != null &&
          !target.toLowerCase().contains(filter) &&
          !label.toLowerCase().contains(filter)) {
        continue;
      }
      final kind = '${entry['kind']}';
      final count = entry['matches'] as int? ?? 1;
      final line = count > 1 ? '$target  x$count' : target;
      if (actionable.contains(kind)) {
        if (!controls.contains(line)) controls.add(line);
      } else if (kind == 'text') {
        if (!texts.contains(label) && label.trim().isNotEmpty) texts.add(label);
      }
    }

    final overlays = _overlaySummary();
    final buffer = StringBuffer();
    buffer.writeln(overlays['dialog'] == true
        ? 'dialog OPEN'
        : 'no dialog');
    final rows = overlays['menuRows'] as List?;
    if (rows != null && rows.isNotEmpty) {
      buffer.writeln('menu: ${rows.join(" | ")}');
    }
    buffer.writeln('controls (${controls.length}'
        '${controls.length > max ? ', first $max' : ''}):');
    for (final line in controls.take(max)) {
      buffer.writeln('  $line');
    }
    if (texts.isNotEmpty) {
      buffer.write('text (${texts.length}): ${texts.take(60).join(" | ")}');
    }
    return buffer.toString().trimRight();
  }

  /// Polls until a condition holds, instead of guessing a fixed wait.
  ///
  /// A fixed `wait` is fine when one app talks to itself. Put a relay round
  /// trip in the middle and it becomes a coin flip: too short and it fails on
  /// a slow run, too long and every scenario crawls. This is the op that makes
  /// a fleet suite trustworthy rather than flaky.
  ///
  /// * `target` — wait until it is on screen
  /// * `gone` — wait until it is NOT on screen
  /// * `count` — with `target`, wait until it matches exactly that many
  ///
  /// Note "gone" means BECAME absent: it returns the moment the condition
  /// holds, so it proves a disappearance, not a permanent absence. To assert
  /// something never shows up, `wait` a fixed time and then `expect_no_text`.
  Future<String> _waitFor(Map<String, dynamic> step) async {
    if (step['provider'] != null) return _waitForProvider(step);
    final target = step['target'] as String?;
    final gone = step['gone'] as String? ?? step['absent'] as String?;
    if (target == null && gone == null) {
      throw _ProbeFailure('wait_for needs a "target", a "gone" or a "provider"');
    }
    final want = step['count'] as int?;
    final timeout = Duration(milliseconds: step['timeout_ms'] as int? ?? 15000);
    final spec = target ?? gone!;
    final started = DateTime.now();
    var polls = 0;
    var last = -1;

    while (true) {
      polls++;
      last = ProbeTargets.resolve(spec).evaluate().length;
      final held = gone != null
          ? last == 0
          : (want == null ? last > 0 : last == want);
      if (held) {
        final ms = DateTime.now().difference(started).inMilliseconds;
        return gone != null
            ? '"$gone" went away after ${ms}ms ($polls polls)'
            : '"$target" appeared after ${ms}ms ($polls polls, $last match'
                '${last == 1 ? '' : 'es'})';
      }
      if (DateTime.now().difference(started) >= timeout) break;
      // ~200ms per poll: fast enough to feel immediate, slow enough that a
      // 30s wait is 150 finder evaluations rather than thousands.
      await settle(frames: 4, step: const Duration(milliseconds: 50));
    }

    final ms = DateTime.now().difference(started).inMilliseconds;
    if (gone != null) {
      throw _ProbeFailure('"$gone" was still on screen after ${ms}ms '
          '($last matches).');
    }
    throw _ProbeFailure(
        '"$target" did not ${want == null ? 'appear' : 'reach $want matches'} '
        'within ${ms}ms (last count $last).\n${_nearby(target!)}');
  }

  /// `wait_for` on app STATE rather than on the screen: polls one key of the
  /// dump's provider snapshot until it `equals` a value or `matches` a regex.
  ///
  /// Built for "is this instance connected yet": the desktop shell prints
  /// `Connected` on its Home tab, the mobile shell prints nothing and paints a
  /// bar, and the provider behind both is the same. The same call therefore
  /// serves every platform, and it is the stronger check anyway, because the
  /// screen only ever shows a rendering of the state.
  Future<String> _waitForProvider(Map<String, dynamic> step) async {
    final key = '${step['provider']}';
    final equals = step['equals'];
    final pattern = step['matches'] as String?;
    if (equals == null && pattern == null) {
      throw _ProbeFailure('wait_for on a provider needs "equals" or "matches"');
    }
    final regex = pattern == null ? null : RegExp(pattern);
    final timeout = Duration(milliseconds: step['timeout_ms'] as int? ?? 15000);
    final started = DateTime.now();
    var polls = 0;
    String last = 'null';
    while (true) {
      polls++;
      final held = ProbeDump.providerSnapshot(container)[key];
      last = held == null ? 'null' : (held is String ? held : jsonEncode(held));
      final ok = regex != null ? regex.hasMatch(last) : last == '$equals';
      if (ok) {
        final ms = DateTime.now().difference(started).inMilliseconds;
        return 'provider $key = "$last" after ${ms}ms ($polls polls)';
      }
      if (DateTime.now().difference(started) >= timeout) break;
      await settle(frames: 4, step: const Duration(milliseconds: 50));
    }
    final ms = DateTime.now().difference(started).inMilliseconds;
    final known = ProbeDump.providerSnapshot(container).keys.toList()..sort();
    throw _ProbeFailure('provider $key never '
        '${regex != null ? 'matched /$pattern/' : 'equalled "$equals"'} '
        'within ${ms}ms (last value "$last"). Readable: ${known.join(", ")}');
  }

  /// Clicks a tray menu item (`value` = its key, e.g. `leave`) through the
  /// tray's own handler, which input injection cannot reach.
  Future<String> _tray(Map<String, dynamic> step) async {
    final key = step['value'] as String?;
    if (key == null) throw _ProbeFailure('tray needs a "value" (a menu key)');
    final app = container;
    if (app == null) throw _ProbeFailure('tray needs the app, not a widget page');
    TrayService.instance
      ..debugAttach(app, showWindow: () async {})
      ..handleMenuKey(key);
    await settle(frames: 20);
    return 'tray $key clicked';
  }

  /// Reads a value out of the app and remembers it as `${as}`.
  ///
  /// * `target` (default) — the text of the matched widget and its subtree
  /// * `from: "provider"` + `key` — a value from the dump's provider snapshot
  /// * `from: "clipboard"` — whatever the app last copied
  /// * `regex` — narrows the value to the first capture group
  ///
  /// The value also comes back in the answer, which is how a fleet run moves
  /// an invite link from the instance that generated it to the one that has
  /// to paste it.
  Future<String> _capture(
      Map<String, dynamic> step, Map<String, dynamic> extra) async {
    final name = step['as'] as String?;
    if (name == null) throw _ProbeFailure('capture needs an "as"');
    final from = '${step['from'] ?? 'widget'}';

    String value;
    if (from == 'provider') {
      // The same snapshot the dump prints, so anything readable there is
      // capturable here: `peerId` (this instance's identity, which is how a
      // friend request finds it), `selectedChannel`, `connection`, and the
      // rest. Reading state beats reading the screen whenever the screen only
      // shows a truncated form of it.
      final key = step['key'] as String?;
      if (key == null) {
        throw _ProbeFailure('capture from a provider needs a "key"');
      }
      await ProbeDump.warmDeviceId(tester);
      final snapshot = ProbeDump.providerSnapshot(container);
      final held = snapshot[key];
      if (held == null) {
        final known = snapshot.keys.toList()..sort();
        throw _ProbeFailure('no provider value "$key". '
            'Readable now: ${known.join(", ")}');
      }
      value = held is String ? held : jsonEncode(held);
    } else if (from == 'count') {
      // How MANY widgets a target matches, as a value a script can branch on.
      // Two stacked dialogs each carry a Cancel, and only the topmost one may
      // be tapped, so the index a step needs is not knowable when it is
      // written.
      value = '${ProbeTargets.resolve('${step['target']}').evaluate().length}';
    } else if (from == 'phrase') {
      // The words the recovery phrase dialog is showing: Hollow keeps no copy
      // once it is confirmed, so this is the only moment a run can learn it.
      final grid = find.byType(RecoveryPhraseGrid);
      if (grid.evaluate().isEmpty) {
        throw _ProbeFailure('no recovery phrase is on screen');
      }
      value = tester.widget<RecoveryPhraseGrid>(grid.first).mnemonic;
    } else if (from == 'clipboard') {
      final data = await tester.runAsync(
          () => Clipboard.getData(Clipboard.kTextPlain));
      value = data?.text ?? '';
      if (value.isEmpty) {
        throw _ProbeFailure('the clipboard is empty (or unreadable from the '
            'test binding). Capture from a widget instead.');
      }
    } else {
      final finder = _finder(step);
      value = _textOf(finder);
      if (value.isEmpty) {
        throw _ProbeFailure(
            '"${step['target']}" holds no text to capture.\n'
            '${_nearby('${step['target']}')}');
      }
    }

    final pattern = step['regex'] as String?;
    if (pattern != null) {
      final match = RegExp(pattern).firstMatch(value);
      if (match == null) {
        throw _ProbeFailure('regex "$pattern" does not match "$value"');
      }
      value = match.groupCount >= 1 ? (match.group(1) ?? '') : match.group(0)!;
    }

    captured[name] = value;
    extra['captured'] = {name: value};
    extra['value'] = value;
    return 'captured $name = "$value"';
  }

  /// Types back the words "Check your copy" asks for, taking them from the
  /// phrase in `value`: `{"op":"answer_phrase","value":"${PHRASE}"}`.
  Future<String> _answerPhrase(Map<String, dynamic> step) async {
    final words = '${step['value'] ?? ''}'.trim().split(RegExp(r'\s+'));
    final dialog = find.byType(HollowDialog).last;
    final asked = <int>[];
    for (final e in find
        .descendant(of: dialog, matching: find.byType(Text))
        .evaluate()) {
      final m = RegExp(r'^Word (\d+)$').firstMatch((e.widget as Text).data ?? '');
      if (m != null) asked.add(int.parse(m.group(1)!));
    }
    final fields = find.descendant(of: dialog, matching: find.byType(EditableText));
    if (asked.isEmpty || fields.evaluate().length != asked.length) {
      throw _ProbeFailure('the phrase check is not on screen '
          '(${asked.length} words asked, ${fields.evaluate().length} fields)');
    }
    for (var i = 0; i < asked.length; i++) {
      if (asked[i] > words.length) {
        throw _ProbeFailure('word ${asked[i]} asked, the phrase has ${words.length}');
      }
      await tester.enterText(fields.at(i), words[asked[i] - 1]);
      await settle(frames: 5);
    }
    return 'answered words ${asked.join(', ')}';
  }

  /// All the text a widget carries, itself or anywhere below it.
  String _textOf(Finder finder) {
    String? direct(Widget widget) {
      if (widget is Text) return widget.data ?? widget.textSpan?.toPlainText();
      if (widget is SelectableText) {
        return widget.data ?? widget.textSpan?.toPlainText();
      }
      if (widget is EditableText) return widget.controller.text;
      if (widget is TextField) return widget.controller?.text;
      return null;
    }

    final self = direct(finder.evaluate().first.widget);
    if (self != null && self.isNotEmpty) return self;

    final parts = <String>[];
    for (final element in find
        .descendant(of: finder, matching: find.byWidgetPredicate((_) => true))
        .evaluate()) {
      final text = direct(element.widget);
      if (text != null && text.trim().isNotEmpty && !parts.contains(text)) {
        parts.add(text);
      }
    }
    return parts.join('\n');
  }

  /// Replaces `${NAME}` in every string of a step, from [captured] first and
  /// the environment second. An unknown name is left alone, so a literal
  /// `${...}` in a message survives rather than turning into an empty string.
  dynamic _substitute(dynamic value) {
    if (value is String) {
      return value.replaceAllMapped(RegExp(r'\$\{(\w+)\}'), (match) {
        final name = match.group(1)!;
        return captured[name] ??
            probeEnv[name] ??
            probeEnv['UI_PROBE_$name'] ??
            match.group(0)!;
      });
    }
    if (value is Map) {
      return {for (final e in value.entries) e.key: _substitute(e.value)};
    }
    if (value is List) return value.map(_substitute).toList();
    return value;
  }

  /// Parks a mouse pointer at [point] and leaves it there.
  ///
  /// The message action bar, tooltips and every hover state only exist while a
  /// mouse is over the thing, and `tester.tap` sends a touch-like pointer that
  /// arrives and leaves. The gesture is deliberately NOT removed: the next
  /// step usually wants to click what the hover just revealed.
  ///
  /// The pointer is ADDED once and only moved afterwards. `addPointer` on an
  /// already-added mouse is what a second `hover` step used to do, and
  /// `MouseTracker` asserts on it (`(event is PointerAddedEvent) == (lastEvent
  /// is PointerRemovedEvent)`), which kills the instance — so every journey
  /// that hovered twice died on its second hover, wherever it pointed.
  Future<void> _hover(Offset point) async {
    var gesture = _hoverGesture;
    if (gesture == null) {
      gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
      _hoverGesture = gesture;
      await gesture.addPointer(location: point);
    }
    await gesture.moveTo(point);
  }

  TestGesture? _hoverGesture;

  /// Fails when the point the tap will land on does not actually reach the
  /// widget that was found.
  ///
  /// `tester.tap` aims at the widget's CENTRE, computed from its render box —
  /// and a render box knows nothing about clipping. A list row scrolled half
  /// out of its viewport still reports its full height, so the centre lands
  /// past the clip, on whatever is painted there instead (a pinned footer
  /// button, usually). The tap then quietly does nothing and the step passes,
  /// which is the worst possible outcome for a tool whose entire job is to
  /// report what the app did. This turns that into a named failure.
  ///
  /// Pass `"allowMiss": true` on a step that deliberately clicks through
  /// something.
  void _requireHittable(Finder finder, Map<String, dynamic> step) {
    if (step['allowMiss'] == true) return;
    final blockers = _hitBlockers(finder);
    if (blockers == null) return;
    final point = tester.getCenter(finder);
    final what = blockers.isEmpty
        ? 'Nothing was hit there at all.'
        : 'What is hit there instead: ${blockers.join(" < ")}';
    throw _ProbeFailure(
        '"${step['target']}" is on screen but a click at its centre '
        '(${point.dx.round()},${point.dy.round()}) does not reach it: '
        'it is clipped, covered, or not hit-testable.\n'
        '$what\n'
        'Scroll it fully into view, target a different widget, or pass '
        '"allowMiss": true if the click is meant to land elsewhere.');
  }

  /// Null when a tap at the centre of [finder]'s first match reaches it (or a
  /// box above it that owns the gesture); otherwise what is there instead,
  /// named for the failure message.
  List<String>? _hitBlockers(Finder finder) {
    final target = finder.evaluate().first.renderObject;
    if (target is! RenderBox || !target.hasSize) return null;

    final point = tester.getCenter(finder);
    final result = tester.hitTestOnBinding(point);
    for (final entry in result.path) {
      if (identical(entry.target, target)) return null;
    }
    // The point reached a box ABOVE the target instead: a list row whose
    // label sits under an IgnorePointer is hit as the row, and the row is
    // what a user's finger lands on too (the mobile Friends list, 2026-09-05).
    // Only the DEEPEST box counts, and only when it is on the target's own
    // ancestor chain; a pinned footer painted over a half-scrolled row is
    // neither, and stays the named failure below.
    RenderBox? deepest;
    for (final entry in result.path) {
      if (entry.target is RenderBox) {
        deepest = entry.target as RenderBox;
        break;
      }
    }
    if (deepest != null) {
      RenderObject? node = target.parent;
      while (node != null) {
        if (identical(node, deepest)) return null;
        node = node.parent;
      }
    }

    // Name what IS there instead, so the next attempt is informed.
    final blockers = <String>[];
    for (final entry in result.path) {
      final hit = entry.target;
      if (hit is! RenderBox) continue;
      for (final element in tester.allElements) {
        if (!identical(element.renderObject, hit)) continue;
        final description = _describeElement(element);
        if (description != null && !blockers.contains(description)) {
          blockers.add(description);
        }
        break;
      }
      if (blockers.length >= 4) break;
    }

    // Where the TARGET sits, for comparison: a shared widget between the two
    // chains means the click reached a sibling under a common parent; none
    // shared means it reached an overlapping surface (another tab, an overlay).
    final chain = <String>[];
    Element? node = finder.evaluate().first;
    while (node != null && chain.length < 8) {
      final description = _describeElement(node);
      if (description != null && !chain.contains(description)) {
        chain.add(description);
      }
      Element? parent;
      node.visitAncestorElements((ancestor) {
        parent = ancestor;
        return false;
      });
      node = parent;
    }
    blockers.add('(target sits in: ${chain.join(" < ")})');
    return blockers;
  }

  /// Every widget a tap at [finder]'s centre passes through, deepest first:
  /// for a tap that lands but does nothing.
  String _hitPath(Finder finder) {
    final point = tester.getCenter(finder);
    final result = tester.hitTestOnBinding(point);
    final names = <String>[];
    for (final entry in result.path) {
      final hit = entry.target;
      if (hit is! RenderObject) {
        names.add(hit.runtimeType.toString());
        continue;
      }
      for (final element in tester.allElements) {
        if (!identical(element.renderObject, hit)) continue;
        names.add(_describeElement(element) ?? hit.runtimeType.toString());
        break;
      }
      if (names.length >= 40) break;
    }
    return 'at (${point.dx.round()},${point.dy.round()}): ${names.join(" < ")}';
  }

  /// A short human name for a widget, for the blocker list above.
  String? _describeElement(Element element) {
    final widget = element.widget;
    if (widget is Text) return 'Text "${widget.data}"';
    if (widget is Semantics) {
      final label = widget.properties.label;
      if (label != null && label.isNotEmpty) return 'Semantics "$label"';
    }
    final name = widget.runtimeType.toString();
    if (name.startsWith('_Render') || name.startsWith('RenderObject')) {
      return null;
    }
    return name;
  }

  /// A point to click, either absolute (`x`,`y`) or relative to a widget
  /// (`of` + `align` + `dx`,`dy`). The relative form is how empty space is
  /// reached: the sidebar background menu has no widget of its own.
  Offset _point(Map<String, dynamic> step) {
    final dx = (step['dx'] as num?)?.toDouble() ?? 0;
    final dy = (step['dy'] as num?)?.toDouble() ?? 0;
    final of = step['of'] as String?;
    if (of == null) {
      final x = (step['x'] as num?)?.toDouble();
      final y = (step['y'] as num?)?.toDouble();
      if (x == null || y == null) {
        throw _ProbeFailure('point needs x and y, or of + align');
      }
      return Offset(x, y);
    }
    final finder = ProbeTargets.resolve(of);
    if (finder.evaluate().isEmpty) {
      throw _ProbeFailure('nothing matches "$of".\n${_nearby(of)}');
    }
    final rect = tester.getRect(finder.at(step['index'] as int? ?? 0));
    final anchor = switch ('${step['align'] ?? 'center'}') {
      'topLeft' => rect.topLeft,
      'topRight' => rect.topRight,
      'bottomLeft' => rect.bottomLeft,
      'bottomRight' => rect.bottomRight,
      'topCenter' => rect.topCenter,
      'bottomCenter' => rect.bottomCenter,
      'centerLeft' => rect.centerLeft,
      'centerRight' => rect.centerRight,
      _ => rect.center,
    };
    return anchor + Offset(dx, dy);
  }

  LogicalKeyboardKey _modifier(String name) => switch (name) {
        'shift' => LogicalKeyboardKey.shiftLeft,
        'ctrl' => LogicalKeyboardKey.controlLeft,
        'alt' => LogicalKeyboardKey.altLeft,
        'meta' => LogicalKeyboardKey.metaLeft,
        _ => throw _ProbeFailure('unknown modifier "$name"'),
      };

  LogicalKeyboardKey _key(String name) {
    const keys = <String, LogicalKeyboardKey>{
      'escape': LogicalKeyboardKey.escape,
      'enter': LogicalKeyboardKey.enter,
      'numpadEnter': LogicalKeyboardKey.numpadEnter,
      'tab': LogicalKeyboardKey.tab,
      'space': LogicalKeyboardKey.space,
      'backspace': LogicalKeyboardKey.backspace,
      'delete': LogicalKeyboardKey.delete,
      'arrowUp': LogicalKeyboardKey.arrowUp,
      'arrowDown': LogicalKeyboardKey.arrowDown,
      'arrowLeft': LogicalKeyboardKey.arrowLeft,
      'arrowRight': LogicalKeyboardKey.arrowRight,
      'home': LogicalKeyboardKey.home,
      'end': LogicalKeyboardKey.end,
      'f10': LogicalKeyboardKey.f10,
      'f11': LogicalKeyboardKey.f11,
      'contextMenu': LogicalKeyboardKey.contextMenu,
      // The media viewer's own keys.
      'i': LogicalKeyboardKey.keyI,
      'r': LogicalKeyboardKey.keyR,
      'm': LogicalKeyboardKey.keyM,
      'l': LogicalKeyboardKey.keyL,
      's': LogicalKeyboardKey.keyS,
      '0': LogicalKeyboardKey.digit0,
      '1': LogicalKeyboardKey.digit1,
      'equal': LogicalKeyboardKey.equal,
      'plus': LogicalKeyboardKey.equal,
      'minus': LogicalKeyboardKey.minus,
    };
    final key = keys[name];
    if (key == null) {
      throw _ProbeFailure('unknown key "$name". Known: ${keys.keys.join(", ")}');
    }
    return key;
  }

  /// Clicks the server icon whose accessibility label is [name].
  Future<String> _openServer(String name) async {
    final finder = ProbeTargets.resolve('server:$name');
    if (finder.evaluate().isEmpty) {
      final labels = tester
          .widgetList<Semantics>(find.byType(Semantics))
          .map((w) => w.properties.label)
          .whereType<String>()
          .where((l) => l.trim().isNotEmpty)
          .toSet()
          .toList()
        ..sort();
      throw _ProbeFailure('server "$name" not found.\n'
          'Semantics labels present (${labels.length}): ${labels.join(" | ")}');
    }
    await tester.tap(finder.first, warnIfMissed: false);
    await settle(frames: 40);
    return 'opened server "$name"';
  }

  Future<Map<String, dynamic>?> _safeDump(String name) async {
    try {
      return await ProbeDump.write(
        tester: tester,
        name: name,
        outDir: outDir,
        container: container,
      );
    } catch (e) {
      debugPrint('[ui-probe] dump "$name" failed: $e');
      return null;
    }
  }

  Map<String, dynamic> _record(
    Map<String, dynamic> step,
    bool ok,
    String message, {
    Map<String, dynamic> extra = const {},
  }) {
    final result = <String, dynamic>{
      'i': _seq++,
      if (peer != null) 'peer': peer,
      'op': step['op'],
      if (step['target'] != null) 'target': step['target'],
      if (step['name'] != null) 'name': step['name'],
      if (step['id'] != null) 'id': step['id'],
      'ok': ok,
      'message': message,
      ...extra,
      // Cheap, and it answers the question every command raises: did that open
      // a menu, and what is in it?
      'overlays': _overlaySummary(),
    };
    results.add(result);
    debugPrint('[ui-probe] ${ok ? "ok  " : "FAIL"} '
        '${result['i']} ${step['op']} ${step['target'] ?? step['name'] ?? ''}'
        '${message.isEmpty ? '' : ' - ${message.split("\n").first}'}');
    return result;
  }

  Map<String, dynamic> _overlaySummary() {
    final menus = ProbeTargets.byTypeName('_HollowMenuHost');
    final rows = menus.evaluate().isEmpty
        ? const <String>[]
        : find
            .descendant(of: menus, matching: find.byType(Text))
            .evaluate()
            .map((e) => (e.widget as Text).data ?? '')
            .where((s) => s.trim().isNotEmpty)
            .toList();
    return {
      'dialog': ProbeTargets.byTypeName('HollowDialog').evaluate().isNotEmpty,
      'menu': menus.evaluate().isNotEmpty,
      if (rows.isNotEmpty) 'menuRows': rows,
    };
  }

  /// Rewrites the whole results file after each step, so a run that is killed
  /// mid-way still leaves a complete record of what it managed to do.
  void _rewriteResults() {
    final dir = Directory(outDir);
    if (!dir.existsSync()) dir.createSync(recursive: true);
    File('$outDir/results.jsonl').writeAsStringSync(
        results.map(jsonEncode).join('\n') + (results.isEmpty ? '' : '\n'));
  }
}

class _ProbeFailure implements Exception {
  _ProbeFailure(this.message);
  final String message;
  @override
  String toString() => message;
}

/// Answers one pick or save with a fixed path, then puts the real picker back.
class _ProbeFilePicker extends FilePicker {
  _ProbeFilePicker(this.path, this.real);
  final String path;
  final FilePicker real;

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
    FilePicker.platform = real;
    final name = path.split(RegExp(r'[\\/]')).last;
    return FilePickerResult(
        [PlatformFile(path: path, name: name, size: File(path).lengthSync())]);
  }

  @override
  Future<String?> saveFile({
    String? dialogTitle,
    String? fileName,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Uint8List? bytes,
    bool lockParentWindow = false,
  }) async {
    FilePicker.platform = real;
    if (bytes != null) File(path).writeAsBytesSync(bytes);
    // The name the app suggested, for scenarios that check a Save's default.
    if (fileName != null) File('$path.suggested').writeAsStringSync(fileName);
    return path;
  }
}
