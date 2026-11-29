import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

/// HOL-SEC-274, the DM call: a description over the media section cap is
/// never applied (the node refuses it and says `sdp_over_cap`), and the call
/// rebuilds its media session instead, once per growing interval, so a 0.14.x
/// friend that grew a section per mic re-capture keeps its voice and a hostile
/// one cannot loop the rebuild.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(() => _Api.signals.clear());
  setUp(
    () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
          const MethodChannel('FlutterWebRTC.Method'),
          (_) async => null,
        ),
  );

  _InCall inCall() {
    final c = ProviderContainer(
      overrides: hollowTestOverrides(
        extra: [
          deviceLinkProvider.overrideWith(() => _Links()),
          callProvider.overrideWith(
            () => _InCall(const CallState(
              status: CallStatus.active,
              peerId: 'bob',
              callId: 'c1',
              direction: CallDirection.incoming,
            )),
          ),
        ],
      ),
    );
    addTearDown(c.dispose);
    return c.read(callProvider.notifier) as _InCall;
  }

  Future<void> settle() =>
      Future<void>.delayed(const Duration(milliseconds: 80));

  test('the node refusing an over-cap description rebuilds the media session once',
      () async {
    final call = inCall();
    for (var i = 0; i < 4; i++) {
      await call.handleCallSignal(
          'bob', 'sdp_over_cap', '{"call_id":"c1","of":"sdp_offer"}',
          fromDevice: 'bob-d1');
      await settle();
    }
    expect(_Api.signals.where((s) => s == 'media_restart').length, 1,
        reason: 'one rebuild, the rest wait their spacing');
  });

  test('a rebuild under way leaves a forced one unspent, run once it ends',
      () async {
    CallNotifier.mediaRestartWindow = const Duration(milliseconds: 300);
    addTearDown(
        () => CallNotifier.mediaRestartWindow = const Duration(seconds: 10));
    final call = inCall();
    await call.debugRebuildMediaSession();
    await settle();
    expect(_Api.signals.where((s) => s == 'media_restart').length, 1);
    await call.handleCallSignal(
        'bob', 'sdp_over_cap', '{"call_id":"c1","of":"sdp_offer"}',
        fromDevice: 'bob-d1');
    await Future<void>.delayed(const Duration(milliseconds: 500));
    expect(_Api.signals.where((s) => s == 'media_restart').length, 2,
        reason: 'the rebuild under way refused it, and nothing tried again');
  });

  test('a refusal naming another call changes nothing', () async {
    final call = inCall();
    await call.handleCallSignal(
        'bob', 'sdp_over_cap', '{"call_id":"c9","of":"sdp_offer"}',
        fromDevice: 'bob-d1');
    await settle();
    expect(_Api.signals, isEmpty);
  });
}

class _InCall extends CallNotifier {
  final CallState initial;
  _InCall(this.initial);
  @override
  CallState build() => initial;
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() =>
      const DeviceLinkState(links: {'bob-d1': 'bob'});
}

class _Api implements RustLibApi {
  static final signals = <String>[];

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('crateApiNetworkCallSendSignal')) {
      signals.add('${invocation.namedArguments[#signalType]}');
    }
    return name.contains('crateApi')
        ? Future<void>.value()
        : super.noSuchMethod(invocation);
  }
}
