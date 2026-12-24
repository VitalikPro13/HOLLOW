import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;

/// Where a direction of a channel's peek stands.
enum PeekStatus {
  idle,
  loading,
  start,
  boundCleared,
  boundRetention,
  nobody,
  notKept,
  unavailable,

  /// Pins: every pinned post asked was answered.
  done,
}

/// A peeked row's file, as far as Dart may know it: never its id or content hash,
/// so nothing can ask for the file.
@immutable
class PeekedFile {
  final bool named;
  final String name;
  final int size;
  const PeekedFile({required this.named, required this.name, required this.size});
}

/// One channel's rows shown from another member's copy past this device's history
/// window (T5). In memory only, read-only, dropped with the pane.
@immutable
class ChannelPeek {
  /// Oldest first.
  final List<ChannelChatMessage> rows;
  final Map<String, PeekedFile> files;
  final int bytes;
  final PeekStatus older;

  /// Only while [detached].
  final PeekStatus newer;

  /// The newest peeked rows were let go: a stretch lies between the cache and the
  /// rows this device keeps, and the list shows only the cache.
  final bool detached;

  /// Moves when a Busy wait ends: the pager looks again.
  final int nudge;

  /// Pinned posts past the window (T5b), by id, each as its pinner vouches; read-only.
  final Map<String, ChannelChatMessage> pinned;
  final int pinnedBytes;
  final PeekStatus pinsStatus;

  /// Pinned posts asked that no member online answered.
  final Set<String> pinsMissing;

  const ChannelPeek({
    this.rows = const [],
    this.files = const {},
    this.bytes = 0,
    this.older = PeekStatus.idle,
    this.newer = PeekStatus.idle,
    this.detached = false,
    this.nudge = 0,
    this.pinned = const {},
    this.pinnedBytes = 0,
    this.pinsStatus = PeekStatus.idle,
    this.pinsMissing = const {},
  });

  ChannelPeek copyWith({
    List<ChannelChatMessage>? rows,
    Map<String, PeekedFile>? files,
    int? bytes,
    PeekStatus? older,
    PeekStatus? newer,
    bool? detached,
    int? nudge,
    Map<String, ChannelChatMessage>? pinned,
    int? pinnedBytes,
    PeekStatus? pinsStatus,
    Set<String>? pinsMissing,
  }) =>
      ChannelPeek(
        rows: rows ?? this.rows,
        files: files ?? this.files,
        bytes: bytes ?? this.bytes,
        older: older ?? this.older,
        newer: newer ?? this.newer,
        detached: detached ?? this.detached,
        nudge: nudge ?? this.nudge,
        pinned: pinned ?? this.pinned,
        pinnedBytes: pinnedBytes ?? this.pinnedBytes,
        pinsStatus: pinsStatus ?? this.pinsStatus,
        pinsMissing: pinsMissing ?? this.pinsMissing,
      );

  Set<String> get ids => {for (final r in rows) if (r.messageId != null) r.messageId!};
}

/// How a peek command reaches the node; tests replace it.
typedef PeekSend = Future<void> Function(String serverId, String channelId,
    int request, bool newer, (int, String)? from);
typedef PeekClose = Future<void> Function(String serverId, String channelId);

final peekSendProvider = Provider<PeekSend>((ref) => (sid, cid, request, newer, from) =>
    network_api.peekChannelHistory(
        serverId: sid,
        channelId: cid,
        request: request,
        newer: newer,
        fromTs: from?.$1,
        fromMid: from?.$2));

/// How a pins command reaches the node; tests replace it.
typedef PinsSend = Future<void> Function(String serverId, String channelId, int request, int page);

final pinsSendProvider = Provider<PinsSend>((ref) => (sid, cid, request, page) =>
    network_api.peekPinnedMessages(serverId: sid, channelId: cid, request: request, page: page));

final peekCloseProvider = Provider<PeekClose>(
    (ref) => (sid, cid) => network_api.peekClosed(serverId: sid, channelId: cid));

