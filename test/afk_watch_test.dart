import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/speaking_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/api/crdt.dart' show AfkVoiceFfi, ChannelFfi;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

/// Who is taken to the AFK room by their own app, who is not, and what they are told
/// (#109). The idle clock itself is `afk_clock_test`.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final node = _Node();
  late _Idle idle;
  late DateTime now;
  late ProviderContainer c;
  late _Room room;
  late _Notifications told;

  setUpAll(() => RustLib.initMock(api: node));
  setUp(() {
    node.reset();
    idle = _Idle(const Duration(hours: 1));
    now = DateTime(2026, 12, 25, 12);
    AfkWatch.clock = () => now;
    VoiceMover.wait = const Duration(milliseconds: 60);
  });
  tearDown(() => AfkWatch.clock = DateTime.now);

  void start({VoiceChannelState? at, SystemIdle? Function()? source}) {
    c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(() => _Room(at ?? _in('a'))),
      systemIdleProvider
          .overrideWith((_) => source == null ? idle : source()),
      systemNotificationProvider.overrideWith(_Notifications.new),
    ]));
    addTearDown(c.dispose);
    room = c.read(voiceChannelProvider.notifier) as _Room;
    told = c.read(systemNotificationProvider.notifier) as _Notifications;
    c.listen(afkWatchProvider, (_, _) {});
    c.listen(seatNoticeProvider, (_, _) {});
  }

  Future<void> lookAfter(int minutes) async {
    now = now.add(Duration(minutes: minutes));
    await c.read(afkWatchProvider).look();
  }

  test('away for as long as the server says takes them there, and says why',
      () async {
    start();
    await lookAfter(14);
    expect(room.moves, isEmpty);
    await lookAfter(1);
    expect(room.moves, [('a', 'afk', SeatHand.afk, true)]);
    final notice = c.read(seatNoticeProvider)!;
    expect((notice.kind, notice.from, notice.minutes, notice.first),
        (SeatNoticeKind.away, 'a', 15, true));
    await c.read(seatNoticeProvider.notifier).goBack();
    expect(room.joins, ['a']);
    expect(node.refused, isEmpty, reason: 'nobody moved them');
    // The second time it no longer explains itself.
    room.put(_in('a'));
    await lookAfter(15);
    expect(c.read(seatNoticeProvider)!.first, isFalse);
  });

  group('stays where they are', () {
    test('while there is input anywhere on the computer', () async {
      start();
      idle.time = const Duration(minutes: 2);
      await lookAfter(60);
      expect(room.moves, isEmpty);
    });

    test('where the system cannot tell', () async {
      start(source: () => null);
      await lookAfter(60);
      expect(room.moves, isEmpty);
      expect(c.read(afkWatchProvider).isAway, isFalse);
    });

    test('when the idle time cannot be read', () async {
      start(source: _Broken.new);
      await lookAfter(60);
      expect(room.moves, isEmpty);
    });

    test('when they switched it off, or the switch cannot be read', () async {
      node.settings['afk_move'] = 'false';
      start();
      await lookAfter(60);
      expect(room.moves, isEmpty);
      node.settingError = StateError('locked');
      start();
      await lookAfter(60);
      expect(room.moves, isEmpty);
    });

    test('in a server without an AFK room, or when it cannot be read',
        () async {
      node.afk = null;
      start();
      await lookAfter(60);
      node.afkError = StateError('locked');
      await lookAfter(60);
      expect(room.moves, isEmpty);
    });

    test('when this device cannot see the AFK room', () async {
      node.meCanSee = false;
      start();
      await lookAfter(60);
      expect(room.moves, isEmpty);
    });

    test('in the AFK room, in a meeting, outside any room', () async {
      for (final at in [
        _in('afk'),
        _in('main', server: 'conf:x'),
        const VoiceChannelState(),
      ]) {
        start(at: at);
        await lookAfter(60);
        expect(room.moves, isEmpty);
      }
    });

    test('while they speak, show or watch a picture', () async {
      for (final busy in [
        _in('a').copyWith(isCameraOn: true),
        _in('a').copyWith(isScreenSharing: true),
        _in('a').copyWith(watchingScreenShares: {'mira'}),
      ]) {
        start(at: busy);
        await lookAfter(60);
        expect(room.moves, isEmpty);
        room.put(_in('a'));
        await lookAfter(14);
        expect(room.moves, isEmpty, reason: 'the wait starts when it ends');
      }
      start();
      now = now.add(const Duration(minutes: 14));
      c.read(vcLocalSpeakingProvider.notifier).set(true);
      c.read(vcLocalSpeakingProvider.notifier).set(false);
      await lookAfter(10);
      expect(room.moves, isEmpty);
    });

    test('right after they sat down, however long the computer sat idle',
        () async {
      start();
      await lookAfter(20);
      room
        ..moves.clear()
        ..put(_in('b'));
      await lookAfter(1);
      expect(room.moves, isEmpty);
    });
  });

  group('moved by someone else', () {
    Future<void> asked() => c
        .read(seatNoticeProvider.notifier)
        .onMoveAsked(serverId: 'srv', from: 'a', to: 'b', by: 'mod');

    test('arrives as they were, and away means muted', () async {
      start();
      await asked();
      expect(room.moves, [('a', 'b', SeatHand.other, false)]);
      room.put(_in('a'));
      now = now.add(const Duration(minutes: 5));
      await asked();
      expect(room.moves.last, ('a', 'b', SeatHand.other, true));
    });

    test('going back refuses that person first', () async {
      start();
      await asked();
      final notice = c.read(seatNoticeProvider)!;
      expect((notice.kind, notice.by, notice.channelId),
          (SeatNoticeKind.moved, 'mod', 'b'));
      await c.read(seatNoticeProvider.notifier).goBack();
      expect(node.refused, ['mod']);
      expect(room.joins, ['a']);
      expect(c.read(seatNoticeProvider), isNull);
    });

    test('the notice goes with the room', () async {
      start();
      await asked();
      room.put(_in('c'));
      expect(c.read(seatNoticeProvider), isNull);
      room.put(_in('a'));
      await asked();
      room.put(const VoiceChannelState());
      expect(c.read(seatNoticeProvider), isNull);
    });

    test('a switch that was not made says nothing', () async {
      start();
      room.refuses = true;
      await asked();
      expect(c.read(seatNoticeProvider), isNull);
      expect(told.moved, isEmpty);
    });

    test('is told outside the app only when Hollow is not in front', () async {
      start();
      c.read(windowVisibleProvider.notifier).state = true;
      await asked();
      expect(told.moved, isEmpty);
      room.put(_in('a'));
      c.read(windowFocusedProvider.notifier).state = false;
      await asked();
      expect(told.moved, ['mod -> b']);
    }, testOn: 'mac-os || windows || linux');
  });

  group('the mover', () {
    Future<bool> move() => c
        .read(voiceMoverProvider)
        .move(serverId: 'srv', from: 'a', to: 'b', device: 'dev');

    test('hears it worked once the person left the room', () async {
      start(at: _with('dev'));
      final moving = move();
      await Future<void>.delayed(Duration.zero);
      expect(node.asked, ['a -> b dev']);
      room.put(const VoiceChannelState());
      expect(await moving, isTrue);
    });

    test('hears it did not when they still sit there', () async {
      start(at: _with('dev'));
      expect(await move(), isFalse);
    });
  });
}

