// A server with channels marked NSFW and this device's answer about them, for every
// test of what hides (#137, part 2).
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/identity.dart' show ProtectionStatus;
import 'package:hollow/src/rust/api/network.dart';

import 'optin_server.dart';
import 'test_app.dart';
import 'test_data.dart';

const kDark = '$kServerId1:dark';
const kLounge = '$kServerId1:lounge';

class WVoice extends VoiceChannelNotifier {
  WVoice([this.room]);
  final String? room;
  int left = 0;
  final List<String> joined = [];

  @override
  Future<void> joinChannel(String serverId, String channelId) async =>
      joined.add(channelId);

  @override
  VoiceChannelState build() => VoiceChannelState(
        currentServerId: room == null ? null : kServerId1,
        currentChannelId: room,
        currentChannelName: room == null ? null : 'late-lounge',
        participants: const {
          kServerId1: {
            'lounge': {'p_nova', 'p_kestrel'},
          },
        },
      );

  @override
  Future<void> leaveChannel() async {
    left++;
    state = const VoiceChannelState();
  }
}

class WServers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => {kServerId1: testServers[kServerId1]!};

  @override
  Future<void> onServerUpdated(String serverId) async {}
}

class WSink extends OsNotificationSink {
  final List<String> withdrawn = [];

  @override
  bool get isMobile => false;

  @override
  Future<void> withdrawChannel(String serverId, String channelId) async =>
      withdrawn.add('$serverId:$channelId');
}

/// A server with a marked text channel and voice room under a category of their own,
/// and this device's answer about them.
class World {
  World() : server = _marked();
  World.over(this.server);
  final OptinServer server;
  static OptinServer _marked() => OptinServer(role: 'owner')
    ..channel('general', 'general')
    ..channel('photos', 'photos')
    ..channel('dark', 'after-dark')
    ..channel('lounge', 'late-lounge', type: 'voice')
    ..marked.addAll(['dark', 'lounge'])
    ..layout = '[{"type":"category","name":"Town"},'
        '{"type":"channel","channel_id":"general"},'
        '{"type":"channel","channel_id":"photos"},'
        '{"type":"category","name":"Late"},'
        '{"type":"channel","channel_id":"dark"},'
        '{"type":"channel","channel_id":"lounge"}]';
  UnreadNotifier Function() unread = UnreadNotifier.new;

  /// More overrides, set before [open].
  List<Override> overrides = const [];
  final WSink sink = WSink();
  late final WVoice voice;
  late final ProviderContainer c;
  bool opened = false;

  Future<void> open({AgeGateMode mode = AgeGateMode.desktop, String? room}) async {
    OptinApi.use(server);
    opened = true;
    c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      ageGateModeProvider.overrideWithValue(mode),
      serverListProvider.overrideWith(WServers.new),
      channelListProvider.overrideWith(ChannelListNotifier.new),
      unreadProvider.overrideWith(() => unread()),
      notificationSettingsProvider
          .overrideWith(NotificationSettingsNotifier.new),
      eventStreamProvider.overrideWith(EventStreamNotifier.new),
      voiceChannelProvider.overrideWith(() => voice = WVoice(room)),
      osNotificationSinkProvider.overrideWithValue(sink),
      identityProtectionProvider.overrideWith((_) async =>
          const ProtectionStatus(
              isEncrypted: false,
              hasPassword: false,
              hasOsKeychain: false,
              osKeychainAvailable: false)),
      ...overrides,
    ]));
    c.read(ageGateProvider.notifier).release();
    await c.read(ageGateProvider.notifier).load();
    c.read(eventStreamProvider);
    c.read(voiceChannelProvider);
    await c.read(identityProtectionProvider.future);
    c.read(selectedServerProvider.notifier).state = kServerId1;
    await c.read(channelListProvider.notifier).loadForServer(kServerId1);
    await c.read(serverChannelsProvider(kServerId1).future);
    // Kept alive, as a surface on screen keeps it.
    c.listen(shownServerChannelsProvider(kServerId1), (_, _) {});
    c.listen(visibleChannelsProvider, (_, _) {});
  }

  AgeGateState get gate => c.read(ageGateProvider);
  Iterable<String> get listed => c.read(visibleChannelsProvider).keys;
  void event(NetworkEvent e) =>
      c.read(eventStreamProvider.notifier).debugDispatch(e);

  Future<void> show(bool on) async {
    await c.read(ageGateProvider.notifier).setShowNsfwChannels(on);
    await turns();
  }

  Future<void> mark(String id) async {
    server.marked.add(id);
    await c.read(ageGateProvider.notifier).loadChannels(kServerId1);
    await c.read(channelListProvider.notifier).loadForServer(kServerId1);
    await turns();
  }
}

Future<void> turns() async {
  for (var i = 0; i < 20; i++) {
    await Future<void>.value();
  }
}

NetworkEvent message(String channel, {String id = 'm1'}) =>
    NetworkEvent.channelMessageReceived(
        serverId: kServerId1,
        channelId: channel,
        fromPeer: 'p_nova',
        text: '@everyone hi',
        timestamp: 1,
        messageId: id,
        replyToMid: '',
        mentionsMe: true,
        duplicate: false,
        isOwn: false);

/// The value a widget-only helper gives.
Future<T> ask0<T>(
    WidgetTester tester, World w, T Function(WidgetRef ref) ask) async {
  late T got;
  await tester.pumpWidget(UncontrolledProviderScope(
      container: w.c,
      child: Consumer(builder: (_, ref, _) {
        got = ask(ref);
        return const SizedBox();
      })));
  await tester.pump();
  return got;
}

const gOpen = AgeGateState(allowedHere: true);
const gShowing = AgeGateState(allowedHere: true, showNsfwChannels: true);
const gLocked = AgeGateState(allowedHere: false);
const gHeld =
    AgeGateState(allowedHere: true, showNsfwChannels: true, held: true);


/// A gate that says what a test wants of it.
class FixedGate extends AgeGateNotifier {
  FixedGate(this.gate);
  final AgeGateState gate;
  @override
  AgeGateState build() => gate;
}
