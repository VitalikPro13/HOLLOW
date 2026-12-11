// The iOS app runs on the UIScene lifecycle (Xcode 27 / the iOS 27 SDK end an
// app at launch without it). These pin the parts that break silently: push,
// the launch gate and the switcher cover all looked fine on a simulator while
// doing nothing.
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

/// The body of the Swift function whose declaration starts with [signature].
String _body(String source, String signature) {
  final start = source.indexOf(signature);
  expect(start, isNonNegative, reason: signature);
  final open = source.indexOf('{', start);
  var depth = 0;
  for (var i = open; i < source.length; i++) {
    if (source[i] == '{') depth++;
    if (source[i] == '}' && --depth == 0) return source.substring(open, i + 1);
  }
  fail('unbalanced: $signature');
}

void main() {
  const appDelegate = 'ios/Runner/AppDelegate.swift';
  const sceneDelegate = 'ios/Runner/SceneDelegate.swift';
  const didFinish = 'didFinishLaunchingWithOptions launchOptions:';

  test('Info.plist declares one window scene run by our SceneDelegate', () {
    final plist = _read('ios/Runner/Info.plist');
    expect(plist, contains('<key>UIApplicationSceneManifest</key>'));
    expect(
      plist,
      matches(
        RegExp(r'<key>UIApplicationSupportsMultipleScenes</key>\s*<false/>'),
      ),
    );
    expect(
      plist,
      matches(
        RegExp(
          r'<key>UISceneDelegateClassName</key>\s*'
          r'<string>\$\(PRODUCT_MODULE_NAME\)\.SceneDelegate</string>',
        ),
      ),
    );
    // A storyboard's FlutterViewController makes its own engine whenever a
    // scene connects again: a second main(), no channels, a second node.
    expect(plist, isNot(contains('<key>UISceneStoryboardFile</key>')));
    expect(plist, isNot(contains('<key>UIMainStoryboardFile</key>')));
  });

  test('links reach Dart only through app_links', () {
    // Unset means on: the scene then pushes every hollow:// link as a named
    // route, which the app does not have (a null-check crash in
    // _onUnknownRoute at every link tap, seen on the iPhone). Android says the
    // same in its manifest.
    final plist = _read('ios/Runner/Info.plist');
    expect(
      plist,
      matches(RegExp(r'<key>FlutterDeepLinkingEnabled</key>\s*<false/>')),
    );
    // Unclaimed, a scene link also goes to app_links' app-delegate openURL
    // (Flutter's fallback) and reaches Dart twice.
    final swift = _read(appDelegate);
    final launch = _body(swift, didFinish);
    final claim = launch.indexOf(
      'AppLinks.shared.defaultUrlHandling = .availability',
    );
    expect(claim, isNonNegative);
    expect(
      claim,
      lessThan(launch.indexOf('GeneratedPluginRegistrant.register(')),
    );
    expect(
      _read('android/app/src/main/AndroidManifest.xml'),
      matches(
        RegExp(
          r'android:name="flutter_deeplinking_enabled"\s*'
          r'android:value="false"',
        ),
      ),
    );
  });

  test('each scene shows the one engine AppDelegate started', () {
    final swift = _read(sceneDelegate);
    expect(swift, contains('class SceneDelegate: FlutterSceneDelegate'));
    // Each override hands the event on, or plugins (app_links' links, the
    // lifecycle Dart sees) stop hearing it.
    for (final m in RegExp(r'override func (\w+)\(').allMatches(swift)) {
      final body = _body(swift, m[0]!);
      expect(body, contains('super.${m[1]}('), reason: m[1]);
    }
    final connect = _body(swift, 'override func scene(');
    final window = connect.indexOf('self.window = window');
    final up = connect.indexOf('super.scene(');
    expect(
      connect,
      contains('window.rootViewController = app.flutterController'),
    );
    // Flutter hands a cold link to plugins only for an engine it finds in the
    // scene's window during super's connect.
    expect(window, allOf(isNonNegative, lessThan(up)));
    expect(connect, contains('NSLog('), reason: 'an empty scene says why');
    final disconnect = _body(swift, 'override func sceneDidDisconnect(');
    expect(disconnect, contains('rootViewController = nil'));
    expect(disconnect, contains('uncover()'));
    final project = _read('ios/Runner.xcodeproj/project.pbxproj');
    expect(project, contains('/* SceneDelegate.swift in Sources */,'));
  });

  test('one FlutterViewController for the process, re-rooted per scene', () {
    // A new controller per scene forgets Dart's orientation and overlay
    // settings, and the old one's dealloc sends `detached`, which Dart turns
    // into a `resumed` that spends App Lock's relock off screen.
    final scene = _read(sceneDelegate);
    expect(scene, isNot(contains('FlutterViewController(')));
    expect(scene, isNot(contains('viewController = nil')));
    expect(scene, isNot(contains('destroyContext')));
    final app = _read(appDelegate);
    expect(RegExp(r'FlutterViewController\(').allMatches(app).length, 1);
    expect(
      app,
      matches(
        RegExp(
          r'lazy var flutterController: FlutterViewController = \{\s*'
          r'let controller = FlutterViewController\(engine: flutterEngine',
        ),
      ),
    );
  });

  test(
    'plugins register inside didFinishLaunching, after the banner delegate',
    () {
      final swift = _read(appDelegate);
      final body = _body(swift, didFinish);
      final delegate = body.indexOf(
        'UNUserNotificationCenter.current().delegate = foregroundBanners',
      );
      final run = body.indexOf('flutterEngine.run()');
      final register = body.indexOf(
        'GeneratedPluginRegistrant.register(with: flutterEngine)',
      );
      expect(delegate, isNonNegative);
      expect(
        register,
        isNonNegative,
        reason:
            'firebase_messaging 15 sets up APNs on the '
            'UIApplicationDidFinishLaunchingNotification; registering later '
            '(FlutterImplicitEngineDelegate) misses it and push gets no token',
      );
      expect(delegate, lessThan(run));
      expect(run, lessThan(register));
      expect(
        swift,
        isNot(
          matches(
            RegExp(r'class AppDelegate:[^{]*FlutterImplicitEngineDelegate'),
          ),
        ),
      );
      expect(swift, contains('allowHeadlessExecution: true'));
    },
  );

  test('nothing wakes Flutter\'s hidden launch engine', () {
    // FlutterAppDelegate answers plugin lookups on itself by starting a second
    // engine once no window of its own holds a FlutterViewController (always,
    // with scenes): a second main() with no hollow/launch, booting ungated
    // behind the screen. The old `register(with: self)` line did exactly that.
    final swift = _read(appDelegate);
    expect(swift, isNot(contains('register(with: self)')));
    for (final (decl, call) in [
      (
        'override func registrar(forPlugin',
        'flutterEngine.registrar(forPlugin:',
      ),
      ('override func hasPlugin(', 'flutterEngine.hasPlugin('),
      (
        'override func valuePublished(byPlugin',
        'flutterEngine.valuePublished(byPlugin:',
      ),
    ]) {
      expect(_body(swift, decl), contains(call), reason: decl);
    }
    expect(RegExp(r'registrar\(forPlugin:').allMatches(swift).length, 1);
  });

  test('every app channel is registered before didFinishLaunching returns', () {
    final swift = _read(appDelegate);
    final body = _body(swift, didFinish);
    final call = body.indexOf(
      'registerChannels(flutterEngine.binaryMessenger)',
    );
    expect(call, isNonNegative);
    expect(call, lessThan(body.indexOf('return super.application(')));
    final channels = _body(swift, 'private func registerChannels(');
    for (final channel in [
      '"hollow/app_group"',
      '"hollow/launch"',
      '"hollow/sfx"',
      '"hollow/keychain_groups"',
      '"hollow/audio_hardware"',
      '"hollow/privacy"',
      'VideoPoster.channelName',
      '"hollow/relay_triggers"',
      '"hollow/relay_background"',
      '"hollow/storage_background"',
    ]) {
      expect(channels, contains('name: $channel'), reason: channel);
    }
    expect(channels, contains('OsCallController(messenger:'));
    // AppDelegate.window is nil once scenes run: a channel set up behind it
    // never registers, and Dart boots ungated.
    expect(swift, isNot(contains('window?.rootViewController')));
  });

  test('the switcher cover follows the scene, not the application', () {
    final scene = _read(sceneDelegate);
    expect(
      _body(scene, 'override func sceneWillResignActive('),
      contains('coverIfAsked(window)'),
    );
    expect(
      _body(scene, 'override func sceneDidEnterBackground('),
      contains('coverIfAsked(window)'),
    );
    expect(
      _body(scene, 'override func sceneDidBecomeActive('),
      contains('uncover()'),
    );
    final app = _read(appDelegate);
    // A cover left in a disconnected scene's window must not stand in for one.
    expect(
      _body(app, 'func coverIfAsked('),
      contains('cover.window !== window'),
    );
    expect(app, isNot(contains('UIApplication.willResignActiveNotification')));
    expect(app, isNot(contains('let window = window')));
  });
}