VoiceChannelState _in(String channel, {String server = 'srv'}) =>
    VoiceChannelState(
        currentServerId: server,
        currentChannelId: channel,
        currentChannelName: channel,
        isSilent: channel == 'afk');

VoiceChannelState _with(String device) => VoiceChannelState(participants: {
      'srv': {
        'a': {device}
      }
    });

class _Room extends VoiceChannelNotifier {
  _Room(this.initial);
  final VoiceChannelState initial;
  final moves = <(String, String, SeatHand, bool)>[];
  final joins = <String>[];
  bool refuses = false;

  @override
  VoiceChannelState build() => initial;

  void put(VoiceChannelState next) => state = next;

  @override
  Future<bool> moveSeat({
    required String serverId,
    required String fromChannel,
    required String toChannel,
    required SeatHand hand,
    bool away = false,
  }) async {
    if (refuses) return false;
    moves.add((fromChannel, toChannel, hand, away));
    // Nowhere for a moment, as a real change of room is.
    state = const VoiceChannelState();
    Timer.run(() => state = _in(toChannel));
    return true;
  }

  @override
  Future<void> seatLanded() => Future<void>.delayed(Duration.zero);

  @override
  Future<void> joinChannel(String serverId, String channelId) async =>
      joins.add(channelId);
}

class _Idle implements SystemIdle {
  _Idle(this.time);
  Duration? time;
  @override
  Duration? idleFor() => time;
}

class _Broken implements SystemIdle {
  @override
  Duration? idleFor() => throw PlatformException(code: 'gone');
}

class _Notifications extends SystemNotificationNotifier {
  final moved = <String>[];
  @override
  Future<void> notifyMoved({
    required String serverId,
    required String channelId,
    required String by,
  }) async =>
      moved.add('$by -> $channelId');
}

ChannelFfi _voiceRoom(String id, {required bool meCanSee}) => ChannelFfi(
    channelId: id,
    name: id,
    channelType: 'voice',
    visibility: 'everyone',
    posting: 'everyone',
    slowMode: 0,
    mediaOnly: false,
    visibilityLabels: const [],
    postingLabels: const [],
    meCanSee: meCanSee,
    meCanPost: true,
    chatOpen: true,
    voiceChat: 'server',
    nsfw: false,
    nsfwHidden: false);

class _Node implements RustLibApi {
  final settings = <String, String>{};
  final refused = <String>[];
  final asked = <String>[];
  AfkVoiceFfi? afk;
  Object? afkError;
  Object? settingError;
  bool meCanSee = true;

  void reset() {
    settings.clear();
    refused.clear();
    asked.clear();
    afk = const AfkVoiceFfi(channelId: 'afk', minutes: 15);
    afkError = settingError = null;
    meCanSee = true;
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    final error = settingError;
    if (error != null) throw error;
    return settings[key];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async =>
      settings[key] = value;

  @override
  Future<AfkVoiceFfi?> crateApiCrdtServerAfkVoice(
      {required String serverId}) async {
    final error = afkError;
    if (error != null) throw error;
    return afk;
  }

  @override
  Future<List<ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) async =>
      [
        for (final id in ['a', 'b', 'afk']) _voiceRoom(id, meCanSee: meCanSee),
      ];

  @override
  Future<void> crateApiNetworkVoiceRefuseMover({required String mover}) async =>
      refused.add(mover);

  @override
  Future<void> crateApiNetworkVoiceMoveMember(
          {required String serverId,
          required String from,
          required String to,
          required String device}) async =>
      asked.add('$from -> $to $device');

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}
