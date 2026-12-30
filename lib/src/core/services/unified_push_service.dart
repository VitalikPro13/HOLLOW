import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui';

import 'package:crypto/crypto.dart' show sha256;
import 'package:flutter/services.dart' show MethodChannel;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/push/fcm_link.dart';
import 'package:hollow/src/core/providers/relay_domain_provider.dart'
    show kDefaultRelayDomain, kRelayDomainSettingKey;
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/core/services/relay_triggers.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:unifiedpush/unifiedpush.dart';

export 'package:unifiedpush/unifiedpush.dart' show FailedReason;

/// The argument the UnifiedPush plugin starts `main()` with when a push
/// arrives while the app process is dead.
const kUnifiedPushBackgroundArg = '--unifiedpush-bg';

/// The relay's `platform` for a UnifiedPush registration; the sidecar sends
/// Web Push instead of FCM for it.
const _relayPlatform = 'unifiedpush';

/// The saved "Fall back to Google" choice: `0` keeps Google out while a chosen
/// distributor fails, anything else (or nothing saved) lets it wake the phone.
const kFirebaseFallbackSetting = 'push_firebase_fallback';

/// The distributor the person picked, kept because the connector forgets one
/// that was uninstalled or turned off; empty only once they pick Google.
const kChosenDistributorSetting = 'push_unifiedpush_distributor';

/// The distributor that answered with an endpoint while it was the pick, so
/// Home's setup list knows it before push starts; kept only in a build without
/// Google, and taken back by the next start of one that has it.
const kDistributorWorkedSetting = 'push_unifiedpush_worked';

/// The relay whose push token for this device is the pick's endpoint: that one
/// may stay there over a start. Kept and taken back as the setting above.
const kRelayHoldsEndpointSetting = 'push_unifiedpush_relay';

/// The pick, while it holds a registration made without a tap: Android may have
/// kept it from listening, so its answer proves nothing until the person
/// connects it. Kept in every build; an install whose pick already works never
/// gets it.
const kPickWaitsSetting = 'push_unifiedpush_waits';

/// The digest of the pick's last endpoint. Another one means the service made a
/// new registration, as after it was installed again behind Hollow's back.
const kPickEndpointSetting = 'push_unifiedpush_endpoint';

/// `1` once the person turned down a wake-up service in a build without
/// Google: Home does not ask again.
const kPickDeclinedSetting = 'push_unifiedpush_declined';

/// Friendly names for the distributors people actually install. Anything else
/// shows its package name.
const _knownDistributors = {
  'io.heckel.ntfy': 'ntfy',
  'org.unifiedpush.distributor.nextpush': 'NextPush',
  'org.unifiedpush.distributor.sunup': 'Sunup',
  'org.unifiedpush.distributor.fcm': 'FCM distributor',
  'org.unifiedpush.distributor.conversations': 'Conversations',
};

String distributorLabel(String packageName) =>
    _knownDistributors[packageName] ?? packageName;

/// What a person reads when [UnifiedPushController.connectPick] throws.
String connectFailedText(String name) =>
    "Couldn't reach $name. Check that it's still installed, then try again.";

enum UnifiedPushPhase {
  /// No distributor chosen; Firebase carries the wake-ups, or nothing does in
  /// a build without it.
  off,

  /// A distributor is chosen and has not answered with an endpoint yet.
  registering,

  /// The distributor answered with an endpoint.
  active,

  /// The chosen distributor is broken: refused, unreachable, uninstalled or
  /// turned off. It stays the choice and is retried.
  failed,
}

@immutable
class UnifiedPushStatus {
  final UnifiedPushPhase phase;
  final String? distributor;
  final FailedReason? failure;

  /// Installed again, but silent after a retry registered with it: Android
  /// keeps a freshly installed app stopped until it is opened once.
  final bool unanswered;

  /// The registration has no tap behind it yet ([kPickWaitsSetting]); also
  /// while it still is [UnifiedPushPhase.registering].
  final bool waitsForTap;

  const UnifiedPushStatus(this.phase,
      {this.distributor,
      this.failure,
      this.unanswered = false,
      this.waitsForTap = false});

  /// Whether "Connect" is the way on.
  bool get needsConnect =>
      unanswered || (waitsForTap && phase == UnifiedPushPhase.active);

  static const off = UnifiedPushStatus(UnifiedPushPhase.off);
}

/// A broken chosen service shows on Home only after this long, past the first
/// automatic retry ([kPushRetryDelays] first entry), so a blip never flickers.
const kPushAttentionGrace = Duration(seconds: 20);

