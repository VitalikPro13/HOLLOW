import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/services/engine_gone_hang_up.dart';

class _Call extends CallNotifier {
  @override
  CallState build() => const CallState();

  void set(CallState next) => state = next;
}

void main() {
  const ringing = CallState(
    status: CallStatus.ringing,
    direction: CallDirection.outgoing,
    peerId: 'peer-master',
    callId: 'call-1',
  );

  group('hangUpTargetOf names exactly the call endCall would end', () {
    test('every non-idle call with both ids', () {
      for (final status in [
        CallStatus.ringing,
        CallStatus.connecting,
        CallStatus.active,
      ]) {
        expect(
          hangUpTargetOf(CallState(status: status, peerId: 'p', callId: 'c')),
          (peer: 'p', callId: 'c'),
          reason: '$status',
        );
      }
    });

    // Swiped away while a call rings in: our other devices keep ringing.
    test('never a call ringing in', () {
      expect(
        hangUpTargetOf(
          const CallState(
            status: CallStatus.ringing,
            direction: CallDirection.incoming,
            peerId: 'p',
            callId: 'c',
          ),
        ),
        isNull,
      );
      expect(
        hangUpTargetOf(
          const CallState(
            status: CallStatus.ringing,
            direction: CallDirection.outgoing,
            peerId: 'p',
            callId: 'c',
          ),
        ),
        (peer: 'p', callId: 'c'),
      );
      expect(
        hangUpTargetOf(
          const CallState(
            status: CallStatus.active,
            direction: CallDirection.incoming,
            peerId: 'p',
            callId: 'c',
          ),
        ),
        (peer: 'p', callId: 'c'),
      );
    });

    test('nothing while idle or with an id missing', () {
      expect(hangUpTargetOf(const CallState()), isNull);
      expect(
        hangUpTargetOf(
          const CallState(status: CallStatus.idle, peerId: 'p', callId: 'c'),
        ),
        isNull,
      );
      expect(
        hangUpTargetOf(const CallState(status: CallStatus.active, callId: 'c')),
        isNull,
      );
      expect(
        hangUpTargetOf(const CallState(status: CallStatus.active, peerId: 'p')),
        isNull,
      );
    });
  });

  // Nov 25: an Android engine destroyed with a DM call up left the other side
  // on "Reconnecting" until its watchdog; MainActivity now hangs up from Rust,
  // so it must always hold the live call and drop it once the call ends.
  test('the mirror follows the call and sends only changes', () async {
    final sent = <(String?, String?)>[];
    final container = ProviderContainer(
      overrides: [callProvider.overrideWith(_Call.new)],
    );
    addTearDown(container.dispose);
    final sub = mirrorHangUpTarget(
      container,
      send: (peer, callId) async {
        sent.add((peer, callId));
      },
    );
    addTearDown(sub.close);
    final call = container.read(callProvider.notifier) as _Call;

    call.set(ringing);
    call.set(
      const CallState(
        status: CallStatus.active,
        peerId: 'peer-master',
        callId: 'call-1',
      ),
    );
    call.set(const CallState());
    call.set(
      const CallState(
        status: CallStatus.connecting,
        peerId: 'peer-2',
        callId: 'call-2',
      ),
    );

    // Nothing while idle at the start: the activity begins with no target.
    expect(sent, [
      ('peer-master', 'call-1'),
      (null, null),
      ('peer-2', 'call-2'),
    ]);
  });

  test('a send that fails never breaks the mirror', () async {
    final container = ProviderContainer(
      overrides: [callProvider.overrideWith(_Call.new)],
    );
    addTearDown(container.dispose);
    var tries = 0;
    final sub = mirrorHangUpTarget(
      container,
      send: (_, _) async {
        tries++;
        throw 'channel gone';
      },
    );
    addTearDown(sub.close);
    final call = container.read(callProvider.notifier) as _Call;
    call.set(ringing);
    await Future<void>.delayed(Duration.zero);
    call.set(const CallState());
    await Future<void>.delayed(Duration.zero);
    expect(tries, 2);
  });
}
