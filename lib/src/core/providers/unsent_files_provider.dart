import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/deleted_messages_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/services/setting_edits.dart';
import 'package:hollow/src/core/services/unsent_copies.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:path/path.dart' as p;

/// A file of ours the node did not send. Rust stores no row for it and tells
/// nobody, so this is the only record that it was ever tried. Never one meant for
/// our storage node, whose failed send lives in [FileTransferNotifier].
@immutable
class UnsentFile {
  final String messageId;

  /// The DM it was for, else null with [serverId] and [channelId] set.
  final String? peerId;
  final String? serverId;
  final String? channelId;

  final String path;
  final String name;
  final int sizeBytes;
  final bool isImage;
  final bool isVoice;
  final String text;
  final String? albumId;
  final int atMs;

  /// Why, in Rust's own words; the card words it (`notSentReason`).
  final String error;

  const UnsentFile({
    required this.messageId,
    this.peerId,
    this.serverId,
    this.channelId,
    required this.path,
    required this.name,
    required this.sizeBytes,
    this.isImage = false,
    this.isVoice = false,
    this.text = '',
    this.albumId,
    required this.atMs,
    this.error = '',
  });

  DateTime get at => DateTime.fromMillisecondsSinceEpoch(atMs);

  UnsentFile because(String error) => _with(error: error);

  UnsentFile movedTo(String path) => _with(path: path);

  UnsentFile _with({String? path, String? error}) => UnsentFile(
        messageId: messageId,
        peerId: peerId,
        serverId: serverId,
        channelId: channelId,
        path: path ?? this.path,
        name: name,
        sizeBytes: sizeBytes,
        isImage: isImage,
        isVoice: isVoice,
        text: text,
        albumId: albumId,
        atMs: atMs,
        error: error ?? this.error,
      );

  /// The card's file, named by its message like every send before its post.
  FileAttachment get attachment => FileAttachment(
        fileId: messageId,
        fileName: name,
        fileExt: name.contains('.') ? name.split('.').last.toLowerCase() : '',
        mimeType: 'application/octet-stream',
        sizeBytes: sizeBytes,
        isImage: isImage,
        totalChunks: 0,
        isComplete: true,
        diskPath: path,
      );

  Map<String, dynamic> toJson() => {
        'mid': messageId,
        if (peerId != null) 'peer': peerId,
        if (serverId != null) 'sid': serverId,
        if (channelId != null) 'cid': channelId,
        'path': UnsentCopies.toStored(path),
        'name': name,
        'size': sizeBytes,
        if (isImage) 'image': true,
        if (isVoice) 'voice': true,
        if (text.isNotEmpty) 'text': text,
        if (albumId != null) 'album': albumId,
        'at': atMs,
        'error': error,
      };

  /// Null for an entry that names no message or no conversation.
  static UnsentFile? fromJson(Object? json) {
    if (json is! Map) return null;
    String? str(String key) => json[key] is String ? json[key] as String : null;
    final mid = str('mid');
    final path = str('path');
    final inDm = str('peer') != null;
    final inChannel = str('sid') != null && str('cid') != null;
    if (mid == null || path == null || inDm == inChannel) return null;
    return UnsentFile(
      messageId: mid,
      peerId: str('peer'),
      serverId: str('sid'),
      channelId: str('cid'),
      path: UnsentCopies.fromStored(path),
      name: str('name') ?? p.basename(path),
      sizeBytes: json['size'] is int ? json['size'] as int : 0,
      isImage: json['image'] == true,
      isVoice: json['voice'] == true,
      text: str('text') ?? '',
      albumId: str('album'),
      atMs: json['at'] is int ? json['at'] as int : 0,
      error: str('error') ?? '',
    );
  }
}

/// The setting holding [UnsentFilesNotifier]'s list. It names paths on this
/// computer, so Rust leaves it out of every copy of the database
/// (`scrub_device_secrets`).
const kUnsentFilesKey = 'unsent_files';

/// Files of ours that were not sent, by message id, kept across restarts until
/// each is sent again or deleted.
class UnsentFilesNotifier extends Notifier<Map<String, UnsentFile>> {
  /// Entries kept: past it the oldest go, whose cards then end with the run.
  static const maxKept = 100;

  @override
  Map<String, UnsentFile> build() => const {};

  Future<void>? _loading;
  bool _loaded = false;

  /// What was dropped while the stored list was still unread, so the read
  /// cannot bring it back.
  final _dropped = <bool Function(UnsentFile)>[];

