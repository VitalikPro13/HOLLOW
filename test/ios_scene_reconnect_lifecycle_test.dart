// What Dart sees when iOS drops the app's background scene and later connects
// a new one. SceneDelegate moves the SAME FlutterViewController into the new
// window, so the engine only hears the controller's own `inactive`
// (viewWillAppear) and then `resumed` once the scene is active. A controller
// that deallocated would add `detached` first, which the framework turns into
// a `resumed` while nothing is on screen: the shell's resumed arm then spends
// App Lock's relock (`_lockAfterBackground`). ios_uiscene_guard_test pins the
// one-controller side; this pins what it relies on.
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

class _Seen with WidgetsBindingObserver {
  final states = <AppLifecycleState>[];
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) => states.add(state);
}

Future<void> _native(String state) => TestDefaultBinaryMessengerBinding
    .instance
    .defaultBinaryMessenger
    .handlePlatformMessage(
      'flutter/lifecycle',
      const StringCodec().encodeMessage('AppLifecycleState.$state'),
      (_) {},
    );

void main() {
  testWidgets('a re-rooted controller brings no resumed before the scene is '
      'active', (tester) async {
    final seen = _Seen();
    WidgetsBinding.instance.addObserver(seen);
    addTearDown(() => WidgetsBinding.instance.removeObserver(seen));
    await _native('resumed');
    await _native('paused'); // the app went to the background
    seen.states.clear();

    // The old scene disconnects (rootViewController = nil: the view goes, the
    // controller stays) and a new scene connects in the background.
    await _native('inactive');
    expect(seen.states, isNot(contains(AppLifecycleState.resumed)));

    // The person opens the app.
    await _native('resumed');
    expect(seen.states.last, AppLifecycleState.resumed);
  });
}
