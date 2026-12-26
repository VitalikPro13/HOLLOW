import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/age_gate.dart' as age_api;
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;

/// How this build treats age-restricted (18+) servers (Apple 1.2). The mode only
/// picks UI; Rust decides what is hidden and never widens on Dart's word.
enum AgeGateMode {
  /// Windows, Linux, macOS: always shown (the 18+ consent dialog is the gate), and
  /// the identity's choice for its phones is set here.
  desktop,

  /// iPhone, iPad, and Android installed from a store: hidden unless a computer of
  /// ours allowed them. No setting on the phone.
  phoneRemote,

  /// Android sideload or F-Droid: hidden by default, with this phone's own
  /// toggle.
  phoneLocal,
}

/// The build's [AgeGateMode], resolved once at startup like [ShopAvailability].
class AgeGate {
  AgeGate._();

  static AgeGateMode _mode = AgeGateMode.desktop;
  static bool _primed = false;

  static AgeGateMode get mode => _mode;

  /// Call once before `runApp`, after [ShopAvailability.prime].
  static Future<void> prime() async {
    if (_primed) return;
    _primed = true;
    if (kIsWeb) return;
    _mode = modeFor(
      platform: Platform.operatingSystem,
      shop: ShopAvailability.available,
      fdroidBuild: kFdroidBuild,
    );
  }

  /// On Android the shop's verdict is the installer check: no shop = a store
  /// install. F-Droid has no shop either and no store rule about 18+.
  @visibleForTesting
  static AgeGateMode modeFor({
    required String platform,
    required bool shop,
    required bool fdroidBuild,
  }) =>
      switch (platform) {
        'ios' => AgeGateMode.phoneRemote,
        'android' => shop || fdroidBuild
            ? AgeGateMode.phoneLocal
            : AgeGateMode.phoneRemote,
        _ => AgeGateMode.desktop,
      };

  @visibleForTesting
  static void debugSet(AgeGateMode mode) {
    _primed = true;
    _mode = mode;
  }
}

/// Watch this, never [AgeGate.mode], so a widget test can override it.
final ageGateModeProvider = Provider<AgeGateMode>((ref) => AgeGate.mode);

@immutable
class AgeGateState {
  /// Whether this device shows age-restricted servers. Closed on a phone until
  /// Rust says otherwise.
  final bool allowedHere;

  /// The identity's choice for its phones.
  final bool phonesAllow;

  /// This Android phone's own toggle.
  final bool localAllow;

  /// This computer already offered the choice after an 18+ join.
  final bool asked;

  /// Joined servers this device hides (age-restricted or not caught up yet).
  final Set<String> hidden;

  /// A phone back from away (or just started) whose gate is open: until the relay
  /// handed over what our computers said meanwhile, flagged servers stay off the
  /// list, so a choice made while away never shows them for a moment. Ends on
  /// `AgeGateChanged`, a refused login, a relay settled offline, or
  /// [AgeGateNotifier.holdCap] on screen.
  final bool held;

  /// This device's own switch for channels marked NSFW (#137), already false while
  /// [allowedHere] is.
  final bool showNsfwChannels;

  /// Every channel this device hides as NSFW, as `"serverId:channelId"`: for what
  /// knows a channel only by its id. It holds channels we have no access to as well,
  /// so nothing counts it for the person.
  final Set<String> hiddenChannels;

  /// Neither the hidden set nor the marks were ever read: every channel counts as
  /// hidden for what knows it only by its id, since an error is never "nothing
  /// hidden".
  final bool marksUnread;

  const AgeGateState({
    required this.allowedHere,
    this.phonesAllow = false,
    this.localAllow = false,
    this.asked = false,
    this.hidden = const {},
    this.held = false,
    this.showNsfwChannels = false,
    this.hiddenChannels = const {},
    this.marksUnread = false,
  });

  /// Whether this device may name a channel marked NSFW to someone who manages it,
  /// and say that one is hidden. A phone with 18+ closed says nothing at all, nor
  /// does one that waits to hear what our computers said.
  bool get namesMarked => allowedHere && !held;