  bool has(String? messageId) => state.containsKey(messageId);

  /// Reads the stored list once and puts its cards into the conversations
  /// already in memory, so no history ever waits for this. A read that fails is
  /// tried again next time.
  Future<void> ensureLoaded() => _loading ??= _load();

  Future<void> _load() async {
    try {
      final stored =
          _decode(await storage_api.loadSetting(key: kUnsentFilesKey));
      final fresh = {
        for (final f in stored)
          if (!_dropped.any((gone) => gone(f))) f.messageId: f,
      };
      _loaded = true;
      _dropped.clear();
      unawaited(UnsentCopies.sweep(
          [for (final f in fresh.values) f.path, for (final f in state.values) f.path]));
      if (fresh.isEmpty) return;
      state = {...fresh, ...state};
      ref
          .read(chatProvider.notifier)
          .showUnsent({for (final f in fresh.values) ?f.peerId});
      ref.read(channelChatProvider.notifier).showUnsent({
        for (final f in fresh.values)
          if (f.peerId == null) (f.serverId!, f.channelId!),
      });
    } catch (e) {
      _loading = null;
      debugPrint('[HOLLOW] Could not read the unsent files: $e');
    }
  }

  static List<UnsentFile> _decode(String? raw) {
    if (raw == null || raw.isEmpty) return const [];
    try {
      final list = jsonDecode(raw);
      if (list is! List) return const [];
      return [for (final e in list) ?UnsentFile.fromJson(e)];
    } catch (_) {
      return const [];
    }
  }

  Future<void> _store(
      List<UnsentFile> Function(List<UnsentFile> stored) edit) async {
    try {
      await editSetting(
          kUnsentFilesKey,
          (raw) {
        final before = _decode(raw);
        final after = edit(before);
        if (after.isEmpty && before.isEmpty) return null;
        return jsonEncode([for (final f in after) f.toJson()]);
      });
    } catch (e) {
      debugPrint('[HOLLOW] Could not store the unsent files: $e');
    }
  }

  /// Records that [file] was not sent; its card says so from now on. A card
  /// deleted while the send was under way, or whose place went, stays gone.
  Future<void> add(UnsentFile file) async {
    final id = file.messageId;
    if (_abandoned.remove(id) || ref.read(deletedMessagesProvider).contains(id)) {
      return UnsentCopies.forget(file.path);
    }
    await _put(file);
    _restoreSeen(file);
    await (_keeping[id] = _keep(file));
    _keeping.remove(id);
  }

  /// Sends under way whose server, channel or days went from this device.
  final _abandoned = <String>{};

  /// Copies being kept, by message id: nothing uses the file until it is moved.
  final _keeping = <String, Future<void>>{};

  /// Moves a file only Hollow has out of the folders the next launch empties.
  Future<void> _keep(UnsentFile file) async {
    // One over the send limit cannot go out a second time, so a copy of it would
    // only take its space again.
    if (UnsentCopies.holds(file.path) || fileTooLargeToSend(file.sizeBytes)) {
      return;
    }
    try {
      if (!await UnsentCopies.isOurs(file.path)) return;
      final kept = await UnsentCopies.keep(file.path);
      if (!has(file.messageId)) return await UnsentCopies.forget(kept);
      await _put(file.movedTo(kept));
    } catch (e) {
      debugPrint('[HOLLOW] Could not keep an unsent file: $e');
      return;
    }
    await UnsentCopies.forget(file.path);
  }

  Future<void> _put(UnsentFile file) async {
    state = {...state, file.messageId: file};
    file.peerId != null
        ? ref.read(chatProvider.notifier).placeUnsent(file)
        : ref.read(channelChatProvider.notifier).placeUnsent(file);
    // A meeting's chat ends with the meeting.
    if (file.serverId?.startsWith('conf:') ?? false) return;
    await _store((stored) {
      final next = [
        for (final f in stored)
          if (f.messageId != file.messageId) f,
        file,
      ];
      return next.length > maxKept
          ? next.sublist(next.length - maxKept)
          : next;
    });
  }

  /// The conversation was marked read up to this card before it failed, and
  /// Rust cannot count unread messages from a row it does not have.
  void _restoreSeen(UnsentFile file) {
    final unread = ref.read(unreadProvider);
    final peer = file.peerId;
    if (peer != null) {
      ref.read(unreadProvider.notifier).unmarkUnposted(peer, file.messageId);
    } else if (unread.channelLastSeen['${file.serverId}:${file.channelId}'] ==
        file.messageId) {
      ref
          .read(unreadProvider.notifier)
          .markChannelSeen(file.serverId!, file.channelId!, file.messageId)
          .catchError((_) {});
    }
  }

