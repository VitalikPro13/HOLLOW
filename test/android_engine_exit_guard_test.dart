import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Source scan of MainActivity's half of `EngineExit.kt` (its rules have JVM
/// tests): a process kept past the activity's engine held a node no screen
/// could reach, and the next engine failed with "Node is already running".
String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

const _activity =
    'android/app/src/main/kotlin/com/anonlisten/hollow/MainActivity.kt';
const _manifest = 'android/app/src/main/AndroidManifest.xml';

/// The body of `fun <name>(` up to the next `fun `.
String _method(String source, String name) {
  final start = source.indexOf(RegExp('fun $name\\('));
  expect(start, isNonNegative, reason: '$name exists');
  final next = source.indexOf(
    RegExp(r'\n    (override |private )?fun '),
    start + 1,
  );
  return source.substring(start, next < 0 ? source.length : next);
}

int _at(String body, String needle) {
  final i = body.indexOf(needle);
  expect(i, isNonNegative, reason: 'has `$needle`');
  return i;
}

void main() {
  final source = _read(_activity);

  test(
    'a second activity while one lives forwards and finishes, engine-less',
    () {
      final body = _method(source, 'onCreate');
      final admit = _at(body, 'EngineExit.arrival(');
      final forward = _at(body, 'forwarded = true');
      expect(forward, greaterThan(admit));
      final handOver = _at(
        body,
        'if (arrival == EngineExit.Arrival.FORWARD) other?.takeForwarded(intent) '
        'else waiting = Intent(intent)',
      );
      final finish = _at(body, 'finish()');
      expect(handOver, lessThan(finish));
      // Counted, owned and given the Back rule only once admitted.
      expect(_at(body, 'return\n'), lessThan(_at(body, 'engines.created()')));
      expect(
        _at(body, 'engines.created()'),
        lessThan(_at(body, 'super.onCreate(savedInstanceState)\n        //')),
      );
      expect(_at(body, 'owner = WeakReference(this)'), greaterThan(finish));
      expect(
        _at(body, 'onBackPressedDispatcher.addCallback(rootBack)'),
        greaterThan(_at(body, 'owner = WeakReference(this)')),
      );

      // No plugins in a forwarded engine; if its Dart runs, it learns its role
      // from the one channel it gets and stops.
      final configure = _method(source, 'configureFlutterEngine');
      final forwardedBranch = _at(configure, 'if (forwarded) {');
      expect(
        forwardedBranch,
        lessThan(_at(configure, 'super.configureFlutterEngine')),
      );
      expect(
        _at(
          configure,
          'EngineExit.role(forwarded = true, replacesEarlier = false)',
        ),
        lessThan(_at(configure, '            return\n        }')),
      );
    },
  );

  test('Back at the task root moves the task back', () {
    final start = _at(source, 'private val rootBack');
    final body = source.substring(start, source.indexOf('\n    }\n', start));
    expect(body, contains('EngineExit.backMovesToBack(isTaskRoot)'));
    expect(body, contains('moveTaskToBack(true)'));
  });

  test('the engine dying hangs up, ends the OS call, then ends the process', () {
    final body = _method(source, 'onDestroy');
    expect(
      _at(body, 'if (forwarded)'),
      lessThan(_at(body, 'EngineGone.hangUp')),
    );
    // Only the node's owner speaks: the bridge is one per process.
    final speaks = _at(
      body,
      'if (EngineExit.speaksForTheNode(isOwner = current === this, '
      'ownerEmpty = current == null)) {\n'
      '            EngineGone.hangUp(target)\n'
      '            OsCallBridge.detach()\n'
      '        }',
    );
    expect(speaks, lessThan(_at(body, 'super.onDestroy()\n        if')));
    // The arrival that waited starts, and keeps the process.
    expect(
      _at(body, 'applicationContext.startActivity(next'),
      lessThan(_at(body, 'arrivalWaiting = next != null')),
    );
    expect(
      _at(body, 'EngineGone.hangUp(target)'),
      lessThan(_at(body, 'OsCallBridge.detach()')),
    );
    expect(
      _at(body, 'OsCallBridge.detach()'),
      lessThan(
        _at(
          body,
          'engines.destroyed(isChangingConfigurations, '
          'arrivalWaiting = next != null)',
        ),
      ),
    );
    // Asked again when the exit runs: a launch in the delay keeps the process.
    expect(
      body,
      contains(
        'if (engines.stillEmpty()) Process.killProcess(Process.myPid())',
      ),
    );
    expect(
      body,
      contains('if (target != null) EXIT_DELAY_HANG_UP_MS else EXIT_DELAY_MS'),
    );
  });

  test('the channel answers the takeover ask and takes the hang-up target', () {
    expect(source, contains('"engineRole" -> {'));
    expect(
      source,
      contains(
        'result.success(EngineExit.role(forwarded = false, '
        'replacesEarlier = replacesEarlier))',
      ),
    );
    expect(source, contains('"setHangUpTarget" -> {'));
    expect(source, contains('replacesEarlier = engines.created()'));
  });

  // Every change Flutter can take in place: a recreation destroys the engine,
  // the call with it, and meets the earlier engine's node.
  // A link with an empty path came back as route "/": a second home, whose
  // shell started the node again and showed No connection.
  test('links reach Dart only through app_links', () {
    expect(
      _read(_manifest),
      contains(
        'android:name="flutter_deeplinking_enabled"\n'
        '              android:value="false" />',
      ),
    );
  });

  test('MainActivity handles every configuration change itself', () {
    final manifest = _read(_manifest);
    final match = RegExp(
      r'android:configChanges="([^"]+)"',
    ).firstMatch(manifest);
    expect(match, isNotNull);
    final declared = match!.group(1)!.split('|').toSet();
    const every = {
      'mcc',
      'mnc',
      'locale',
      'touchscreen',
      'keyboard',
      'keyboardHidden',
      'navigation',
      'screenLayout',
      'fontScale',
      'uiMode',
      'orientation',
      'density',
      'screenSize',
      'smallestScreenSize',
      'layoutDirection',
      'colorMode',
      'grammaticalGender',
    };
    expect(every.difference(declared), isEmpty);
    // Flutter takes Bold text only when it rebuilds its accessibility bridge:
    // that change recreates the activity, and the new engine takes over.
    expect(declared, isNot(contains('fontWeightAdjustment')));
  });
}