  bool hidesChannel(String serverId, String channelId) =>
      marksUnread || hiddenChannels.contains('$serverId:$channelId');

  /// THE rule of every channel list: the person has access, and the channel is not
  /// hidden here as NSFW. [ownRoom] is the voice room this device sits in, which
  /// stays listed until the person leaves it.
  bool showsChannel(ChannelInfo c, {String? ownRoom}) =>
      c.hasAccess &&
      (!c.nsfw ||
          (showNsfwChannels && !held) ||
          (allowedHere && c.channelId == ownRoom));

  /// Whether a server flagged [isNsfw] may be listed now.
  bool lists(String serverId, {required bool isNsfw}) =>
      (allowedHere && !held) || (!isNsfw && !hidden.contains(serverId));

  AgeGateState withHeld(bool held) => AgeGateState(
        allowedHere: allowedHere,
        phonesAllow: phonesAllow,
        localAllow: localAllow,
        asked: asked,
        hidden: hidden,
        held: held,
        showNsfwChannels: showNsfwChannels,
        hiddenChannels: hiddenChannels,
        marksUnread: marksUnread,
      );

  AgeGateState withHiddenChannels(Set<String> channels,
          {bool marksUnread = false}) =>
      AgeGateState(
        allowedHere: allowedHere,
        phonesAllow: phonesAllow,
        localAllow: localAllow,
        asked: asked,
        hidden: hidden,
        held: held,
        showNsfwChannels: showNsfwChannels,
        hiddenChannels: channels,
        marksUnread: marksUnread,
      );
}

class AgeGateNotifier extends Notifier<AgeGateState> {
  @override
  AgeGateState build() {
    final desktop = ref.watch(ageGateModeProvider) == AgeGateMode.desktop;
    ref.onDispose(_stopCap);
    ref.onDispose(() => _retry?.cancel());
    if (!desktop) _listenForTheEnd();
    final initial = AgeGateState(allowedHere: desktop, held: !desktop);
    if (initial.held && _onScreen) _startCap();
    return initial;
  }

  /// Rust ends the hold (`AgeGateChanged`) once the relay delivered what it kept
  /// for us; this is for a relay that never does.
  static const holdCap = Duration(seconds: 10);

  Timer? _cap;

  bool get _onScreen {
    final life = ref.read(appLifecycleProvider);
    return life == AppLifecycleState.resumed ||
        life == AppLifecycleState.inactive;
  }

  /// The cap counts only time on screen: the relay replays nothing to a phone
  /// that is away, so a cap running then would end the hold before the replay.
  void _listenForTheEnd() {
    ref.listen(appLifecycleProvider, (_, life) {
      if (life == AppLifecycleState.paused) {
        hold();
      } else if (life == AppLifecycleState.resumed) {
        if (state.held) _startCap();
      } else if (life.isBackground && life != AppLifecycleState.inactive) {
        _stopCap();
      }
    });
    // Nothing more can arrive from a relay that refuses us or that is gone.
    ref.listen(relayLoginDenialProvider, (_, denial) {
      if (denial != null && _onScreen) release();
    });
    ref.listen(
        connectionStatusProvider.select((s) => s.relayStatus), (_, status) {
      if (status == RelayConnectionStatus.disconnected && _onScreen) release();
    });
  }

  void _startCap() {
    _cap ??= Timer(holdCap, release);
  }

  void _stopCap() {
    _cap?.cancel();
    _cap = null;
  }

  /// A phone that can be closed by our computers goes away: hold flagged servers
  /// back until Rust says the relay delivered what they said meanwhile.
  void hold() {
    if (ref.read(ageGateModeProvider) == AgeGateMode.desktop) return;
    _stopCap();
    if (_ownToggleOpen(state)) return;
    state = state.withHeld(true);
  }

  void release() {
    _stopCap();
    if (state.held) state = state.withHeld(false);
  }

  /// A sideloaded phone's own toggle opens it whatever our computers say, so
  /// nothing they send can close it and there is nothing to hold for.
  bool _ownToggleOpen(AgeGateState s) =>
      ref.read(ageGateModeProvider) == AgeGateMode.phoneLocal && s.localAllow;