  /// Forgets every file [gone] names, in memory at once and then in the store;
  /// returns them.
  Future<List<UnsentFile>> _forget(bool Function(UnsentFile) gone) async {
    if (!_loaded) _dropped.add(gone);
    final files = {
      for (final f in state.values)
        if (gone(f)) f.messageId: f,
    };
    if (files.isNotEmpty) {
      state = Map.of(state)..removeWhere((id, _) => files.containsKey(id));
    }
    await _store((stored) {
      for (final f in stored) {
        if (gone(f)) files[f.messageId] = f;
      }
      return [
        for (final f in stored)
          if (!gone(f)) f,
      ];
    });
    return files.values.toList();
  }

  /// Deletes the card of [messageId]. There is no post anywhere to delete.
  Future<void> discard(String messageId) async {
    final file = state[messageId];
    if (file == null) return;
    _dropRow(file);
    await _forget((f) => f.messageId == messageId);
    await UnsentCopies.forget(file.path);
  }

  void _dropRow(UnsentFile file) {
    final peer = file.peerId;
    if (peer != null) {
      ref.read(chatProvider.notifier).applyDelete(peer, file.messageId, 0);
    } else {
      ref.read(channelChatProvider.notifier).applyDelete(
          file.serverId!, file.channelId!, file.messageId, 0);
    }
  }

  /// Forgets every unsent file for [serverId]: it is gone, or its messages were
  /// cleared from this device.
  Future<void> dropServer(String serverId) =>
      _dropWhere((f) => f.serverId == serverId);

  /// Forgets those of a channel that was removed.
  Future<void> dropChannel(String serverId, String channelId) => _dropWhere(
      (f) => f.serverId == serverId && f.channelId == channelId);

  /// Forgets those of a channel dated [fromMs] to [toMs], which a prune took.
  Future<void> dropSpan(
          String serverId, String channelId, int fromMs, int toMs) =>
      _dropWhere((f) =>
          f.serverId == serverId &&
          f.channelId == channelId &&
          f.atMs >= fromMs &&
          f.atMs <= toMs);

  Future<void> _dropWhere(bool Function(UnsentFile) gone) async {
    _abandoned.addAll(
        ref.read(fileTransferProvider.notifier).sendsUnderWay(gone));
    for (final f in await _forget(gone)) {
      await UnsentCopies.forget(f.path);
    }
  }

  /// Sends the same file, caption and album again under an id of its own, and
  /// its new card takes this one's place at the end of the conversation.
  Future<void> sendAgain(String messageId) async {
    await _keeping[messageId];
    final file = state[messageId];
    // A large one is not in this list: the chat sends it through our node again.
    if (file == null) {
      return ref.read(chatProvider.notifier).resendFile(messageId);
    }
    // Awaited, never a guess: from six members on the vault is a file's only
    // holder, and a send that takes the server for a small one leaves it out.
    final server = file.serverId;
    final members = server == null
        ? 0
        : (await ref.read(serverMembersProvider(server).future)).length;
    // A second press, or a delete, while that was read.
    if (!has(messageId)) return;
    final network = ref.read(networkServiceProvider);
    final peer = file.peerId;
    final again = peer != null
        ? network.mintDmMessageId(peer)
        : network.mintChannelMessageId(file.serverId!, file.channelId!);
    final card = file.attachment;
    if (peer != null) {
      ref.read(chatProvider.notifier).addFileMessage(peer, again, card.fileName,
          card.sizeBytes, card.fileExt, card.isImage, file.path,
          text: file.text, albumId: file.albumId);
    } else {
      ref.read(channelChatProvider.notifier).addFileMessage(
          file.serverId!, file.channelId!, again, card.fileName,
          card.sizeBytes, card.fileExt, card.isImage, file.path,
          text: file.text, albumId: file.albumId);
    }
    _dropRow(file);
    if (!_loaded) _dropped.add((f) => f.messageId == messageId);
    state = Map.of(state)..remove(messageId);
    try {
      final read = await ref.read(fileTransferProvider.notifier).sendFile(
            peerId: peer,
            serverId: file.serverId,
            channelId: file.channelId,
            filePath: file.path,
            messageId: again,
            messageText: file.text,
            memberCount: members,
            isVoice: file.isVoice,
            album: file.albumId,
            name: file.name,
            isImage: file.isImage,
          );
      if (read) await UnsentCopies.forget(file.path);
    } finally {
      // Stored until the send has its answer: an app killed before it still
      // knows the file.
      await _forget((f) => f.messageId == messageId);
    }
  }
}

