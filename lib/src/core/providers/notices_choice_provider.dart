import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// The saved answer: `1` yes, `0` no, nothing while the question is open.
const kNoticesChoiceKey = 'news_and_notices';

/// Whether this build asks before it fetches news and outage notices from
/// anonlisten.com. F-Droid counts a request the person never agreed to as
/// tracking; every other build fetches them from the start.
final noticesAskFirstProvider = Provider<bool>((_) => kFdroidBuild);

enum NoticesChoice {
  /// The saved answer is not read yet, or cannot be: no request, no question.
  unread,
  unanswered,
  off,
  on,
}

/// The news and status feeds run only while this is [NoticesChoice.on].
class NoticesChoiceNotifier extends Notifier<NoticesChoice> {
  @override
  NoticesChoice build() => ref.watch(noticesAskFirstProvider)
      ? NoticesChoice.unread
      : NoticesChoice.on;

  /// Called from the shell's `_bootstrap`, once the store is open.
  Future<void> load() async {
    if (!ref.read(noticesAskFirstProvider)) return;
    try {
      final saved = await storage_api.loadSetting(key: kNoticesChoiceKey);
      state = switch (saved) {
        '1' => NoticesChoice.on,
        '0' => NoticesChoice.off,
        _ => NoticesChoice.unanswered,
      };
    } catch (_) {}
  }

  /// Counts the answers: only the newest one stands.
  int _answers = 0;

  /// A no holds at once, even when it cannot be saved; a yes only once it is,
  /// and never over a no given meanwhile.
  Future<void> choose(bool on) async {
    final answer = ++_answers;
    if (!on) state = NoticesChoice.off;
    await _save(on);
    if (!on) return;
    if (answer == _answers) {
      state = NoticesChoice.on;
    } else if (state == NoticesChoice.off) {
      // The yes may have landed on disk after the no.
      await _save(false);
    }
  }

  Future<void> _save(bool on) =>
      storage_api.saveSetting(key: kNoticesChoiceKey, value: on ? '1' : '0');
}

final noticesChoiceProvider =
    NotifierProvider<NoticesChoiceNotifier, NoticesChoice>(
        NoticesChoiceNotifier.new);