/// How long a retry waits for the distributor to answer before the person is
/// told to open it once.
const kPushAnswerWait = Duration(seconds: 5);

/// How long the service's link activity may take before the pick goes on
/// without it.
const kLinkWait = Duration(seconds: 8);

/// How long after its link activity Android lets the service start listening.
const kLinkHolds = Duration(seconds: 10);

/// Between leaving a service and registering with it again. ntfy settles its
/// listener in a job that drops a second request while the first one runs, and
/// the first would stop the listener for good.
const kReregisterPause = Duration(seconds: 1);

/// The automatic retries of a broken chosen service while the app runs; the
/// last delay repeats.
const kPushRetryDelays = [
  Duration(seconds: 10),
  Duration(seconds: 30),
  Duration(minutes: 1),
  Duration(minutes: 2),
  Duration(minutes: 5),
  Duration(minutes: 10),
];

/// Entry point when the plugin started the process for a push: no UI, no
/// lock, no node, only the wake handler.
Future<void> runUnifiedPushBackground() async {
  WidgetsFlutterBinding.ensureInitialized();
  DartPluginRegistrant.ensureInitialized();
  await UnifiedPush.initialize(onMessage: _onBackgroundMessage);
}

@pragma('vm:entry-point')
void _onBackgroundMessage(PushMessage message, String instance) {
  final data = _decodeWake(message);
  if (data == null) return;
  handlePushWake(data).catchError((_) {});
}

/// The sidecar always encrypts, so an undecryptable or malformed message did
/// not come from it and is dropped.
Map<String, dynamic>? _decodeWake(PushMessage message) {
  if (!message.decrypted) return null;
  try {
    final decoded = jsonDecode(utf8.decode(message.content));
    return decoded is Map<String, dynamic> ? decoded : null;
  } catch (_) {
    return null;
  }
}

/// The connector calls the controller makes, replaceable in tests.
class UnifiedPushConnector {
  const UnifiedPushConnector();

  Future<void> initialize({
    required void Function(PushEndpoint, String) onNewEndpoint,
    required void Function(FailedReason, String) onRegistrationFailed,
    required void Function(String) onUnregistered,
    required void Function(PushMessage, String) onMessage,
  }) =>
      UnifiedPush.initialize(
        onNewEndpoint: onNewEndpoint,
        onRegistrationFailed: onRegistrationFailed,
        onUnregistered: onUnregistered,
        onMessage: onMessage,
      );

  Future<String?> getDistributor() => UnifiedPush.getDistributor();
  Future<List<String>> getDistributors() => UnifiedPush.getDistributors();
  Future<void> saveDistributor(String distributor) =>
      UnifiedPush.saveDistributor(distributor);
  Future<void> register() => UnifiedPush.register();
  Future<void> unregister() => UnifiedPush.unregister();

  static const _link = MethodChannel('hollow/distributor');

  /// Runs [distributor]'s link activity, which draws nothing and closes at
  /// once. False when it has none.
  Future<bool> link(String distributor) async =>
      await _link.invokeMethod<bool>('link', distributor) ?? false;

  /// Opens [distributor] itself. False when Android refused.
  Future<bool> open(String distributor) async =>
      await _link.invokeMethod<bool>('open', distributor) ?? false;
}

/// Android-only UnifiedPush state for the live app. The person's pick is
/// sticky: only they change it. While it is broken, Google covers if they
/// allow it, the app keeps retrying, and everything returns on its own once
/// the service works again.
class UnifiedPushController with WidgetsBindingObserver {
  UnifiedPushController._();
  static final UnifiedPushController instance = UnifiedPushController._();

  @visibleForTesting
  factory UnifiedPushController.forTest(
          {UnifiedPushConnector connector = const UnifiedPushConnector()}) =>
      UnifiedPushController._()..connector = connector;

  @visibleForTesting
  UnifiedPushConnector connector = const UnifiedPushConnector();

  final ValueNotifier<UnifiedPushStatus> status =
      ValueNotifier(UnifiedPushStatus.off);

  /// Whether Google may wake the phone while the chosen service is broken
  /// (AR-33). Null until the setting is read.
  final ValueNotifier<bool?> firebaseFallback = ValueNotifier(null);

  /// The chosen service has been broken past [kPushAttentionGrace].
  final ValueNotifier<bool> needsAttention = ValueNotifier(false);

  /// The picked service has worked, now or on an earlier start: Home's setup
  /// step is done. An outage later on is a Home item of its own.
  final ValueNotifier<bool> worked = ValueNotifier(false);

  /// The person turned a wake-up service down and has none: Home's setup list
  /// drops its step.
  final ValueNotifier<bool> pickTurnedDown = ValueNotifier(false);