/// A server's channels as Rust judges them (`ChannelFfi.me_can_see`); tests replace it.
final peekChannelsProvider =
    Provider<Future<Map<String, ChannelInfo>> Function(String serverId)>((ref) => ChannelListNotifier.fetchChannels);

/// Whether this device keeps a history window (a peek is its twin of the hole fill);
/// tests replace it.
final peekWindowedProvider = Provider<bool Function()>(
    (ref) => () => ref.read(historyWindowProvider).valueOrNull != null);

class _PeekedChange {
  final String messageId;
  final int? deletedAt;
  final String? newText;
  final int? editedAt;
  const _PeekedChange(this.messageId, this.deletedAt, this.newText, this.editedAt);
}

class _Open {
  final int request;
  final bool newer;
  final (int, String)? cursor;
  final Timer safety;
  _Open(this.request, this.newer, this.cursor, this.safety);
}

class ChannelPeekNotifier extends Notifier<Map<String, ChannelPeek>> {
  /// The trim target and the most one channel's cache ever holds.
  static const softRows = ChannelChatNotifier.softCap;
  static const hardRows = ChannelChatNotifier.hardCap;
  static const softBytes = 8 * 1024 * 1024;
  static const hardBytes = 16 * 1024 * 1024;

  /// In all channels; past it the least recently used OTHER cache goes.
  static const allRows = 5000;
  static const allBytes = 40 * 1024 * 1024;

  /// Pinned posts a channel's cache holds (two pins asks of 32), and in all channels
  /// (the node's `history_peek::PINS_*` mirror these).
  static const pinsRows = 64;
  static const pinsBytes = 4 * 1024 * 1024;
  static const allPinsRows = 256;
  static const pinsPage = 32;

  /// The most one page can bring (a Newer page's rows, the node's event budget).
  static const pageRows = 200;
  static const pageBytes = 4 * 1024 * 1024;

  /// Outlasts the node's own hand-on chain (four devices, 20 s each).
  static const safety = Duration(seconds: 90);

  final Map<String, _Open> _open = {};
  final Map<String, int> _panes = {};
  final Map<String, int> _used = {};
  final Map<String, Timer> _retry = {};

  /// A pins command the node answered Busy, asked again after its wait (F5).
  final Map<String, Timer> _pinsRetry = {};
  int _seq = 0;
  int _clock = 0;

  @override
  Map<String, ChannelPeek> build() {
    // Access lost (ChannelFfi.me_can_see, never a ladder of our own): its peek goes.
    ref.listen<Map<String, ChannelInfo>>(channelListProvider, (_, channels) {
      final sid = ref.read(selectedServerProvider);
      if (sid == null) return;
      for (final key in state.keys.where((k) => k.startsWith('$sid:')).toList()) {
        final cid = key.substring(sid.length + 1);
        if (channels[cid]?.meCanSee == false) drop(sid, cid);
      }
    });
    ref.onDispose(() {
      for (final o in _open.values) {
        o.safety.cancel();
      }
      for (final t in [..._retry.values, ..._pinsRetry.values]) {
        t.cancel();
      }
    });
    return const {};
  }

  static String keyOf(String serverId, String channelId) => '$serverId:$channelId';

  void paneOpened(String serverId, String channelId) {
    final key = keyOf(serverId, channelId);
    _panes[key] = (_panes[key] ?? 0) + 1;
  }

  /// The last pane of the channel closed: its peek goes.
  void paneClosed(String serverId, String channelId) {
    final key = keyOf(serverId, channelId);
    final left = (_panes[key] ?? 1) - 1;
    if (left > 0) {
      _panes[key] = left;
      return;
    }
    _panes.remove(key);
    drop(serverId, channelId);
  }

  bool _openFor(String key) => _open.containsKey(key);