final unsentFilesProvider =
    NotifierProvider<UnsentFilesNotifier, Map<String, UnsentFile>>(
        UnsentFilesNotifier.new);

/// The ids no read marker, menu or chat list may use: our files that were not sent,
/// and those [FileTransferNotifier] follows, which are the files waiting for their
/// turn and the large sends through our storage node, on their way or not sent. No
/// other device knows such an id. An ordinary file the node has is not among them:
/// it counts as sent until it is refused. Whether a row has a post is another
/// question ([hasNoPost]).
final notSentIdsProvider =
    NotifierProvider<NotSentIdsNotifier, Set<String>>(NotSentIdsNotifier.new);

class NotSentIdsNotifier extends Notifier<Set<String>> {
  @override
  Set<String> build() => {
        ...ref.watch(unsentFilesProvider).keys,
        for (final t in ref.watch(fileTransferProvider).values)
          if (t.hasNoPost) t.fileId,
      };

  // Every chunk of every transfer lands here; the set moves with a send.
  @override
  bool updateShouldNotify(Set<String> previous, Set<String> next) =>
      !setEquals(previous, next);
}

/// Whether a row is the card of a file of ours still on its way: named by its
/// message until the node has the file's own id, and not among the ones that were
/// not sent ([unsent]). Only memory knows it. A large send through our storage node
/// is one too, failed or not: Rust keeps its row, which only a reload reads.
bool isOnItsWay(
        Map<String, UnsentFile> unsent, String? messageId, FileAttachment? file) =>
    messageId != null &&
    file?.fileId == messageId &&
    !unsent.containsKey(messageId);

/// Whether a row is the card of a file of ours without a post: one that was not
/// sent, or one on its way. No store holds it and its time may lie far from the
/// rows around it, so no page is ever read from it and no range ends at it. THE
/// question about a row; [notSentIdsProvider] answers what an id may be used for.
bool hasNoPost(
        Map<String, UnsentFile> unsent, String? messageId, FileAttachment? file) =>
    unsent.containsKey(messageId) || isOnItsWay(unsent, messageId, file);

/// [rows] without the [n] oldest by time, less those [keeps] names. Not the first
/// [n]: an arrival older than its neighbours would outlive them, and scrolling up
/// would go on from it past every row let go.
List<T> withoutOldest<T>(List<T> rows, int n,
    {required DateTime Function(T) atOf, required bool Function(T) keeps}) {
  // An arrival at the cap lets one row go, which must not cost a sort.
  if (n == 1) {
    var oldest = -1;
    DateTime? oldestAt;
    for (var i = 0; i < rows.length; i++) {
      final at = atOf(rows[i]);
      if ((oldestAt == null || at.isBefore(oldestAt)) && !keeps(rows[i])) {
        oldest = i;
        oldestAt = at;
      }
    }
    return oldest < 0 ? [...rows] : ([...rows]..removeAt(oldest));
  }
  final byTime = [
    for (var i = 0; i < rows.length; i++)
      if (!keeps(rows[i])) i,
  ]..sort((a, b) {
      final c = atOf(rows[a]).compareTo(atOf(rows[b]));
      return c != 0 ? c : a - b;
    });
  final gone = byTime.take(n).toSet();
  return [
    for (var i = 0; i < rows.length; i++)
      if (!gone.contains(i)) rows[i],
  ];
}

/// Puts [unsent] rows among [rows] (oldest first) where their time belongs,
/// skipping the ones [rows] already holds.
List<T> withUnsent<T>(List<T> rows, Iterable<T> unsent,
    {required String? Function(T) idOf, required DateTime Function(T) atOf}) {
  final held = {for (final r in rows) idOf(r)};
  final extra = [
    for (final u in unsent)
      if (!held.contains(idOf(u))) u,
  ]..sort((a, b) => atOf(a).compareTo(atOf(b)));
  if (extra.isEmpty) return rows;
  final out = <T>[];
  var next = 0;
  for (final r in rows) {
    while (next < extra.length && atOf(extra[next]).isBefore(atOf(r))) {
      out.add(extra[next++]);
    }
    out.add(r);
  }
  return out..addAll(extra.sublist(next));
}