  /// Nothing wakes this phone and the person never said that is fine: in a
  /// build without Google, once [init] has found no picked service. Someone who
  /// installed it over an ordinary build lost Google's wake-ups without a word.
  final ValueNotifier<bool> offerPick = ValueNotifier(false);

  bool _initialized = false;

  /// [init] at work; nothing is picked before it is through.
  Future<void>? _starting;

  /// The distributor the person picked; null means Google, or nothing in a
  /// build without it.
  String? _chosen;

  /// [_chosen] is read, so null means nothing was picked.
  bool _chosenRead = false;

  /// Null until read, and always where Google wakes the phone; then nothing is
  /// asked.
  bool? _declined;

  /// The relay has the pick's endpoint, from this run or an earlier one, which
  /// may stay there while the service is broken; anything else is Google's or
  /// unknown.
  bool _relayHoldsEndpoint = false;

  /// The relay session is up; what is sent without one is lost with the app.
  bool _relayUp = false;

  /// The pick with a registration no tap stood behind ([kPickWaitsSetting]).
  String? _waits;

  /// The digest under [kPickEndpointSetting]; null on an install from before it
  /// was kept, whose pick counts as working.
  String? _endpoint;

  /// The pick's endpoint as the relay takes it, once it answered in this run.
  String? _token;

  /// The pick was on screen within [kLinkHolds], so a registration now makes it
  /// listen.
  bool _linked = false;
  Timer? _linkTimer;

  /// The person went to the pick's own app from [connectPick].
  bool _opened = false;

  /// Counts what the person decided: a pick, Google or Off, a wipe. Work on an
  /// earlier decision stops at its next step.
  int _turn = 0;

  /// [use] has not registered yet: an answer is about the registration it
  /// leaves, and nothing else may register.
  bool _switching = false;

  bool _retrying = false;
  int _retryStep = 0;
  Timer? _retryTimer;
  Timer? _attentionTimer;
  Timer? _answerTimer;

  /// Called when the relay may have Google's token, so Firebase's goes there.
  VoidCallback? onFallBackToFirebase;

  /// Whether Firebase gave this run a token; null until it answered. A phone
  /// without Play services never gets one.
  final ValueNotifier<bool?> googleHasToken = ValueNotifier(null);

  /// Whether UnifiedPush, not Firebase, owns the relay's push token.
  bool get isActive =>
      status.value.phase != UnifiedPushPhase.off && !_googleMayCover;

  /// Whether Google wakes this phone in the pick's place.
  bool get googleWakes => _googleMayCover && googleHasToken.value != false;

  @visibleForTesting
  static bool? supportedForTest;

  static bool get supported => supportedForTest ?? Platform.isAndroid;

  @visibleForTesting
  static bool? googlePushForTest;

  /// Whether this build can be woken by Google; the F-Droid build cannot.
  static bool get googlePush => googlePushForTest ?? fcmLink.available;

  /// Whether Google may stand in for the pick: the person allows it, and the
  /// pick is broken or may not be listening.
  bool get _googleMayCover {
    if (!googlePush || firebaseFallback.value != true) return false;
    final s = status.value;
    return s.phase == UnifiedPushPhase.failed || s.waitsForTap;
  }

  /// Reads the saved "Fall back to Google" choice. An unreadable setting keeps
  /// what was known, and nothing known counts as no fallback.
  Future<bool> loadFirebaseFallback() async {
    try {
      final saved = await storage_api.loadSetting(key: kFirebaseFallbackSetting);
      firebaseFallback.value = saved != '0';
    } catch (_) {}
    return firebaseFallback.value ?? false;
  }

  /// Saves the choice; while the pick is broken or waits it takes effect at
  /// once. Throws when the setting cannot be saved, and then changes nothing.
  Future<void> setFirebaseFallback(bool allowed) async {
    await storage_api.saveSetting(
        key: kFirebaseFallbackSetting, value: allowed ? '1' : '0');
    firebaseFallback.value = allowed;
    final s = status.value;
    if (s.phase == UnifiedPushPhase.failed || s.waitsForTap) _tellRelay();
  }

  /// Firebase's answer to this run: it has a token, or none to give.
  void googleAnswered({required bool hasToken}) {
    googleHasToken.value = hasToken;
    if (!_googleMayCover) return;
    if (hasToken) {
      _relayHoldsEndpoint = false;
    } else {
      _tellRelay();
    }
  }

  /// Whether waking this phone is up to a service the person installs.
  static bool get needsPick => supported && !googlePush;

