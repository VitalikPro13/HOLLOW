/// The phone composer's text menu offers Paste for an image or copied files
/// on iOS: Flutter's own menu offers Paste only for text, so an image alone on
/// the pasteboard left nothing to tap (Dec 19 iPhone report).
library;

import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/chat/chat_input_shortcuts.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/clipboard_paste.dart';
import 'package:hollow/src/ui/chat/emote_composer.dart';
import 'package:super_clipboard/super_clipboard.dart';

import '../helpers/test_app.dart';

void main() {
  final probe = pasteboardProbe;
  final reader = clipboardOfferReader;
  final writer = pastedImageWriter;
  late List<List<PastedFile>> staged;
  late int probes;

  setUp(() {
    staged = [];
    probes = 0;
    pastedImageWriter = (name, bytes) async => '/data/temp/$name';
    clipboardOfferReader = () async => ClipboardOffer(
          imageFormats: const [Formats.png],
          readImage: (_) async => Uint8List.fromList([1, 2, 3]),
          readText: () async => null,
        );
  });

  tearDown(() {
    pasteboardProbe = probe;
    clipboardOfferReader = reader;
    pastedImageWriter = writer;
  });

  void boardHolds({List<String> images = const [], bool files = false}) {
    pasteboardProbe = () async {
      probes++;
      return (imageTypes: images, hasFiles: files);
    };
  }

  Future<void> openMenu(WidgetTester tester) async {
    final controller = EmoteComposerController();
    final focus = FocusNode();
    addTearDown(controller.dispose);
    addTearDown(focus.dispose);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomCenter,
            child: ChatComposerRow(
              controller: controller,
              focusNode: focus,
              hintText: 'Message b',
              onChanged: (_) {},
              onKey: (_) => KeyEventResult.ignored,
              layerLink: LayerLink(),
              onExpressions: (_) {},
              onSend: () {},
              autofocus: false,
              onPasteFiles: staged.add,
            ),
          ),
        ),
      ),
    ));
    focus.requestFocus();
    await tester.pump();
    tester.state<EditableTextState>(find.byType(EditableText)).showToolbar();
    await tester.pumpAndSettle();
  }

  testWidgets('an image on the iPhone pasteboard gets a Paste that stages it',
      (tester) async {
    boardHolds(images: ['public.png']);
    await openMenu(tester);
    expect(find.text('Paste'), findsOneWidget);
    await tester.tap(find.text('Paste'));
    await tester.pumpAndSettle();
    expect(staged.single.single.name, endsWith('.png'));
    expect(staged.single.single.size, 3);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  testWidgets('copied files get the Paste too', (tester) async {
    boardHolds(files: true);
    await openMenu(tester);
    expect(find.text('Paste'), findsOneWidget);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  testWidgets('nothing but text leaves Flutter its own menu', (tester) async {
    boardHolds();
    await openMenu(tester);
    expect(probes, 1);
    expect(find.text('Paste'), findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  testWidgets("Android keeps Flutter's menu and never probes", (tester) async {
    boardHolds(images: ['public.png']);
    await openMenu(tester);
    expect(probes, 0);
    expect(find.text('Paste'), findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.android));

  // Dec 19 iPhone report: an empty band over the keyboard while the composer
  // was empty, with word suggestions off. Flutter's default autofill hints
  // (an empty list) still put the field into iOS AutoFill.
  testWidgets('the composer never joins OS autofill', (tester) async {
    boardHolds();
    await openMenu(tester);
    final field = tester.widget<EditableText>(find.byType(EditableText));
    expect(field.autofillHints, isNull);
    final config = tester
        .state<EditableTextState>(find.byType(EditableText))
        .textInputConfiguration;
    expect(config.autofillConfiguration.enabled, isFalse);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  testWidgets('no Hollow text field joins OS autofill unless it names hints',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      home: const Scaffold(body: HollowTextField(hintText: 'Search')),
    ));
    expect(tester.widget<EditableText>(find.byType(EditableText)).autofillHints,
        isNull);
  });
}