  /// Asks the rows below the oldest peeked row (or below what this device keeps).
  /// Nothing while one ask of the channel is open, at a status that waits, or when a
  /// whole page could pass the caps (scrolling stops until a trim makes room).
  bool loadOlder(String serverId, String channelId, {bool again = false}) {
    final key = keyOf(serverId, channelId);
    if (!_mayAsk(key)) return false;
    final peek = state[key] ?? const ChannelPeek();
    if (!_statusAllows(peek.older, again) || !_room(peek)) return false;
    final cursor = _olderNext[key] ?? _keyOfRow(peek.rows.isEmpty ? null : peek.rows.first);
    _send(key, serverId, channelId, newer: false, cursor: cursor);
    _put(key, peek.copyWith(older: PeekStatus.loading));
    return true;
  }

  /// While [ChannelPeek.detached]: asks the rows after the newest peeked row.
  bool loadNewer(String serverId, String channelId, {bool again = false}) {
    final key = keyOf(serverId, channelId);
    if (!_mayAsk(key)) return false;
    final peek = state[key];
    if (peek == null || !peek.detached || peek.rows.isEmpty) return false;
    if (!_statusAllows(peek.newer, again) || !_room(peek)) return false;
    final cursor = _newerNext[key] ?? _keyOfRow(peek.rows.last);
    _send(key, serverId, channelId, newer: true, cursor: cursor);
    _put(key, peek.copyWith(newer: PeekStatus.loading));
    return true;
  }

  final Map<String, (int, String)?> _olderNext = {};
  final Map<String, (int, String)?> _newerNext = {};

  bool _mayAsk(String key) =>
      _panes.containsKey(key) && !_openFor(key) && ref.read(peekWindowedProvider)();

  static bool _statusAllows(PeekStatus s, bool again) =>
      s == PeekStatus.idle ||
      (again && (s == PeekStatus.nobody || s == PeekStatus.notKept));

  static bool _room(ChannelPeek p) =>
      p.rows.length + pageRows <= hardRows && p.bytes + pageBytes <= hardBytes;

  static (int, String)? _keyOfRow(ChannelChatMessage? m) =>
      m == null ? null : (m.timestamp.millisecondsSinceEpoch, m.messageId ?? '');

  void _send(String key, String serverId, String channelId,
      {required bool newer, required (int, String)? cursor}) {
    final request = ++_seq;
    _open.remove(key)?.safety.cancel();
    _open[key] = _Open(request, newer, cursor, Timer(safety, () => _expire(key, request)));
    ref.read(peekSendProvider)(serverId, channelId, request, newer, cursor).catchError((_) {});
  }

  void _expire(String key, int request) {
    final open = _open[key];
    if (open == null || open.request != request) return;
    _open.remove(key);
    final peek = state[key];
    if (peek == null) return;
    _put(key, open.newer ? peek.copyWith(newer: PeekStatus.idle) : peek.copyWith(older: PeekStatus.idle));
  }

