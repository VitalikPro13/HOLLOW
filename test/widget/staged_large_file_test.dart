/// A file over the send limit is left out of the composer with one notice;
/// the rest of the batch still stages (Hollow Share, the old way past 34 MB,
/// is gone).
library;

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';

const _small = StagedAttachment(path: '/x/a.png', name: 'a.png', sizeBytes: 1024);
const _atLimit =
    StagedAttachment(path: '/x/b.zip', name: 'b.zip', sizeBytes: kMaxFileSendBytes);
const _big = StagedAttachment(
    path: '/x/movie.mkv', name: 'movie.mkv', sizeBytes: kMaxFileSendBytes + 1);
const _big2 = StagedAttachment(
    path: '/x/disk.iso', name: 'disk.iso', sizeBytes: 3 * kMaxFileSendBytes);

Future<BuildContext> _host(WidgetTester tester) async {
  late BuildContext ctx;
  await tester.pumpWidget(MaterialApp(
    theme: HollowThemeData.dark(),
    home: Scaffold(body: Builder(builder: (c) {
      ctx = c;
      return const SizedBox.expand();
    })),
  ));
  return ctx;
}

Future<List<StagedAttachment>> _admit(
    WidgetTester tester, List<StagedAttachment> incoming) async {
  final ctx = await _host(tester);
  List<StagedAttachment>? out;
  admitStagedAttachments(ctx, current: const [], incoming: incoming)
      .then((v) => out = v);
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 300));
  expect(find.byType(HollowDialog), findsNothing,
      reason: 'a large file is refused with a notice, never a question');
  expect(out, isNotNull, reason: 'admit waits on nothing');
  return out!;
}

Future<void> _drain(WidgetTester tester) async {
  await tester.pump(const Duration(seconds: 10));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('one file over the limit is left out and named, the rest stays',
      (tester) async {
    final out = await _admit(tester, const [_small, _big, _atLimit]);
    expect(out, const [_small, _atLimit]);
    expect(find.text(fileTooLargeNotice('movie.mkv')), findsOneWidget);
    await _drain(tester);
  });

  testWidgets('several files over the limit get one notice with a count',
      (tester) async {
    final out = await _admit(tester, const [_big, _small, _big2]);
    expect(out, const [_small]);
    expect(find.text(filesTooLargeNotice(2)), findsOneWidget);
    await _drain(tester);
  });

  testWidgets('nothing over the limit says nothing', (tester) async {
    final out = await _admit(tester, const [_small, _atLimit]);
    expect(out, const [_small, _atLimit]);
    expect(find.textContaining('too big to send'), findsNothing);
    await _drain(tester);
  });

  test('a send that skipped admit leaves no row for a file over the limit',
      () async {
    final rows = <String>[];
    final sent = <String>[];
    final out = await sendStagedAttachments(
      items: const [_big, _small],
      caption: 'hi',
      addOptimistic: (item, _, _, _) => rows.add(item.name),
      send: (item, _, _, _) async => sent.add(item.name),
      mintId: () => 'm1test',
    );
    expect(rows, ['a.png']);
    expect(sent, ['a.png']);
    expect(out.failed, 1);
    expect(stagedSendFailureMessage(out.failed, out.firstError),
        fileTooLargeNotice('movie.mkv'));
  });

  test('the copy reads as one plain sentence pair', () {
    for (final s in [
      fileTooLargeNotice('movie.mkv'),
      filesTooLargeNotice(2),
      kVoiceMessageTooLargeNotice,
    ]) {
      expect(s, contains('Hollow sends files up to 34 MB.'));
      expect(s.contains('—') || s.contains(':'), isFalse, reason: s);
    }
  });
}
