/// A push that finds the app dead runs its handler in an isolate that never saw
/// `main()`: the link has to start Firebase there itself. In a file of its own,
/// since a process keeps its Firebase app. An F-Droid tree drops this file
/// (`scripts/fdroid/prepare.sh`).
library;

import 'package:firebase_core/firebase_core.dart';
// ignore: depend_on_referenced_packages
import 'package:firebase_core_platform_interface/test.dart';
import 'package:firebase_messaging/firebase_messaging.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/push/fcm_link.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('a background push starts Firebase in its own isolate', () async {
    setupFirebaseCoreMocks();
    expect(Firebase.apps, isEmpty);

    final push = await fcmLink.backgroundMessage(
      const RemoteMessage(messageId: 'bg-2', data: {'sealed': 'blob-fay'}),
    );

    expect(Firebase.apps, hasLength(1));
    expect(push.id, 'bg-2');
    expect(push.data, {'sealed': 'blob-fay'});
  });
}