  /// The node's one answer to a peek command.
  void onPage(network_api.NetworkEvent_ChannelOlderPage page) {
    final key = keyOf(page.serverId, page.channelId);
    final open = _open[key];
    if (open == null || open.request != page.request || open.newer != page.newer) return;
    if (!_panes.containsKey(key)) return;
    open.safety.cancel();
    _open.remove(key);
    final peek = state[key] ?? const ChannelPeek();
    final saved = ref.read(channelChatProvider)[key] ?? const <ChannelChatMessage>[];
    final savedIds = {for (final m in saved) if (m.messageId != null) m.messageId!};
    // Belt: inside the stretch asked, whatever the node let through.
    final cursor = open.cursor;
    final oldestSaved = _keyOfRow(ref
        .read(channelChatProvider.notifier)
        .oldestPostOf(page.serverId, page.channelId));
    bool inside((int, String) k) => page.newer
        ? (cursor == null || _cmp(k, cursor) > 0) && (oldestSaved == null || _cmp(k, oldestSaved) < 0)
        : (cursor == null || _cmp(k, cursor) < 0);
    if (!page.rows.every((r) => inside((r.timestamp, r.messageId)))) {
      _put(key, page.newer ? peek.copyWith(newer: PeekStatus.idle) : peek.copyWith(older: PeekStatus.idle));
      return;
    }
    final held = {...peek.ids};
    final files = Map.of(peek.files);
    var bytes = peek.bytes;
    final fresh = <ChannelChatMessage>[];
    // A row we show that comes back with a later verified edit takes it (the node keeps
    // the newest copy it verified, so both sides show one version).
    final newer = <String, ChannelChatMessage>{};
    for (final r in page.rows) {
      if (savedIds.contains(r.messageId)) continue;
      if (!held.add(r.messageId)) {
        final old = peek.rows.where((m) => m.messageId == r.messageId).firstOrNull;
        final edited = r.editedAt?.toInt();
        if (old != null && edited != null && edited > (old.editedAt?.millisecondsSinceEpoch ?? -1)) {
          final m = _hydrate(r);
          newer[r.messageId] = m;
          bytes += bytesOf(m) - bytesOf(old);
        }
        continue;
      }
      final m = _hydrate(r);
      fresh.add(m);
      bytes += bytesOf(m);
      final f = r.file;
      if (f != null) {
        files[r.messageId] = PeekedFile(named: f.named, name: f.name, size: f.size.toInt());
        bytes += f.name.length * 2;
      }
    }
    final next = page.nextTs == null ? null : (page.nextTs!.toInt(), page.nextMid ?? '');
    final kept = newer.isEmpty ? peek.rows : [for (final m in peek.rows) newer[m.messageId] ?? m];
    var updated = peek.copyWith(rows: kept, files: files, bytes: bytes);
    if (page.newer) {
      updated = updated.copyWith(rows: [...updated.rows, ...fresh]);
      if (next != null) _newerNext[key] = next;
      if (page.end == network_api.PeekEndFfi.joined) {
        _newerNext.remove(key);
        updated = updated.copyWith(detached: false, newer: PeekStatus.idle);
      } else {
        updated = updated.copyWith(newer: _statusOf(page.end));
      }
    } else {
      updated = updated.copyWith(rows: [...fresh, ...updated.rows], older: _statusOf(page.end));
      if (next != null) _olderNext[key] = next;
    }
    if (page.end == network_api.PeekEndFfi.busy) {
      _retry.remove(key)?.cancel();
      _retry[key] = Timer(Duration(milliseconds: page.retryMs), () {
        _retry.remove(key);
        final now = state[key];
        if (now != null) _put(key, now.copyWith(nudge: now.nudge + 1));
      });
    }
    _put(key, updated);
    _keepTotal(key);
    _replayPending(key);
  }

  /// Live changes heard while an ask of the channel was open: its page, judged before
  /// them and handed over after, takes them too.
  final Map<String, List<_PeekedChange>> _pending = {};
  static const pendingMax = 64;

  /// A live deletion or edit of a row shown from a peek, verified by the node as one of
  /// a kept row would be. Never reaches the saved list.
  void applyChange(String serverId, String channelId, String messageId,
      {int? deletedAt, String? newText, int? editedAt}) {
    final key = keyOf(serverId, channelId);
    final change = _PeekedChange(messageId, deletedAt, newText, editedAt);
    if (_open.containsKey(key) || _openPins.containsKey(key)) {
      final list = _pending.putIfAbsent(key, () => []);
      list.add(change);
      if (list.length > pendingMax) list.removeAt(0);
    }
    _apply(key, change);
  }

  void _replayPending(String key) {
    final list = _pending.remove(key);
    if (list == null) return;
    for (final c in list) {
      _apply(key, c);
    }
  }

  void _apply(String key, _PeekedChange c) {
    final peek = state[key];
    if (peek == null) return;
    final pin = peek.pinned[c.messageId];
    if (pin != null) {
      final pinned = Map.of(peek.pinned);
      var pinnedBytes = peek.pinnedBytes - bytesOf(pin);
      if (c.deletedAt != null) {
        pinned.remove(c.messageId);
      } else if (c.newText != null && c.editedAt != null) {
        final m = pin.copyWith(text: c.newText, editedAt: DateTime.fromMillisecondsSinceEpoch(c.editedAt!));
        pinned[c.messageId] = m;
        pinnedBytes += bytesOf(m);
      }
      _put(key, peek.copyWith(pinned: pinned, pinnedBytes: pinnedBytes));
    }
    _applyToRows(key, c);
  }

