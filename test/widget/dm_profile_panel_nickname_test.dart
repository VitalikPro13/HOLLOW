import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/local_nickname_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/dm_profile_panel.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Sets a nickname without the settings write, which needs the FFI.
class _Nicknames extends LocalNicknameNotifier {
  @override
  Map<String, String> build() {
    const nicks = {kFriendPeerId1: 'my bro'};
    setLocalNicknamesRef(nicks);
    return nicks;
  }
}

/// Every FFI call the panel makes answers "nothing here".
class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future.value(null);
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  tearDown(() => setLocalNicknamesRef(const {}));

  testWidgets('under a private nickname the DM panel shows their own name',
      (tester) async {
    tester.view.physicalSize = const Size(1200, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        localNicknameProvider.overrideWith(_Nicknames.new),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: Row(children: [
            Spacer(),
            SizedBox(width: 320, child: DmProfilePanel(peerId: kFriendPeerId1)),
          ]),
        ),
      ),
    ));
    await tester.pump();

    final own = publicNameForPeer(null, kFriendPeerId1);
    expect(find.text('my bro'), findsOneWidget, reason: 'the nickname is the title');
    expect(find.text(own), findsWidgets,
        reason: 'the subtitle is the name everyone else sees, not the nickname again');
  });
}