  /// Reads [worked] and an earlier no from the last run. Called once the store
  /// is open.
  Future<void> loadWorked() async {
    if (!needsPick) return;
    try {
      final answered =
          await storage_api.loadSetting(key: kDistributorWorkedSetting);
      final chosen = await _loadChosen();
      if (answered != null && answered.isNotEmpty) {
        worked.value = answered == chosen;
      }
      final declined = await storage_api.loadSetting(key: kPickDeclinedSetting);
      _declined = declined == '1' || _declined == true;
      if (!_chosenRead) {
        pickTurnedDown.value = chosen == null && _declined == true;
      }
    } catch (_) {}
    _refreshOffer();
  }

  void _refreshOffer() {
    if (!_chosenRead) {
      offerPick.value = false;
      return;
    }
    offerPick.value = _chosen == null && _declined == false;
    pickTurnedDown.value = _chosen == null && _declined == true;
  }

  /// The person wants no wake-up service: holds at once, even when it cannot
  /// be saved, and then throws.
  Future<void> declinePick() async {
    if (!needsPick) return;
    _declined = true;
    _refreshOffer();
    await storage_api.saveSetting(key: kPickDeclinedSetting, value: '1');
  }

  void _noteAnswered(String distributor) {
    if (!needsPick || worked.value) return;
    worked.value = true;
    storage_api
        .saveSetting(key: kDistributorWorkedSetting, value: distributor)
        .catchError((_) {});
  }

  void _forgetWorked() {
    if (!worked.value) return;
    worked.value = false;
    storage_api
        .saveSetting(key: kDistributorWorkedSetting, value: '')
        .catchError((_) {});
  }

  /// The marks of an earlier answer go: it came from another pick, or a build
  /// with Google may have changed the relay's token since.
  Future<void> _forgetAnswer() async {
    worked.value = false;
    if (needsPick) _relayHoldsEndpoint = false;
    for (final key in [kDistributorWorkedSetting, kRelayHoldsEndpointSetting]) {
      try {
        final saved = await storage_api.loadSetting(key: key);
        if (saved != null && saved.isNotEmpty) {
          await storage_api.saveSetting(key: key, value: '');
        }
      } catch (_) {}
    }
  }

  Future<void> _setWaits(String? distributor) async {
    if (_waits == distributor) return;
    _waits = distributor;
    if (status.value.phase == UnifiedPushPhase.registering) {
      _show(UnifiedPushPhase.registering);
    }
    await storage_api
        .saveSetting(key: kPickWaitsSetting, value: distributor ?? '')
        .catchError((_) {});
  }

  /// A saved setting; null when it is empty or cannot be read.
  Future<String?> _loadMark(String key) async {
    try {
      final saved = await storage_api.loadSetting(key: key);
      return saved == null || saved.isEmpty ? null : saved;
    } catch (_) {
      return null;
    }
  }

  /// Whether [url] is a registration this pick did not have before.
  bool _noteEndpoint(String url) {
    final digest = sha256.convert(utf8.encode(url)).toString();
    final before = _endpoint;
    if (before == digest) return false;
    _endpoint = digest;
    storage_api
        .saveSetting(key: kPickEndpointSetting, value: digest)
        .catchError((_) {});
    return before != null;
  }

  void _setLinked(bool linked) {
    _linkTimer?.cancel();
    _linked = linked;
    _linkTimer = linked ? Timer(kLinkHolds, () => _linked = false) : null;
  }

  /// What the person sees of the pick.
  void _show(UnifiedPushPhase phase,
      {FailedReason? failure, bool unanswered = false}) {
    status.value = UnifiedPushStatus(phase,
        distributor: _chosen,
        failure: failure,
        unanswered: unanswered,
        waitsForTap: phase != UnifiedPushPhase.failed && _waits != null);
  }

  /// The pick listens: seen on screen in time, or by a message it carried.
  void _finish() {
    final chosen = _chosen;
    if (chosen == null ||
        status.value.phase != UnifiedPushPhase.active ||
        !status.value.waitsForTap) {
      return;
    }
    _setWaits(null).ignore();
    _noteAnswered(chosen);
    _show(UnifiedPushPhase.active);
    _tellRelay();
  }

  /// Whether the relay session is up, from the node's events.
  void relayLink(bool up) {
    _relayUp = up;
    _noteRelayHolds().ignore();
  }

  Future<void> _noteRelayHolds() async {
    if (!needsPick || !_relayUp || !_relayHoldsEndpoint) return;
    if (await _relayHeldEndpoint()) return;
    await storage_api.saveSetting(
        key: kRelayHoldsEndpointSetting, value: await _relay());
  }