  void _applyToRows(String key, _PeekedChange c) {
    final peek = state[key];
    if (peek == null) return;
    final at = peek.rows.indexWhere((m) => m.messageId == c.messageId);
    if (at < 0) return;
    final old = peek.rows[at];
    final rows = [...peek.rows];
    final files = Map.of(peek.files);
    var bytes = peek.bytes - bytesOf(old);
    if (c.deletedAt != null) {
      rows.removeAt(at);
      final f = files.remove(c.messageId);
      if (f != null) bytes -= f.name.length * 2;
    } else if (c.newText != null && c.editedAt != null) {
      final m = old.copyWith(text: c.newText, editedAt: DateTime.fromMillisecondsSinceEpoch(c.editedAt!));
      rows[at] = m;
      bytes += bytesOf(m);
    } else {
      return;
    }
    _put(key, peek.copyWith(rows: rows, files: files, bytes: bytes));
  }

  final Map<String, _Open> _openPins = {};

  /// Asks the pinned posts of a channel this device lacks past its window (T5b), page
  /// [page] of them (32 a page, the newest pins first). The node picks them from the
  /// pin set alone, never from what this cache or the pane shows. One ask a channel.
  bool loadPinned(String serverId, String channelId, {int page = 0}) {
    final key = keyOf(serverId, channelId);
    if (!_panes.containsKey(key) || _openPins.containsKey(key) || !ref.read(peekWindowedProvider)()) return false;
    final peek = state[key] ?? const ChannelPeek();
    // Every open of the pins asks again (pins change); the node's buckets bound it.
    if (peek.pinsStatus == PeekStatus.loading) return false;
    final request = ++_seq;
    _openPins[key] = _Open(request, false, (page, ''), Timer(safety, () => _expirePins(key, request)));
    ref.read(pinsSendProvider)(serverId, channelId, request, page).catchError((_) {});
    _put(key, peek.copyWith(pinsStatus: PeekStatus.loading, pinsMissing: page == 0 ? const {} : null));
    return true;
  }

  void _expirePins(String key, int request) {
    final open = _openPins[key];
    if (open == null || open.request != request) return;
    _openPins.remove(key);
    final peek = state[key];
    if (peek != null) _put(key, peek.copyWith(pinsStatus: PeekStatus.idle));
  }

