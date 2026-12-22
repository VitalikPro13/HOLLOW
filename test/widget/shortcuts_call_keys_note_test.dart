// The call-keys note on Settings > Shortcuts says what THIS machine does,
// read from the live hotkey backend (a Wayland desktop with the GlobalShortcuts
// portal is system-wide even though it is not X11).
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/hotkey_provider.dart';
import 'package:hollow/src/core/services/hotkeys/hotkey_backend.dart';
import 'package:hollow/src/core/services/hotkeys/hotkey_binding.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/shortcuts_section.dart';

import '../helpers/test_app.dart';

class _Backend implements HotkeyBackend {
  _Backend(this.isSystemWide);
  @override
  final bool isSystemWide;
  @override
  bool canHandle(HotkeyBinding binding) => true;
  @override
  void start(Map<HotkeyAction, HotkeyBinding> bindings,
      HotkeyEdgeCallback onEdge, bool Function() isTextEditing) {}
  @override
  void stop() {}
}

Future<void> _pump(WidgetTester tester, HotkeyBackend? backend) async {
  tester.view.physicalSize = const Size(900, 2400);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      hotkeyControllerProvider.overrideWith((ref) {
        final c = HotkeyController(ref, testPoller: backend);
        ref.onDispose(c.dispose);
        c.init();
        return c;
      }),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: const Scaffold(
        body: SingleChildScrollView(child: ShortcutsSettingsView()),
      ),
    ),
  ));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('a system-wide backend: the note says system-wide', (t) async {
    await _pump(t, _Backend(true));
    expect(find.text('In a call these work system-wide.'), findsOneWidget);
  });

  testWidgets('no system-wide backend: only while focused', (t) async {
    await _pump(t, null);
    expect(find.text('In a call these work only while Hollow is focused.'),
        findsOneWidget);
  });
}