  Future<bool> _relayHeldEndpoint() async {
    try {
      final held =
          await storage_api.loadSetting(key: kRelayHoldsEndpointSetting);
      return held != null && held == await _relay();
    } catch (_) {
      return false;
    }
  }

  /// The relay this run is on.
  Future<String> _relay() async {
    final saved = await storage_api.loadSetting(key: kRelayDomainSettingKey);
    return saved == null || saved.isEmpty ? kDefaultRelayDomain : saved;
  }

  Future<String?> _loadChosen() => _loadMark(kChosenDistributorSetting);

  Future<void> _saveChosen(String? distributor) => storage_api
      .saveSetting(key: kChosenDistributorSetting, value: distributor ?? '')
      .catchError((_) {});

  /// Wires the callbacks and the retry triggers, then connects the chosen
  /// service: the distributor answers every registration with the endpoint,
  /// which is how a restart re-sends it to the relay.
  Future<void> init() async {
    if (!supported || _initialized) return;
    await (_starting ??= _start().whenComplete(() => _initialized = true));
  }

  Future<void> _start() async {
    final turn = _turn;
    // Before Google's token can reach the relay again.
    if (googlePush) await _forgetAnswer();
    await loadFirebaseFallback();
    await connector.initialize(
      onNewEndpoint: _onNewEndpoint,
      onRegistrationFailed: _onRegistrationFailed,
      onUnregistered: _onUnregistered,
      onMessage: _onMessage,
    );
    WidgetsBinding.instance.addObserver(this);
    RelayTriggers.networkChanges.addListener(_onNetworkChanged);
    final saved = await connector.getDistributor();
    var chosen = await _loadChosen();
    // Installs from before the choice was kept learn it here.
    final learned = saved != null && saved != chosen;
    if (learned) {
      chosen = saved;
      await _saveChosen(saved);
    }
    final waits = await _loadMark(kPickWaitsSetting);
    final endpoint = await _loadMark(kPickEndpointSetting);
    if (turn != _turn) return;
    _chosen = chosen;
    _chosenRead = true;
    _waits = waits;
    _endpoint = endpoint;
    _refreshOffer();
    if (_waits != chosen) await _setWaits(null);
    if (!googlePush) {
      if (chosen == null || learned || (!worked.value && _waits != chosen)) {
        await _forgetAnswer();
      }
      _relayHoldsEndpoint = await _relayHeldEndpoint();
      // Awaited, so the endpoint the pick answers with lands behind it, and a
      // pick that never answers leaves no Google token at the relay.
      if (!_relayHoldsEndpoint) await _dropRelayToken();
    }
    if (chosen == null || turn != _turn) return;
    _show(UnifiedPushPhase.registering);
    var connected = false;
    try {
      connected = await _connect(chosen, atStart: true);
    } catch (_) {}
    if (!connected) await _broken(FailedReason.internalError);
  }

  /// Installed distributors, by package name.
  Future<List<String>> distributors() async {
    if (!supported) return const [];
    return connector.getDistributors();
  }

  /// Switches the wake-ups to [distributor], on the person's tap. The relay
  /// gets the endpoint when the distributor answers.
  ///
  /// The link activity comes before the registration: Android refuses a service
  /// in the background its listener, and ntfy asks for it only when it takes a
  /// NEW registration, so one it already holds is taken back first. A failure
  /// on the way leaves the pick broken and throws. False when the service has
  /// no link activity, and then an existing registration stays. A later
  /// decision ends this one quietly.
  Future<bool> use(String distributor) async {
    await init().catchError((_) {});
    final turn = _begin(switching: true);
    try {
      final installed =
          (await connector.getDistributors()).contains(distributor);
      if (turn != _turn) return true;
      final linked = installed && await _link(distributor);
      // The connector names only a service that has answered.
      final current = await connector.getDistributor() ?? _chosen;
      if (turn != _turn) return true;
      _setLinked(linked);
      final anew = current != distributor || linked;
      _chosen = distributor;
      _refreshOffer();
      _calm();
      // Asked for at once, so they land before what a later decision saves.
      final saved = Future.wait(
          [_saveChosen(distributor), if (anew) _setWaits(distributor)]);
      _show(UnifiedPushPhase.registering);
      if (anew && !googlePush) await _forgetAnswer();
      await saved;
      if (turn != _turn) return true;
      if (anew && current != null) {
        // The old endpoint is dead from here on.
        _token = null;
        _relayHoldsEndpoint = false;
        if (_googleMayCover) _tellRelay();
        await connector.unregister();
        if (current == distributor) {
          await Future<void>.delayed(kReregisterPause);
        }
        if (turn != _turn) return true;
      }
      if (!installed) {
        _switching = false;
        await _broken(FailedReason.internalError);
        return true;
      }
      await connector.saveDistributor(distributor);
      if (turn != _turn) return true;
      _switching = false;
      await _register();
      return linked || turn != _turn;
    } catch (_) {
      if (turn != _turn) return true;
      _switching = false;
      if (_chosen == distributor) await _broken(FailedReason.internalError);
      rethrow;
    }
  }