  /// One answer of the node to a pins command: the rows found (more may follow while
  /// the end is More), and on the last, the ids nobody answered.
  void onPinnedPage(network_api.NetworkEvent_ChannelPinnedPage page) {
    final key = keyOf(page.serverId, page.channelId);
    final open = _openPins[key];
    if (open == null || open.request != page.request || !_panes.containsKey(key)) return;
    final peek = state[key] ?? const ChannelPeek();
    final saved = ref.read(channelChatProvider)[key] ?? const <ChannelChatMessage>[];
    final savedIds = {for (final m in saved) if (m.messageId != null) m.messageId!};
    final pinned = Map.of(peek.pinned);
    var bytes = peek.pinnedBytes;
    for (final r in page.rows) {
      if (savedIds.contains(r.messageId)) continue;
      final old = pinned[r.messageId];
      final edited = r.editedAt?.toInt();
      if (old != null && !(edited != null && edited > (old.editedAt?.millisecondsSinceEpoch ?? -1))) continue;
      final m = _hydrate(r);
      if (old == null && (pinned.length >= pinsRows || bytes + bytesOf(m) > pinsBytes)) continue;
      if (old != null) bytes -= bytesOf(old);
      pinned[r.messageId] = m;
      bytes += bytesOf(m);
    }
    var updated = peek.copyWith(pinned: pinned, pinnedBytes: bytes);
    final busy = page.end == network_api.PeekEndFfi.busy;
    if (page.end != network_api.PeekEndFfi.more) {
      open.safety.cancel();
      _openPins.remove(key);
      final missing = {...peek.pinsMissing, ...page.missing}..removeAll(pinned.keys);
      // Busy: the same page is asked again once the node's wait is over, still loading.
      updated = updated.copyWith(pinsStatus: busy ? PeekStatus.loading : _pinsStatusOf(page.end), pinsMissing: missing);
    }
    if (busy) {
      final sid = page.serverId, cid = page.channelId, again = open.cursor?.$1 ?? 0;
      _pinsRetry.remove(key)?.cancel();
      _pinsRetry[key] = Timer(Duration(milliseconds: page.retryMs), () {
        _pinsRetry.remove(key);
        final now = state[key];
        if (now == null || !_panes.containsKey(key)) return;
        _put(key, now.copyWith(pinsStatus: PeekStatus.idle));
        loadPinned(sid, cid, page: again);
      });
    }
    _put(key, updated);
    _keepPinsTotal(key);
    if (!_openPins.containsKey(key)) _replayPending(key);
    // A full first page of asks: the next 32 pins.
    final firstPage = open.cursor?.$1 == 0;
    if (page.end == network_api.PeekEndFfi.done && firstPage && page.rows.length + page.missing.length >= pinsPage) {
      loadPinned(page.serverId, page.channelId, page: 1);
    }
  }

  static PeekStatus _pinsStatusOf(network_api.PeekEndFfi end) => switch (end) {
        network_api.PeekEndFfi.done => PeekStatus.done,
        network_api.PeekEndFfi.nobody => PeekStatus.nobody,
        network_api.PeekEndFfi.notKept => PeekStatus.notKept,
        network_api.PeekEndFfi.unavailable => PeekStatus.unavailable,
        network_api.PeekEndFfi.busy => PeekStatus.idle,
        _ => PeekStatus.done,
      };

  void _keepPinsTotal(String keep) {
    while (state.values.fold<int>(0, (s, p) => s + p.pinned.length) > allPinsRows) {
      final others = state.keys.where((k) => k != keep && (state[k]?.pinned.isNotEmpty ?? false)).toList()
        ..sort((a, b) => (_used[a] ?? 0).compareTo(_used[b] ?? 0));
      if (others.isEmpty) return;
      final k = others.first;
      _put(k, state[k]!.copyWith(pinned: const {}, pinnedBytes: 0, pinsStatus: PeekStatus.idle, pinsMissing: const {}));
    }
  }

  /// Jump to a peeked pinned post (T5b): the channel's scroll cache restarts as an island
  /// holding only that row, detached; scrolling up or down peeks around it. Any scroll
  /// ask in flight is forgotten so its page never lands in the island. False when the
  /// cache holds no such pin.
  bool jumpToPeeked(String serverId, String channelId, String messageId) {
    final key = keyOf(serverId, channelId);
    final peek = state[key];
    final pin = peek?.pinned[messageId];
    if (peek == null || pin == null) return false;
    _open.remove(key)?.safety.cancel();
    _retry.remove(key)?.cancel();
    final at = _keyOfRow(pin)!;
    _olderNext[key] = at;
    _newerNext[key] = at;
    _put(key, peek.copyWith(rows: [pin], files: const {}, bytes: bytesOf(pin), older: PeekStatus.idle, newer: PeekStatus.idle, detached: true));
    return true;
  }

  static int _cmp((int, String) a, (int, String) b) {
    final t = a.$1.compareTo(b.$1);
    return t != 0 ? t : a.$2.compareTo(b.$2);
  }