  /// Set once this process told Rust how Android was installed.
  static bool _installTold = false;

  /// Loads started so far: only the newest-started one may land, since reads that
  /// overlap (a list refresh, an AgeGateChanged) can answer out of order.
  int _loads = 0;

  /// The same for the hidden channels, which a read of one server's may overtake:
  /// [_channelLoad] numbers them, [_newestOf] holds the newest per server.
  int _channelLoad = 0;
  int _newestOfAll = 0;
  final Map<String, int> _newestOf = {};

  /// Whether a read of every server's ever landed: from then on a failed one keeps
  /// what was read last.
  bool _everRead = false;

  Timer? _retry;
  static const _retryAfter = Duration(seconds: 3);

  /// Re-read the channels this device hides, of one server or of every one.
  /// [joined]: a server this process had no answer about yet.
  Future<void> loadChannels([String? serverId, bool joined = false]) async {
    // One server's answer says nothing of the others.
    final one = _everRead ? serverId : null;
    _land((await _readChannels(one, joined: joined))());
  }

  void _land(({Set<String> channels, bool unread}) read) {
    if (identical(read.channels, state.hiddenChannels) &&
        read.unread == state.marksUnread) {
      return;
    }
    state = state.withHiddenChannels(read.channels, marksUnread: read.unread);
  }

  /// Reads them and answers what the set becomes, asked for as it lands.
  Future<({Set<String> channels, bool unread}) Function()> _readChannels(
      String? serverId,
      {bool joined = false}) async {
    final mine = ++_channelLoad;
    serverId == null ? _newestOfAll = mine : _newestOf[serverId] = mine;
    try {
      final read = (await age_api.nsfwHiddenChannels(serverId: serverId)).toSet();
      return () {
        if (serverId == null) _everRead = true;
        return (channels: _merged(read, serverId, mine), unread: false);
      };
    } catch (e) {
      debugPrint('[HOLLOW] Hidden channels unavailable: $e');
    }
    if (_everRead && !joined) {
      return () => (channels: state.hiddenChannels, unread: false);
    }
    // Nothing was read before, so every marked channel is hidden meanwhile.
    _retry?.cancel();
    _retry = Timer(_retryAfter, load);
    final marked = await _marked(serverId);
    return () => marked == null
        ? (channels: state.hiddenChannels, unread: !_everRead)
        : (channels: _merged(marked, serverId, mine), unread: false);
  }

  /// The marked channels of one server or of all, whether hidden or not; null when
  /// they will not read either.
  Future<Set<String>?> _marked(String? serverId) async {
    try {
      final servers = serverId != null
          ? [serverId]
          : [for (final s in await crdt_api.getJoinedServers()) s.serverId];
      return {
        for (final s in servers)
          for (final c in await crdt_api.getServerChannels(serverId: s))
            if (c.nsfw) '$s:${c.channelId}',
      };
    } catch (_) {
      return null;
    }
  }

  Set<String> _merged(Set<String> read, String? serverId, int mine) {
    if (_newestOfAll > mine) return state.hiddenChannels;
    if (serverId != null && _newestOf[serverId] != mine) {
      return state.hiddenChannels;
    }
    String server(String key) => key.split(':').first;
    // What a newer read of its own server owns stays as it is.
    bool replaced(String key) => serverId == null
        ? (_newestOf[server(key)] ?? 0) < mine
        : server(key) == serverId;
    final next = {
      for (final k in state.hiddenChannels)
        if (!replaced(k)) k,
      for (final k in read)
        if (replaced(k)) k,
    };
    // The same set stays the same object, so nothing that watches it moves.
    return setEquals(next, state.hiddenChannels) ? state.hiddenChannels : next;
  }

  /// Whether the gate's status ever read.
  bool _everOpened = false;