  /// Starts what the person just decided, over anything still under way.
  int _begin({bool switching = false}) {
    _switching = switching;
    _opened = false;
    _setLinked(false);
    return ++_turn;
  }

  Future<bool> _link(String distributor) async {
    try {
      return await connector
          .link(distributor)
          .timeout(kLinkWait, onTimeout: () => false);
    } catch (_) {
      return false;
    }
  }

  /// The button of a pick that [UnifiedPushStatus.needsConnect]. A service
  /// without a link activity is opened instead, and counts as connected once the
  /// person comes back. Throws when nothing of that worked.
  Future<void> connectPick() async {
    final chosen = _chosen;
    if (chosen == null || await use(chosen)) return;
    final turn = _turn;
    if (!await connector.open(chosen)) {
      throw StateError('the wake-up service cannot be opened');
    }
    if (turn == _turn) _opened = true;
  }

  /// Tells the distributor this install no longer takes wake-ups, with no
  /// fallback to Firebase: the identity they were for is gone, and nothing of
  /// it stays here.
  Future<void> forget() async {
    if (!supported) return;
    onFallBackToFirebase = null;
    _begin();
    _calm();
    _chosen = null;
    _chosenRead = false;
    _declined = null;
    _waits = null;
    _endpoint = null;
    _token = null;
    _relayHoldsEndpoint = false;
    worked.value = false;
    offerPick.value = false;
    pickTurnedDown.value = false;
    firebaseFallback.value = null;
    googleHasToken.value = null;
    status.value = UnifiedPushStatus.off;
    await connector.unregister();
  }

  /// Goes back to Firebase, the person's own choice of Google; in a build
  /// without it, the choice of no wake-ups.
  Future<void> useFirebase() async {
    if (!supported) return;
    await init().catchError((_) {});
    final turn = _begin();
    _calm();
    _chosen = null;
    _token = null;
    await Future.wait([_saveChosen(null), _setWaits(null)]);
    if (!googlePush) await _forgetAnswer();
    await declinePick().catchError((_) {});
    if (turn != _turn) return;
    await connector.unregister();
    if (turn == _turn) _fallBack();
  }

  void _fallBack() {
    status.value = UnifiedPushStatus.off;
    _relayHoldsEndpoint = false;
    if (googlePush) {
      onFallBackToFirebase?.call();
    } else {
      unawaited(_dropRelayToken());
    }
  }

  /// With no Google token to replace it, the relay's push token has to be taken
  /// back: an endpoint nobody uses any more, or the Google token an ordinary
  /// build of Hollow left behind when this one was installed over it.
  Future<void> _dropRelayToken() =>
      network_api.unregisterPushToken().catchError((_) {});

  /// Tries the chosen service again if it is broken. Safe to call often.
  Future<void> retry() async {
    final chosen = _chosen;
    if (chosen == null ||
        status.value.phase != UnifiedPushPhase.failed ||
        _switching ||
        _retrying) {
      return;
    }
    _retrying = true;
    try {
      if (!await _connect(chosen)) _setUnanswered(false);
    } catch (_) {
    } finally {
      _retrying = false;
    }
  }

  /// Registers and waits [kPushAnswerWait] for the answer, armed first because
  /// an answer can beat the call's own return. After a silent start the relay
  /// may still have a good endpoint.
  Future<void> _register({bool atStart = false}) async {
    _answerTimer?.cancel();
    _answerTimer = Timer(kPushAnswerWait, () => _silent(atStart: atStart));
    await connector.register();
  }

  void _silent({required bool atStart}) {
    if (status.value.phase == UnifiedPushPhase.registering) {
      _broken(FailedReason.internalError, keepsToken: atStart).ignore();
    }
    _setUnanswered(true);
  }

  void _setUnanswered(bool unanswered) {
    final s = status.value;
    if (s.phase != UnifiedPushPhase.failed || s.unanswered == unanswered) {
      return;
    }
    _show(UnifiedPushPhase.failed, failure: s.failure, unanswered: unanswered);
  }