  static PeekStatus _statusOf(network_api.PeekEndFfi end) => switch (end) {
        network_api.PeekEndFfi.more ||
        network_api.PeekEndFfi.busy ||
        network_api.PeekEndFfi.joined ||
        network_api.PeekEndFfi.done =>
          PeekStatus.idle,
        network_api.PeekEndFfi.start => PeekStatus.start,
        network_api.PeekEndFfi.boundCleared => PeekStatus.boundCleared,
        network_api.PeekEndFfi.boundRetention => PeekStatus.boundRetention,
        network_api.PeekEndFfi.nobody => PeekStatus.nobody,
        network_api.PeekEndFfi.notKept => PeekStatus.notKept,
        network_api.PeekEndFfi.unavailable => PeekStatus.unavailable,
      };

  static ChannelChatMessage _hydrate(network_api.PeekRowFfi r) {
    final reactions = <String, List<String>>{};
    for (final x in r.reactions) {
      reactions.putIfAbsent(x.emoji, () => []).add(x.peerId);
    }
    return ChannelChatMessage(
      senderId: r.senderId,
      text: r.text,
      isMe: false,
      timestamp: DateTime.fromMillisecondsSinceEpoch(r.timestamp.toInt()),
      messageId: r.messageId,
      editedAt: r.editedAt == null ? null : DateTime.fromMillisecondsSinceEpoch(r.editedAt!.toInt()),
      replyToMid: r.replyTo,
      reactions: reactions,
      linkPreview: r.linkPreview,
      albumId: r.albumId,
    );
  }

  /// What one row costs the cache.
  static int bytesOf(ChannelChatMessage m) {
    final lp = m.linkPreview;
    final card = lp == null
        ? 0
        : (lp.title.length + lp.description.length + lp.url.length) * 2 + (lp.thumbWebpB64?.length ?? 0);
    return m.text.length * 2 + card + 64;
  }

  /// A pager's trim: keep rows [start, end) of the cache. Letting the newest go opens
  /// the stretch between the cache and the rows kept; letting the oldest go lets
  /// scrolling up ask again.
  void trim(String serverId, String channelId, int start, int end) {
    final key = keyOf(serverId, channelId);
    final peek = state[key];
    if (peek == null || start < 0 || end > peek.rows.length || start >= end) return;
    if (start == 0 && end == peek.rows.length) return;
    final kept = peek.rows.sublist(start, end);
    final ids = {for (final m in kept) if (m.messageId != null) m.messageId!};
    var updated = peek.copyWith(
      rows: kept,
      files: {for (final e in peek.files.entries) if (ids.contains(e.key)) e.key: e.value},
      bytes: kept.fold<int>(0, (s, m) => s + bytesOf(m) + (peek.files[m.messageId]?.name.length ?? 0) * 2),
    );
    final openDir = _open[key]?.newer;
    if (end < peek.rows.length) {
      if (openDir == true) _open.remove(key)?.safety.cancel();
      _newerNext.remove(key);
      updated = updated.copyWith(detached: true, newer: PeekStatus.idle);
    }
    if (start > 0) {
      if (openDir == false) _open.remove(key)?.safety.cancel();
      _olderNext.remove(key);
      updated = updated.copyWith(older: PeekStatus.idle);
    }
    _put(key, updated);
  }

  /// A prune took saved rows at or below the oldest one in memory: a peek joined there
  /// would skip them. A reader among the peeked rows keeps them, detached, so scrolling
  /// down fills the stretch; otherwise the peek goes and is asked again below the oldest
  /// row kept. An ask answered from before the prune lands nowhere.
  void savedTopPruned(String serverId, String channelId, {String? readerId}) {
    final key = keyOf(serverId, channelId);
    final peek = state[key];
    final reading = peek != null && peek.rows.isNotEmpty && peek.ids.contains(readerId);
    if (!reading) {
      drop(serverId, channelId);
      return;
    }
    // A Newer page may have been judged joined against the rows before the prune.
    if (_open[key]?.newer == true) _open.remove(key)?.safety.cancel();
    _newerNext.remove(key);
    _put(key, peek.copyWith(detached: true, newer: PeekStatus.idle));
  }

