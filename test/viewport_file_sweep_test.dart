import 'package:fake_async/fake_async.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/ui/chat/viewport_file_sweep.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

class _Positions implements ItemPositionsListener {
  @override
  final ValueNotifier<Iterable<ItemPosition>> itemPositions = ValueNotifier([
    for (final i in [2, 0, 1])
      ItemPosition(index: i, itemLeadingEdge: 0, itemTrailingEdge: 1),
  ]);
}

/// When passes run. What a pass asks for: `widget/album_sweep_test.dart`.
void main() {
  late int walks;
  late List<(int, int)> passes;

  /// Whether the pass of this number (from 1) ended at its cap.
  late bool Function(int pass) capped;

  final albums = collapseChannelAlbums(const [], identityOf: (id) => id);
  final display = [
    for (var i = 0; i < 10; i++)
      ChannelChatMessage(
          senderId: 's', text: '$i', isMe: false, messageId: 'm$i'),
  ];

  ViewportFileSweep make() => ViewportFileSweep(
        positions: _Positions(),
        rows: () {
          walks++;
          return (display: display, albums: albums);
        },
        sweep: (_, _, first, last) async {
          passes.add((first, last));
          return capped(passes.length);
        },
      );

  setUp(() {
    walks = 0;
    passes = [];
    capped = (_) => false;
  });

  test('scrolling walks the history once, when it rests', () {
    fakeAsync((time) {
      final sweep = make();
      for (var frame = 0; frame < 200; frame++) {
        sweep.onMoved();
        time.elapse(const Duration(milliseconds: 16));
      }
      expect(walks, 0);
      time.elapse(const Duration(seconds: 30));
      expect(walks, 1);
      // The three newest rows of ten, counted from the oldest.
      expect(passes, [(7, 9)]);
    });
  });

  test('a scroll while a pass still asks is not put off by the one its cap leaves due',
      () {
    fakeAsync((time) {
      late final ViewportFileSweep sweep;
      capped = (pass) {
        if (pass == 1) sweep.onMoved();
        return pass == 1;
      };
      sweep = make()..onMoved();
      time.elapse(const Duration(seconds: 1));
      expect(passes, hasLength(2));
      time.elapse(const Duration(minutes: 1));
      expect(passes, hasLength(2));
    });
  });

  test('a pass that ended at its cap is followed by one more, until none does',
      () {
    fakeAsync((time) {
      capped = (pass) => pass < 3;
      make().onMoved();
      time.elapse(const Duration(seconds: 1));
      expect(passes, hasLength(1));
      time.elapse(const Duration(minutes: 5));
      expect(passes, hasLength(3));
    });
  });

  test('a closed surface runs no pass, nor the one a cap left due', () {
    fakeAsync((time) {
      capped = (_) => true;
      final waiting = make()..onMoved();
      waiting.dispose();
      time.elapse(const Duration(minutes: 1));
      expect(passes, isEmpty);

      final running = make()..onMoved();
      time.elapse(const Duration(milliseconds: 299));
      capped = (_) {
        running.dispose();
        return true;
      };
      time.elapse(const Duration(minutes: 1));
      expect(passes, hasLength(1));
      expect(time.pendingTimers, isEmpty);
    });
  });
}