  /// Registers with [chosen], first saving it to the connector again when the
  /// connector forgot it: a new registration then, made without a tap. False
  /// while it is uninstalled or turned off.
  Future<bool> _connect(String chosen, {bool atStart = false}) async {
    final turn = _turn;
    if (await connector.getDistributor() == null) {
      final installed = (await connector.getDistributors()).contains(chosen);
      if (turn != _turn || !installed) return false;
      await _setWaits(chosen);
      if (turn != _turn) return true;
      await connector.saveDistributor(chosen);
    }
    if (turn == _turn) await _register(atStart: atStart);
    return true;
  }

  /// On a trigger: retry a broken pick, or notice a working one that went
  /// away silently (ntfy turned off in its own app tells no one).
  Future<void> _recheck() async {
    if (_chosen != null && status.value.phase == UnifiedPushPhase.active) {
      try {
        if (await connector.getDistributor() == null) {
          await _broken(FailedReason.internalError);
        }
      } catch (_) {}
      return;
    }
    await retry();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state != AppLifecycleState.resumed) return;
    if (_opened) {
      _opened = false;
      _setLinked(true);
      _finish();
    }
    _recheck().ignore();
  }

  void _onNetworkChanged() => _recheck().ignore();

  Future<void> _onNewEndpoint(PushEndpoint endpoint, String instance) async {
    final keys = endpoint.pubKeySet;
    if (keys != null) {
      _answered(endpoint.url, keys.pubKey, keys.auth);
    } else if (!_switching) {
      // Without Web Push keys the push server would read the sender id, so
      // such an endpoint is never used.
      await _broken(FailedReason.internalError);
    }
  }

  void _answered(String url, String p256dh, String auth) {
    final chosen = _chosen;
    if (chosen == null || _switching) return;
    _token =
        jsonEncode({'v': 1, 'endpoint': url, 'p256dh': p256dh, 'auth': auth});
    _relayHoldsEndpoint = false;
    if (status.value.phase == UnifiedPushPhase.failed) {
      debugPrint('[HOLLOW-PUSH] UnifiedPush $chosen works again');
    }
    _calm();
    final renewed = _noteEndpoint(url);
    if (_linked) {
      _setWaits(null).ignore();
    } else if (renewed) {
      _setWaits(chosen).ignore();
    }
    _show(UnifiedPushPhase.active);
    if (status.value.waitsForTap) {
      _forgetWorked();
    } else {
      _noteAnswered(chosen);
    }
    _tellRelay();
  }

  Future<void> _onRegistrationFailed(FailedReason reason, String instance) =>
      _switching ? Future.value() : _broken(reason);

  Future<void> _onUnregistered(String instance) async {
    // A late answer for a distributor the person already switched away from.
    if (_switching || await connector.getDistributor() != null) return;
    if (_chosen == null) {
      _fallBack();
      return;
    }
    // Uninstalled, or turned off in its own app: the pick stays.
    await _broken(FailedReason.internalError);
  }

  @visibleForTesting
  Future<void> registrationFailedForTest(FailedReason reason) =>
      _onRegistrationFailed(reason, '');

  @visibleForTesting
  Future<void> newEndpointForTest(PushEndpoint endpoint) =>
      _onNewEndpoint(endpoint, '');

  /// The chosen distributor answers with a keyed endpoint.
  @visibleForTesting
  void endpointForTest([String url = 'https://push.example/up']) =>
      _answered(url, 'p256dh', 'auth');

  /// Ends this controller as a killed app does.
  @visibleForTesting
  void killForTest() {
    _begin();
    _calm();
    _chosen = null;
    WidgetsBinding.instance.removeObserver(this);
    RelayTriggers.networkChanges.removeListener(_onNetworkChanged);
  }

  @visibleForTesting
  Future<void> unregisteredForTest() => _onUnregistered('');

  @visibleForTesting
  void networkChangedForTest() => _onNetworkChanged();

  /// The chosen service stopped working. The pick stays; only the first
  /// report of an outage tells the relay and starts the retries.
  Future<void> _broken(FailedReason reason, {bool keepsToken = false}) async {
    if (_chosen == null) return;
    _answerTimer?.cancel();
    final already = status.value.phase == UnifiedPushPhase.failed;
    _show(UnifiedPushPhase.failed, failure: reason);
    if (already) return;
    _attentionTimer?.cancel();
    _attentionTimer = Timer(kPushAttentionGrace, () {
      if (status.value.phase == UnifiedPushPhase.failed) {
        needsAttention.value = true;
      }
    });
    _retryStep = 0;
    _armRetry();
    if (firebaseFallback.value == null) await loadFirebaseFallback();
    if (status.value.phase == UnifiedPushPhase.failed) {
      _tellRelay(keepsToken: keepsToken);
    }
  }

  /// Gives the relay the one token it should hold for this phone now: Google's
  /// while that covers, else the pick's endpoint, else none. An endpoint from
  /// this run may stay over an outage, it costs nothing; [keepsToken] says what
  /// the relay has may well be one, too.
  void _tellRelay({bool keepsToken = false}) {
    final String told;
    final token = _token;
    if (googleWakes) {
      _relayHoldsEndpoint = false;
      onFallBackToFirebase?.call();
      told = 'Google covers';
    } else if (token != null && !_relayHoldsEndpoint) {
      network_api
          .registerPushToken(token: token, platform: _relayPlatform)
          .catchError((_) {});
      _relayHoldsEndpoint = true;
      _noteRelayHolds().ignore();
      told = 'its endpoint';
    } else if (_googleMayCover || _relayHoldsEndpoint || keepsToken) {
      told = 'what it has';
    } else {
      unawaited(_dropRelayToken());
      told = 'nothing, notifications off';
    }
    debugPrint('[HOLLOW-PUSH] UnifiedPush ${status.value.distributor} '
        '${status.value.phase.name}, the relay gets $told');
  }

  void _armRetry() {
    _retryTimer?.cancel();
    final delay = kPushRetryDelays[
        _retryStep.clamp(0, kPushRetryDelays.length - 1)];
    _retryTimer = Timer(delay, () async {
      _retryStep++;
      await retry();
      if (status.value.phase == UnifiedPushPhase.failed) _armRetry();
    });
  }

  /// Ends an outage's timers and its Home item.
  void _calm() {
    _retryTimer?.cancel();
    _retryTimer = null;
    _answerTimer?.cancel();
    _answerTimer = null;
    _attentionTimer?.cancel();
    _attentionTimer = null;
    needsAttention.value = false;
  }

  void _onMessage(PushMessage message, String instance) {
    final data = _decodeWake(message);
    if (data == null) return;
    _finish();
    // In the foreground the socket is live and the relay already delivered.
    if (WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed) {
      return;
    }
    handlePushWake(data).catchError((_) {});
  }
}

