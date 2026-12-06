import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/fold_text.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';

/// One grapheme cluster, 7 characters as Rust counts them, 25 UTF-8 bytes.
const _family = '\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}';

TextEditingValue _value(String text) => TextEditingValue(
  text: text,
  selection: TextSelection.collapsed(offset: text.length),
);

/// What a field with [formatters] holds after [typed] is added to [before].
String _typeInto(
  List<TextInputFormatter> formatters,
  String before,
  String typed,
) {
  var value = _value('$before$typed');
  for (final f in formatters) {
    value = f.formatEditUpdate(_value(before), value);
  }
  return value.text;
}

/// The family emoji that fit [chars] characters, as the Rust test
/// `rev260_*_the_app_allows_is_accepted` counts them.
int _familiesIn(int chars) => chars ~/ 7;

void main() {
  test('a family emoji is one grapheme but seven characters and 25 bytes', () {
    expect(_family.characters.length, 1);
    expect(FoldText.chars(_family), 7);
  });

  for (final (field, max, fits) in [
    ('nickname', FoldText.nicknameChars, FoldText.nicknameFits),
    ('server name', FoldText.serverNameChars, FoldText.serverNameFits),
    ('channel, category or label name', FoldText.nameChars, FoldText.nameFits),
  ]) {
    group(field, () {
      final formatters = FoldText.nameFormatters(max);
      final n = _familiesIn(max);

      test('takes the longest emoji name Rust takes', () {
        final longest = _family * n;
        expect(fits(longest), isTrue);
        expect(_typeInto(formatters, _family * (n - 1), _family), longest);
      });

      test('one more emoji never lands, so no save is refused for it', () {
        expect(fits(_family * (n + 1)), isFalse);
        expect(_typeInto(formatters, _family * n, _family), _family * n);
      });

      test('a paste keeps the whole emoji that fit', () {
        final pasted = _typeInto(formatters, '', _family * (n + 3));
        expect(pasted, _family * n);
        expect(fits(pasted), isTrue);
      });

      test('a control character never reaches the name', () {
        expect(fits('a\tb'), isFalse);
        expect(_typeInto(formatters, 'a', '\tb'), 'ab');
      });

      test('plain text counts one per letter', () {
        expect(fits('n' * max), isTrue);
        expect(fits('n' * (max + 1)), isFalse);
      });
    });
  }

  group('description', () {
    final formatters = FoldText.descriptionFormatters();
    final n = FoldText.descriptionBytes ~/ 25;

    test('takes the longest emoji description Rust takes, by bytes', () {
      expect(FoldText.descriptionFits(_family * n), isTrue);
      expect(_typeInto(formatters, _family * (n - 1), _family), _family * n);
    });

    test('one more emoji never lands', () {
      expect(FoldText.descriptionFits(_family * (n + 1)), isFalse);
      expect(_typeInto(formatters, _family * n, _family), _family * n);
    });

    test('a description keeps its line breaks', () {
      expect(_typeInto(formatters, 'one', '\ntwo'), 'one\ntwo');
      expect(FoldText.descriptionFits('one\ntwo'), isTrue);
    });
  });

  testWidgets('a name prompt holding a name Rust refuses says why', (
    tester,
  ) async {
    late BuildContext ctx;
    await tester.pumpWidget(
      MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Builder(
            builder: (context) {
              ctx = context;
              return const SizedBox();
            },
          ),
        ),
      ),
    );
    // A name from before the bound: the field holds it, the save says why.
    promptForName(
      context: ctx,
      title: 'Rename category',
      confirmLabel: 'Rename',
      initial: _family * (_familiesIn(FoldText.nameChars) + 1),
      inputFormatters: FoldText.nameFormatters(FoldText.nameChars),
      validator: (name) =>
          FoldText.nameFits(name) ? null : foldTooLong('That name'),
    );
    await tester.pumpAndSettle();
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(find.text(foldTooLong('That name')), findsOneWidget);
  });
}