  /// A window change, a hole closing or a reopen: a channel told Unavailable may ask
  /// again.
  void rearm(String serverId, String channelId) {
    final key = keyOf(serverId, channelId);
    final peek = state[key];
    if (peek != null && peek.older == PeekStatus.unavailable) {
      _put(key, peek.copyWith(older: PeekStatus.idle));
    }
  }

  /// Forget a channel's peek and its open ask: a page judged before a clear and
  /// delivered after lands nowhere.
  void drop(String serverId, String channelId) {
    final key = keyOf(serverId, channelId);
    final had = state.containsKey(key) || _open.containsKey(key) || _openPins.containsKey(key);
    _open.remove(key)?.safety.cancel();
    _retry.remove(key)?.cancel();
    _olderNext.remove(key);
    _newerNext.remove(key);
    _used.remove(key);
    _pending.remove(key);
    _openPins.remove(key)?.safety.cancel();
    _pinsRetry.remove(key)?.cancel();
    if (state.containsKey(key)) {
      state = {...state}..remove(key);
    }
    if (had) ref.read(peekCloseProvider)(serverId, channelId).catchError((_) {});
  }

  /// A server changed: drop the peek of every channel of it this device may no longer
  /// see (any server, not only the selected one, whose list the listener in [build]
  /// watches). Rust decides; a failed read drops nothing.
  Future<void> recheckAccess(String serverId) async {
    bool peeked() => {...state.keys, ..._open.keys}.any((k) => k.startsWith('$serverId:'));
    if (!peeked()) return;
    final Map<String, ChannelInfo> channels;
    try {
      channels = await ref.read(peekChannelsProvider)(serverId);
    } catch (_) {
      return;
    }
    final keys = {...state.keys, ..._open.keys}.where((k) => k.startsWith('$serverId:')).toList();
    for (final k in keys) {
      final cid = k.substring(serverId.length + 1);
      if (channels[cid]?.meCanSee != true) drop(serverId, cid);
    }
  }

  void dropServer(String serverId) {
    final keys = {...state.keys, ..._open.keys}.where((k) => k.startsWith('$serverId:')).toList();
    for (final k in keys) {
      drop(serverId, k.substring(serverId.length + 1));
    }
  }

  void dropAll() {
    final keys = {...state.keys, ..._open.keys}.toList();
    for (final k in keys) {
      final at = k.indexOf(':');
      drop(k.substring(0, at), k.substring(at + 1));
    }
  }

  void _put(String key, ChannelPeek peek) {
    _used[key] = ++_clock;
    state = {...state, key: peek};
  }

  /// Past the caps in all channels the least recently used other cache goes whole.
  void _keepTotal(String keep) {
    while (true) {
      final rows = state.values.fold<int>(0, (s, p) => s + p.rows.length);
      final bytes = state.values.fold<int>(0, (s, p) => s + p.bytes);
      if (rows <= allRows && bytes <= allBytes) return;
      final others = state.keys.where((k) => k != keep).toList()
        ..sort((a, b) => (_used[a] ?? 0).compareTo(_used[b] ?? 0));
      if (others.isEmpty) return;
      final k = others.first;
      final at = k.indexOf(':');
      drop(k.substring(0, at), k.substring(at + 1));
    }
  }

  @visibleForTesting
  bool hasOpen(String serverId, String channelId) => _open.containsKey(keyOf(serverId, channelId));
}

final channelPeekProvider =
    NotifierProvider<ChannelPeekNotifier, Map<String, ChannelPeek>>(ChannelPeekNotifier.new);

/// The peeked rows a pane shows: blocked senders hidden as saved rows are, any row
/// the pane keeps saved left out (the saved one wins). Pure: albums and the freeze
/// cut stay the saved rows' own.
List<ChannelChatMessage> peekDisplayRows(
  List<ChannelChatMessage> rows, {
  required Set<String> blocked,
  required String Function(String) identityOf,
  required Set<String> savedIds,
}) =>
    [
      for (final m in rows)
        if (!savedIds.contains(m.messageId) && !blocked.contains(identityOf(m.senderId))) m,
    ];