  /// Re-read the gate and the hidden sets from Rust.
  Future<void> load() async {
    final mode = ref.read(ageGateModeProvider);
    final load = ++_loads;
    try {
      // Once per start, so a later sideload gets its toggle back.
      if (!_installTold && !kIsWeb && Platform.isAndroid) {
        await age_api.setAgeGateStoreInstall(
            storeInstall: mode == AgeGateMode.phoneRemote);
        _installTold = true;
      }
      final status = await age_api.ageGateStatus();
      final hidden = mode == AgeGateMode.desktop
          ? const <String>{}
          : (await age_api.ageHiddenServers()).toSet();
      final channels = await _readChannels(null);
      if (load != _loads) return;
      final read = channels();
      final next = AgeGateState(
        allowedHere: status.allowedHere,
        phonesAllow: status.phonesAllow,
        localAllow: status.localAllow,
        asked: status.asked,
        hidden: hidden,
        held: state.held,
        showNsfwChannels: status.showNsfwChannels,
        hiddenChannels: read.channels,
        marksUnread: read.unread,
      );
      if (next.held && _ownToggleOpen(next)) {
        _stopCap();
        state = next.withHeld(false);
      } else {
        state = next;
      }
      _everOpened = true;
    } catch (e) {
      debugPrint('[HOLLOW] Age gate status unavailable: $e');
      // The gate and the switch stay as last read, closed before that. What is
      // hidden is asked for all the same.
      if (load == _loads) await loadChannels();
      if (!_everOpened) {
        _retry?.cancel();
        _retry = Timer(_retryAfter, this.load);
      }
    }
  }

  /// The desktop setting: the identity's choice for every phone of ours.
  Future<void> setForPhones(bool allow) async {
    await age_api.setAgeGateForPhones(allow: allow);
    await load();
  }

  /// The sideloaded Android toggle.
  Future<void> setOnThisPhone(bool allow) async {
    await age_api.setAgeGateOnThisPhone(allow: allow);
    await load();
  }

  /// This device's own switch for channels marked NSFW.
  Future<void> setShowNsfwChannels(bool on) async {
    await age_api.setShowNsfwChannels(on_: on);
    await load();
  }

  Future<void> markAsked() async {
    await age_api.markAgeGateAsked();
    await load();
  }

  /// Whether `serverId` is kept off this device by the hidden set Rust last gave.
  /// Before the first load the set is empty; Rust's own filter on the server list
  /// keeps a hidden server off it meanwhile.
  bool hides(String serverId) => state.hidden.contains(serverId);
}

final ageGateProvider =
    NotifierProvider<AgeGateNotifier, AgeGateState>(AgeGateNotifier.new);

/// Whether a server is kept off this device: read this at every surface that
/// opens, names, counts or notifies for a server outside the server list.
final serverAgeHiddenProvider = Provider.family<bool, String>(
    (ref, serverId) => ref.watch(ageGateProvider).hidden.contains(serverId));

/// Stands in for the Rust verdict off a phone.
@visibleForTesting
Future<bool> Function(String serverId)? debugServerAgeHiddenNow;

/// The Rust verdict for one server, for code with no provider container (a push
/// isolate, a tap router before the app is up). Fails closed on a phone.
Future<bool> serverAgeHiddenNow(String serverId) async {
  final seam = debugServerAgeHiddenNow;
  if (seam != null) return seam(serverId);
  if (kIsWeb || (!Platform.isIOS && !Platform.isAndroid)) return false;
  try {
    return await age_api.serverAgeHidden(serverId: serverId) ?? true;
  } catch (_) {
    return true;
  }
}

/// Stands in for the Rust verdict on a channel.
@visibleForTesting
Future<bool?> Function(String serverId, String channelId)?
    debugChannelNsfwHiddenNow;

/// Whether this device hides a channel as NSFW, asked of Rust at once and so
/// ahead of any state here. Null where the store will not say.
Future<bool?> channelNsfwHiddenNow(String serverId, String channelId) async {
  final seam = debugChannelNsfwHiddenNow;
  if (seam != null) return seam(serverId, channelId);
  try {
    return (await age_api.nsfwHiddenChannels(serverId: serverId))
        .contains('$serverId:$channelId');
  } catch (_) {
    return null;
  }
}