/// Home's "Pick a wake-up service" step: whether it is done, or null where
/// there is nothing to pick: Google wakes the phone, or the person said no.
final wakeServiceStepProvider = Provider<bool?>((ref) {
  if (!UnifiedPushController.needsPick) return null;
  final c = UnifiedPushController.instance;
  void changed() => ref.invalidateSelf();
  c.worked.addListener(changed);
  c.pickTurnedDown.addListener(changed);
  ref.onDispose(() {
    c.worked.removeListener(changed);
    c.pickTurnedDown.removeListener(changed);
  });
  return c.pickTurnedDown.value ? null : c.worked.value;
});

/// A pick that waits for the person to connect it.
typedef WakeConnect = ({String pick, bool googleWakes, bool unanswered});

/// Null while there is no such pick.
final wakeConnectProvider = Provider<WakeConnect?>((ref) {
  final c = UnifiedPushController.instance;
  final all =
      Listenable.merge([c.status, c.firebaseFallback, c.googleHasToken]);
  void changed() => ref.invalidateSelf();
  all.addListener(changed);
  ref.onDispose(() => all.removeListener(changed));
  final s = c.status.value;
  final pick = s.distributor;
  if (pick == null || !(s.waitsForTap || s.unanswered)) return null;
  return (pick: pick, googleWakes: c.googleWakes, unanswered: s.unanswered);
});

/// Whether Home offers a wake-up service on its own, outside the setup list.
final wakeServiceOfferProvider = Provider<bool>((ref) {
  final offer = UnifiedPushController.instance.offerPick;
  void changed() => ref.invalidateSelf();
  offer.addListener(changed);
  ref.onDispose(() => offer.removeListener(changed));
  return offer.value;
});

/// The phone's Home item for a broken chosen service, past the grace.
typedef PushAttention = ({
  String distributor,
  bool googleWakes,
  bool unanswered,
});

final pushAttentionProvider = Provider<PushAttention?>((ref) {
  final c = UnifiedPushController.instance;
  final all = Listenable.merge(
      [c.needsAttention, c.status, c.firebaseFallback, c.googleHasToken]);
  void changed() => ref.invalidateSelf();
  all.addListener(changed);
  ref.onDispose(() => all.removeListener(changed));
  final distributor = c.status.value.distributor;
  if (!c.needsAttention.value || distributor == null) return null;
  return (
    distributor: distributor,
    googleWakes: c.googleWakes,
    unanswered: c.status.value.unanswered,
  );
});
