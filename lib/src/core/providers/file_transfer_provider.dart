import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show AnyhowException;
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:path/path.dart' as p;

import '../services/at_rest.dart';
import '../services/picked_copies.dart';
import '../services/unsent_copies.dart';
import '../services/video_thumbnail_service.dart';
import 'channel_provider.dart';
import 'settings_provider.dart' show isGenuineVoiceNote;
import 'unsent_files_provider.dart';

/// Why the bytes of a file are not here yet, as Rust's pending-ask walk sees it.
///
/// A card whose bytes are missing used to show one Download button that could
/// silently do nothing; Rust now says which of the four cases it is.
class FileAvailabilityState {
  /// A request is out to a holder and has not been answered yet.
  static const String requesting = 'requesting';

  /// Nobody who has the file is reachable; the ask is queued and self-heals.
  static const String waiting = 'waiting';

  /// A holder we asked answered "I do not have it".
  static const String gone = 'gone';

  /// The server's retention policy removed it.
  static const String expired = 'expired';

  // Storage nodes (S6). The peer is the file's AUTHOR, whose node it is; the
  // own_ states are about our own node, so Dart branches on the state string,
  // never on an id compare.

  /// Downloading from the author's storage node.
  static const String node = 'node';
  static const String ownNode = 'own_node';

  /// The node holds nothing YET: the post is young, so its author's upload may
  /// still be running. Rust probes again on a ladder; past 7 days it is gone.
  static const String nodePending = 'node_pending';
  static const String ownNodePending = 'own_node_pending';

  /// The node holds nothing for this file.
  static const String nodeGone = 'node_gone';
  static const String ownNodeGone = 'own_node_gone';

  /// The node did not answer; Rust tries again on its own.
  static const String nodeWaiting = 'node_waiting';
  static const String ownNodeWaiting = 'own_node_waiting';

  /// The automatic retries stopped; only Try again asks again.
  static const String nodeUnreachable = 'node_unreachable';
  static const String ownNodeUnreachable = 'own_node_unreachable';

  /// The author's node address leads into their home network as this device
  /// looks it up, so it is never contacted from here; only Try again asks again.
  static const String nodeHome = 'node_home';

  /// The node answers with another key than the one we trust.
  static const String nodeChanged = 'node_changed';
  static const String ownNodeChanged = 'own_node_changed';

  /// Our own post lies on a storage node, and none is set on this identity now
  /// (after a restore from the recovery phrase, say).
  static const String ownNodeUnset = 'own_node_unset';

  /// Only the author's node holds it and we have not accepted their offer.
  static const String nodeOffer = 'node_offer';

  /// The node's bytes are not the file the message names: never downloaded.
  static const String broken = 'broken';

  /// Not enough free space for the download.
  static const String noSpace = 'no_space';

  /// The bytes under way were lost and nothing asks for them again: the plain
  /// Download button, with nobody named.
  static const String cut = 'cut';

  /// One of the constants above. A string because it crosses the FFI as one;
  /// unknown values render as the old Download button.
  final String state;

  /// The MASTER identity the state is about (empty when none): the holder
  /// being asked, the DM counterparty who is offline, or the peer that
  /// answered "I do not have it".
  final String peerId;

  const FileAvailabilityState({required this.state, required this.peerId});

  @override
  bool operator ==(Object other) =>
      other is FileAvailabilityState &&
      other.state == state &&
      other.peerId == peerId;

  @override
  int get hashCode => Object.hash(state, peerId);

  @override
  String toString() => 'FileAvailabilityState($state, $peerId)';
}

/// State for a single file transfer (sending or receiving).
class FileTransferState {
  final String fileId;
  final String fileName;
  final int sizeBytes;
  final int totalChunks;
  final int chunksReceived;
  final bool isComplete;
  final bool isSending;

  /// True while a streamed transfer is in flight (no chunk-based progress).
  final bool isDownloading;

  /// Vault content ID (set when vault_upload_file is called for 6+ member servers).
  final String? contentId;

  final String? error;
  final String? diskPath;
  final bool isImage;
  final int? width;
  final int? height;

  /// Video thumbnail back-reference: non-null means this file is a thumbnail
  /// for the vault-stored video at `videoThumb.cid`, so the UI draws a play button.
  final network_api.VideoThumbRef? videoThumb;

  /// Declined by the auto-download gate (issue #41). While true, progress from
  /// ANY byte source is ignored: the sender pushes regardless and the bytes are
  /// discarded, so the bubble must keep its Download button, not a spinner.
  final bool declined;

  /// Why the bytes are not here yet. Null means nothing is known, which is the
  /// plain Download button. Cleared the moment real bytes move.
  final FileAvailabilityState? availability;

  /// Our own send through our storage node, still being read and sealed: how
  /// far that is, 0 to 1. Its post does not exist yet, so this row is keyed by
  /// the message id; the stored file's own row never has it.
  final double? preparing;

  /// A large send nothing works on now: it waits for the connection or, left
  /// by an earlier run, for its turn.
  final bool waiting;

  /// Our own large send through our storage node, keyed as [preparing] is.
  final bool viaNode;

  /// Our own file with a card whose send was not asked for yet: a later one of
  /// an album waits for the ones before it.
  final bool queued;

  /// That large send ended without a post, for [error]: nobody has or will get it.
  bool get notSent => viaNode && error != null;

  /// This is a card of ours whose file has no post, so far or for good.
  bool get hasNoPost => queued || preparing != null || notSent;

  const FileTransferState({
    required this.fileId,
    required this.fileName,
    required this.sizeBytes,
    required this.totalChunks,
    this.chunksReceived = 0,
    this.isComplete = false,
    this.isSending = false,
    this.isDownloading = false,
    this.contentId,
    this.error,
    this.diskPath,
    this.isImage = false,
    this.width,
    this.height,
    this.videoThumb,
    this.declined = false,
    this.availability,
    this.preparing,
    this.waiting = false,
    this.viaNode = false,
    this.queued = false,
  });

  double get progress => totalChunks > 0 ? chunksReceived / totalChunks : 0;

  /// [clearAvailability] is the only way back to "nothing known": the plain
  /// `??` merge below can never null a field out.
  FileTransferState copyWith({
    int? totalChunks,
    int? chunksReceived,
    bool? isComplete,
    bool? isDownloading,
    String? contentId,
    String? error,
    String? diskPath,
    network_api.VideoThumbRef? videoThumb,
    bool? declined,
    FileAvailabilityState? availability,
    bool clearAvailability = false,
    double? preparing,
    bool? waiting,
  }) {
    return FileTransferState(
      fileId: fileId,
      fileName: fileName,
      sizeBytes: sizeBytes,
      totalChunks: totalChunks ?? this.totalChunks,
      chunksReceived: chunksReceived ?? this.chunksReceived,
      isComplete: isComplete ?? this.isComplete,
      isSending: isSending,
      isDownloading: isDownloading ?? this.isDownloading,
      contentId: contentId ?? this.contentId,
      error: error ?? this.error,
      diskPath: diskPath ?? this.diskPath,
      isImage: isImage,
      width: width,
      height: height,
      videoThumb: videoThumb ?? this.videoThumb,
      declined: declined ?? this.declined,
      availability: clearAvailability
          ? null
          : (availability ?? this.availability),
      preparing: preparing ?? this.preparing,
      waiting: waiting ?? this.waiting,
      viaNode: viaNode,
      queued: queued,
    );
  }
}

/// Tracks active file transfers.
class FileTransferNotifier extends Notifier<Map<String, FileTransferState>> {
  @override
  Map<String, FileTransferState> build() => {};

  /// The DM each recent send of ours went to, by message id, so a refusal
  /// Rust reports later can name the friend. Oldest dropped past 256.
  final Map<String, String> _sendPeers = {};

  /// The DM peer [messageId] was sent to, if it was one of this session's.
  String? sendPeerOf(String messageId) => _sendPeers[messageId];

  /// Video file extensions handled by the Phase 6.75 video preview path.
  static const _videoExtensions = {'mp4', 'webm', 'mov', 'mkv', 'avi', 'm4v'};

  /// The sends handed to Rust, by message id, newest last: what a refusal needs
  /// to keep the file's card. Rust reports no "sent" by message id, so the
  /// oldest simply go.
  final _sends = <String, UnsentFile>{};
  static const _maxSends = 200;

  void _noteSend(UnsentFile send) {
    _sends[send.messageId] = send;
    if (_sends.length > _maxSends) _sends.remove(_sends.keys.first);
  }

  /// The sends [which] names that may still be refused.
  Iterable<String> sendsUnderWay(bool Function(UnsentFile) which) => [
        for (final s in _sends.values)
          if (which(s)) s.messageId,
      ];

  /// The ordinary send [messageId] ended without a post, for [error]; a large one
  /// says so in its own state ([FileTransferState.notSent]). A refusal comes both
  /// as the call's answer and as an event; the first one counts.
  void _notSent(String messageId, String error) {
    final send = _sends.remove(messageId);
    if (send == null) return;
    ref
        .read(unsentFilesProvider.notifier)
        .add(send.because(error))
        .catchError((_) {});
  }

  /// Initiate a file send. [memberCount] >= 6 also triggers a vault upload.
  /// [isVoice] marks a recorded voice message: the FileHeader carries a `voice`
  /// flag exempting it from the receiver's auto-download gate (the wire name is
  /// the recorder's temp basename, so Rust can't tell). [album] is the id every
  /// item of one album shares, null for a lone file.
  ///
  /// Returns true only once nothing will read [filePath] again, so the caller
  /// may delete it; false (not read yet, or the send failed) means keep it. A
  /// failed send is also kept as an [UnsentFile], under [name] when the file is
  /// shown by another than its own; one meant for our storage node ([viaNode])
  /// is not.
  Future<bool> sendFile({
    String? peerId,
    String? serverId,
    String? channelId,
    required String filePath,
    required String messageId,
    String messageText = '',
    int memberCount = 0,
    bool isVoice = false,
    String? album,
    bool viaNode = false,
    String? name,
    bool isImage = false,
  }) async {
    final parts = filePath.replaceAll('\\', '/').split('/');
    final fileName = parts.isNotEmpty ? parts.last : 'file';
    if (peerId != null) {
      _sendPeers[messageId] = peerId;
      if (_sendPeers.length > 256) _sendPeers.remove(_sendPeers.keys.first);
    }

    // The backstop for any caller that skipped the composer's admit step: only
    // our own storage node carries a file over the limit, for a DM the staging
    // routes sent there ([viaNode]); Rust judges that route again. A file that
    // cannot be stat'ed fails below, as before.
    int? size;
    try {
      size = UnsentCopies.holds(filePath)
          ? await AtRest.plainLength(filePath)
          : await File(filePath).length();
    } catch (_) {}
    // After the last wait before this send has a state: until then deleting its
    // card calls it off.
    if (_calledOff.remove(messageId)) {
      await PickedCopies.largeSendOver(messageId);
      return true;
    }
    final large = viaNode &&
        peerId != null &&
        (size == null || fileTooLargeToSend(size));
    // Never a record of a large one: its file may be gigabytes, and the list
    // keeps a copy of what only Hollow has.
    if (!large) {
      _noteSend(UnsentFile(
        messageId: messageId,
        peerId: peerId,
        serverId: serverId,
        channelId: channelId,
        path: filePath,
        name: name ?? fileName,
        sizeBytes: size ?? 0,
        isImage: isImage,
        isVoice: isVoice,
        text: messageText,
        albumId: album,
        atMs: DateTime.now().millisecondsSinceEpoch,
      ));
    }
    if (!large && size != null && fileTooLargeToSend(size)) {
      _unqueue(messageId);
      _notSent(messageId, kFileTooLargeError);
      throw FriendlyException(fileTooLargeNotice(fileName));
    }

    final updated = Map<String, FileTransferState>.from(state);
    updated[messageId] = FileTransferState(
      fileId: messageId,
      fileName: fileName,
      sizeBytes: 0,
      totalChunks: 0,
      isSending: true,
      preparing: large ? 0 : null,
      viaNode: large,
    );
    state = updated;

    final ext = p.extension(filePath).toLowerCase().replaceFirst('.', '');
    final isVideo = _videoExtensions.contains(ext);
    // A restricted channel stays out of the vault: its manifest carries the
    // file's key to every member of the server. Rust refuses one too.
    final restricted =
        serverId != null &&
        channelId != null &&
        (ref.read(channelInfoProvider((serverId: serverId, channelId: channelId)))?.usesSubgroup ?? false);
    // A genuine voice note is never vaulted either: its sender keeps it whole
    // and members pull it from there (Rust `is_voice_note_exempt`, the same
    // test), and nothing plays a voice note from the vault (#181).
    final voiceNote = size != null &&
        isGenuineVoiceNote(
            voice: isVoice, name: fileName, ext: ext, sizeBytes: size);
    final isVaultMode =
        serverId != null &&
        channelId != null &&
        memberCount >= 6 &&
        !restricted &&
        !voiceNote;

    // Pre-extract a thumbnail for ALL video files so the FileHeader can carry the
    // SOURCE pixel dimensions and receivers size the bubble without their own
    // probe. The vault path reuses the same result to avoid a second extraction.
    //
    // Rust keeps a large send before anything opens its file, so a kill during the
    // cut loses nothing; its pass asks for the preview ([onSendPrepared]).
    VideoThumbnailResult? videoThumb;
    if (large && isVideo) _previews[messageId] = filePath;
    try {
      if (isVideo && !large) {
        videoThumb = await VideoThumbnailService.extractVideoThumbnail(
          videoPath: filePath,
        );
        if (videoThumb != null) {
          debugPrint(
            '[HOLLOW] Pre-extracted video dimensions: ${videoThumb.sourceWidth}x${videoThumb.sourceHeight}',
          );
        }
      }

      if (isVideo && isVaultMode) {
        await _sendVaultVideo(
          serverId: serverId,
          channelId: channelId,
          filePath: filePath,
          fileName: fileName,
          ext: ext,
          messageId: messageId,
          messageText: messageText,
          preExtractedThumb: videoThumb,
          album: album,
        );
        return false;
      }

      // Default path: P2P streaming for everything else.
      final read = await network_api.sendFile(
        peerId: peerId,
        serverId: serverId,
        channelId: channelId,
        filePath: filePath,
        messageId: messageId,
        messageText: messageText,
        vthumb: null,
        // Videos pass source dimensions so the FileHeader carries them; ffmpeg's
        // stderr probe can yield 0x0, and Rust falls back to the poster frame's own.
        overrideWidth: videoThumb?.sourceWidth,
        overrideHeight: videoThumb?.sourceHeight,
        isVoice: isVoice,
        // Poster frame for the receiver's bubble: Rust re-encodes it small and rides
        // it on the FileHeader, so the video previews before any bytes download.
        posterBytes: videoThumb?.posterBytes,
        album: album,
      );

      // 6+ member servers (non-video) also trigger a vault upload: P2P streaming
      // delivers to online peers now, the vault lets offline peers reconstruct
      // later. Videos are skipped because _sendVaultVideo does its own. The post
      // is out by now; Rust keeps the file whole here, where members ask for what
      // the vault cannot give.
      if (isVaultMode) {
        try {
          final contentId = await crdt_api.vaultUploadFile(
            serverId: serverId,
            channelId: channelId,
            filePath: filePath,
            messageId: messageId,
          );
          final withCid = Map<String, FileTransferState>.from(state);
          final current = withCid[messageId];
          if (current != null) {
            withCid[messageId] = current.copyWith(contentId: contentId);
            state = withCid;
          }
          debugPrint('[HOLLOW] Vault upload started: $contentId');
        } catch (e) {
          debugPrint('[HOLLOW] Vault upload failed (members ask us for it): $e');
        }
      }
      return read;
    } catch (e) {
      final why = e is AnyhowException ? e.message : e.toString();
      _notSent(messageId, why);
      final err = Map<String, FileTransferState>.from(state);
      err[messageId] = FileTransferState(
        fileId: messageId,
        fileName: fileName,
        sizeBytes: 0,
        totalChunks: 0,
        isSending: true,
        error: why,
        viaNode: large,
      );
      state = err;
      return false;
    }
  }

  /// Vault video send pipeline.
  ///
  /// Order matters: extract the thumbnail, vault-upload the video for its
  /// content_id (which emits no FileHeader broadcast, and whose failure ends the
  /// send before anyone holds a card), then send the thumbnail
  /// through the image P2P path pointing at that id, so the recipient sees ONE
  /// bubble. A thumbnail failure falls back to the legacy dual-call path.
  Future<void> _sendVaultVideo({
    required String serverId,
    required String channelId,
    required String filePath,
    required String fileName,
    required String ext,
    required String messageId,
    required String messageText,
    VideoThumbnailResult? preExtractedThumb,
    String? album,
  }) async {
    // Reuse sendFile()'s thumbnail if provided, else extract one now.
    final thumb =
        preExtractedThumb ??
        await VideoThumbnailService.extractVideoThumbnail(videoPath: filePath);

    if (thumb == null) {
      // Extraction failed: fall through to the legacy dual-call path.
      debugPrint(
        '[HOLLOW] Video thumbnail extraction failed for $filePath — '
        'falling back to legacy file card path',
      );
      await network_api.sendFile(
        peerId: null,
        serverId: serverId,
        channelId: channelId,
        filePath: filePath,
        messageId: messageId,
        messageText: messageText,
        vthumb: null,
        overrideWidth: null,
        overrideHeight: null,
        album: album,
      );
      try {
        final contentId = await crdt_api.vaultUploadFile(
          serverId: serverId,
          channelId: channelId,
          filePath: filePath,
          messageId: messageId,
        );
        final withCid = Map<String, FileTransferState>.from(state);
        final current = withCid[messageId];
        if (current != null) {
          withCid[messageId] = current.copyWith(contentId: contentId);
          state = withCid;
        }
      } catch (e) {
        debugPrint('[HOLLOW] Vault upload failed in fallback: $e');
      }
      return;
    }

    String contentId;
    try {
      contentId = await crdt_api.vaultUploadFile(
        serverId: serverId,
        channelId: channelId,
        filePath: filePath,
        messageId: messageId,
      );
    } catch (e) {
      debugPrint('[HOLLOW] Vault upload failed for video $filePath: $e');
      rethrow;
    }

    // Write the thumbnail to a temp image so the existing sendFile FFI can take
    // it, named for its real format (a phone's poster is JPEG). Sealed in the
    // data root's temp like every file there: a send that dies mid-way leaves
    // nothing readable, and the next launch or a wipe clears it.
    final stage = Directory(p.join(hollowDataDir, 'temp'));
    await stage.create(recursive: true);
    final tempDir = await stage.createTemp('vthumb_');
    final thumbPath = p.join(tempDir.path, '$messageId.${thumb.posterExt}');
    // A poster the node has not read yet stays for it; the next launch clears it.
    var keepPoster = false;
    try {
      await AtRest.write(thumbPath, thumb.posterBytes);

      final videoStat = await File(filePath).stat();
      final vthumb = network_api.VideoThumbRef(
        cid: contentId,
        ext: ext,
        name: fileName,
        size: BigInt.from(videoStat.size),
        durMs: thumb.durationMs,
      );

      // Send the thumbnail through the image P2P path with the link. Pass the
      // SOURCE VIDEO dimensions through override_width/height: the .webp's own
      // size is the scaled-down one, not what the bubble should size to.
      keepPoster = !await network_api.sendFile(
        peerId: null,
        serverId: serverId,
        channelId: channelId,
        filePath: thumbPath,
        messageId: messageId,
        messageText: messageText,
        vthumb: vthumb,
        overrideWidth: thumb.sourceWidth,
        overrideHeight: thumb.sourceHeight,
        album: album,
      );

      // So our own UI renders the play button immediately on the sender side.
      final withVThumb = Map<String, FileTransferState>.from(state);
      final current = withVThumb[messageId];
      if (current != null) {
        withVThumb[messageId] = current.copyWith(
          contentId: contentId,
          videoThumb: vthumb,
        );
        state = withVThumb;
      }
      debugPrint(
        '[HOLLOW] Vault video sent: cid=$contentId thumb=${thumb.posterBytes.length} bytes',
      );
    } finally {
      if (!keepPoster) {
        // Through AtRest first, so the file's key row goes with it.
        try {
          await AtRest.remove(thumbPath);
        } catch (_) {}
        try {
          await tempDir.delete(recursive: true);
        } catch (_) {}
      }
    }
  }

  /// Handle FileHeaderReceived. [isVaultMode] means data arrives via vault
  /// shards, not P2P streaming, so it is not marked "downloading". [videoThumb]
  /// links a thumbnail to its vault-stored video and draws a play button.
  void onFileHeaderReceived({
    required String fileId,
    required String fileName,
    required int sizeBytes,
    required bool isImage,
    int? width,
    int? height,
    bool isVaultMode = false,
    network_api.VideoThumbRef? videoThumb,
  }) {
    // Don't overwrite an existing entry (a sync batch may have set isComplete).
    final existing = state[fileId];
    if (existing != null) {
      // A header for a file we were asking about IS the answer to that ask, so
      // the "Requesting..." caption goes even though the entry is left alone.
      if (existing.availability != null) {
        final cleared = Map<String, FileTransferState>.from(state);
        cleared[fileId] = existing.copyWith(clearAvailability: true);
        state = cleared;
      }
      return;
    }
    final updated = Map<String, FileTransferState>.from(state);
    updated[fileId] = FileTransferState(
      fileId: fileId,
      fileName: fileName,
      sizeBytes: sizeBytes,
      totalChunks: 0,
      isImage: isImage,
      width: width,
      height: height,
      // Don't set isDownloading on the header alone, or synced metadata shows
      // "Downloading..." forever; FileProgress or the button sets it.
      isDownloading: false,
      videoThumb: videoThumb,
    );
    state = updated;
  }

  /// Rust read more of the large file the send [messageId] prepares.
  void onSendPrepared(String messageId, BigInt sent, BigInt total) {
    final movie = _previews.remove(messageId);
    if (movie != null) unawaited(_cutPreview(messageId, movie));
    final current = state[messageId];
    if (current?.preparing == null) return;
    _kept.add(messageId);
    if (total <= BigInt.zero) return;
    state = {
      ...state,
      messageId:
          current!.copyWith(
              preparing: (sent / total).clamp(0.0, 1.0), waiting: false),
    };
  }

  /// The movies whose large sends have no preview yet, by message id. Each is
  /// cut only once its pass runs: Rust counts passes, so a movie whose frame
  /// takes the app down is not opened at every start.
  final Map<String, String> _previews = {};

  /// Those cut in this run, whose rows may still say none came; true once the
  /// cut is through and did not take the app down.
  final Map<String, bool> _cut = {};

  /// Whether the card [fileId] may cut a frame of its movie by itself. A large
  /// send's movie is opened first in a pass Rust counts, or one bad frame would
  /// take the app down each time its chat opens; one waiting for its turn may be
  /// a large send Rust has no row of yet, and would be lost with it.
  bool mayCutForCard(String fileId) {
    final t = state[fileId];
    return t == null || !(t.viaNode || t.queued) || _cut[fileId] == true;
  }

  Future<void> _cutPreview(String messageId, String path) async {
    _cut[messageId] = false;
    final still =
        await VideoThumbnailService.extractVideoThumbnail(videoPath: path);
    _cut[messageId] = true;
    try {
      await node_api.storageNodeLargeSendPreview(
        messageId: messageId,
        width: still?.sourceWidth,
        height: still?.sourceHeight,
        poster: still?.posterBytes,
      );
    } catch (e) {
      debugPrint('[HOLLOW] Failed to hand over a large send preview: $e');
    }
  }

  /// Files called off while they waited for their turn
  /// ([FileTransferState.queued]).
  final Set<String> _calledOff = {};

  /// Notes that the file [messageId] has its card and waits for its turn.
  void queueSend(String messageId, String fileName) => state = {
        ...state,
        messageId: FileTransferState(
          fileId: messageId,
          fileName: fileName,
          sizeBytes: 0,
          totalChunks: 0,
          isSending: true,
          queued: true,
        ),
      };

  void _unqueue(String messageId) {
    if (state[messageId]?.queued != true) return;
    state = Map<String, FileTransferState>.from(state)..remove(messageId);
  }

  /// Keeps the file [messageId] from going out while it waits for its turn.
  /// False for any other: Rust may hold it or its post, so it has to be ended
  /// or deleted there.
  bool callOff(String messageId) {
    if (state[messageId]?.queued != true) return false;
    _unqueue(messageId);
    _calledOff.add(messageId);
    return true;
  }

  /// The large sends Rust has said it holds a row for: one of them without a
  /// row is over.
  final Set<String> _kept = {};

  Set<String> get keptSends => {
        for (final id in _kept)
          if (isPreparing(id)) id,
      };

  void noteKept(String messageId) => _kept.add(messageId);

  /// The large send [messageId] is prepared, or its pass could not begin, and
  /// goes on once the connection is back.
  void onSendWaits(String messageId) {
    final current = state[messageId];
    if (current?.preparing == null) return;
    state = {...state, messageId: current!.copyWith(waiting: true)};
  }

  /// Large sends an earlier run left: this run's person never pressed send, so
  /// a failure of one has to name its file.
  final Set<String> _restored = {};

  bool isRestored(String messageId) => _restored.contains(messageId);

  /// Shows the large send [row] as Rust holds it: on its way or not sent. A
  /// send this run follows already keeps what it shows of its progress.
  void restoreSend(node_api.LargeSendFfi row) {
    final id = row.messageId;
    final current = state[id];
    final failed = row.failed;
    final movie = row.path;
    if (failed == null &&
        row.previewDue &&
        movie != null &&
        !_cut.containsKey(id)) {
      _previews[id] = movie;
    }
    // An earlier pass cut it and Rust has the answer.
    if (!row.previewDue) _cut[id] = true;
    if (failed == null) _kept.add(id);
    if (failed == null ? isPreparing(id) : isNotSent(id)) return;
    if (current == null) _restored.add(id);
    _sendPeers[id] = row.peerId;
    state = {
      ...state,
      id: FileTransferState(
        fileId: id,
        fileName: row.fileName,
        sizeBytes: 0,
        totalChunks: 0,
        isSending: true,
        preparing: failed == null ? 0 : null,
        waiting: !row.running,
        error: failed,
        viaNode: true,
      ),
    };
  }

  /// The message ids of our large sends still being prepared.
  List<String> get preparingSends => [
        for (final t in state.values)
          if (t.preparing != null) t.fileId,
      ];

  bool isPreparing(String messageId) => state[messageId]?.preparing != null;

  /// Whether [messageId] is a large send of ours that ended without a post.
  bool isNotSent(String messageId) => state[messageId]?.notSent ?? false;

  /// The large send [messageId] is over for this card: its post is stored and
  /// has a card of its own, or it is sent again or deleted.
  void forgetSend(String messageId) {
    if (state[messageId]?.viaNode != true) return;
    _restored.remove(messageId);
    _previews.remove(messageId);
    _kept.remove(messageId);
    state = Map<String, FileTransferState>.from(state)..remove(messageId);
  }

  /// Mark a file declined by the auto-download gate (issue #41): the bubble
  /// keeps its manual Download button while the unwanted push transits and is
  /// discarded. Keeps header metadata if an entry already exists.
  void markDeclined(String fileId) {
    final current = state[fileId];
    if (current?.isComplete == true) return;
    final updated = Map<String, FileTransferState>.from(state);
    updated[fileId] = FileTransferState(
      fileId: fileId,
      fileName: current?.fileName ?? '',
      sizeBytes: current?.sizeBytes ?? 0,
      totalChunks: 0,
      isImage: current?.isImage ?? false,
      width: current?.width,
      height: current?.height,
      videoThumb: current?.videoThumb,
      declined: true,
    );
    state = updated;
  }

  /// [row] with nothing under way. The counts go too, or its card shows a bar in
  /// place of its Download button.
  FileTransferState _notComing(FileTransferState row) =>
      row.copyWith(isDownloading: false, chunksReceived: 0, totalChunks: 0);

  /// Record why the bytes are not here yet. Rust's ask walk emits one of
  /// `requesting` / `waiting` / `gone` / `expired`, and the card says so instead
  /// of offering a button that would do nothing. Creates a minimal entry when
  /// none exists: a file that was never fetched has no transfer row.
  void onFileAvailability(String fileId, String availability, String peerId) {
    final current = state[fileId];
    if (current?.isComplete == true) return;
    final next = FileAvailabilityState(state: availability, peerId: peerId);
    final updated = Map<String, FileTransferState>.from(state);
    if (current == null) {
      updated[fileId] = FileTransferState(
        fileId: fileId,
        fileName: '',
        sizeBytes: 0,
        totalChunks: 0,
        availability: next,
      );
    } else {
      // Only a request on its way leaves a running download as it stands.
      final row = availability == FileAvailabilityState.requesting
          ? current
          : _notComing(current);
      updated[fileId] = row.copyWith(
        availability: next,
        // We are the ones asking, so an old auto-download-gate pin must not survive
        // to swallow the answer (issue #41): Rust re-stamps the receipt on every
        // re-dispatch, and a stale `declined` would drop the bytes we asked for.
        declined: availability == FileAvailabilityState.requesting
            ? false
            : current.declined,
      );
    }
    state = updated;
  }

  /// Forget why the bytes were missing, so the card and the hover bar go back
  /// to their plain Download button at once. A no-op when there is no entry.
  void clearAvailability(String fileId) {
    final current = state[fileId];
    if (current == null || current.availability == null) return;
    final updated = Map<String, FileTransferState>.from(state);
    updated[fileId] = current.copyWith(clearAvailability: true);
    state = updated;
  }

  /// Stop waiting for a file: cancel the outstanding ask in Rust, then drop the
  /// local explanation so the card offers Download again at once.
  ///
  /// Rethrows, so the caller can toast a failure: a cancel that silently did
  /// nothing is the broken promise this feature exists to end.
  Future<void> stopWaitingForFile(String fileId) async {
    await network_api.cancelFileRequest(fileId: fileId);
    _stopped.add(fileId);
    final current = state[fileId];
    if (current == null || current.isComplete) return;
    final updated = Map<String, FileTransferState>.from(state);
    updated[fileId] = _notComing(current).copyWith(clearAvailability: true);
    state = updated;
  }

  final _stopped = <String>{};

  /// Whether the person stopped waiting for this file, since when only they ask for it.
  bool isStopped(String fileId) => _stopped.contains(fileId);

  /// A storage node is filling this file right now (Rust says so once, when the
  /// download starts).
  static bool _fillsFromNode(FileTransferState? t) =>
      t?.availability?.state == FileAvailabilityState.node ||
      t?.availability?.state == FileAvailabilityState.ownNode;

  /// Clear the declined flag — called by every manual-download entry point so
  /// the real transfer's progress renders again. A stopped file is asked for again.
  void clearDeclined(String fileId) {
    _stopped.remove(fileId);
    final current = state[fileId];
    if (current == null || !current.declined) return;
    final updated = Map<String, FileTransferState>.from(state);
    updated[fileId] = current.copyWith(declined: false);
    state = updated;
  }

  void onFileProgress(String fileId, int chunksReceived, int totalChunks) {
    final updated = Map<String, FileTransferState>.from(state);
    final current = state[fileId];
    // Declined by the gate: the arriving bytes are discarded, never surfaced (#41).
    if (current?.declined == true || current?.isComplete == true) return;
    // The node may still take in what was on its way, and a storage node's download
    // hears of the stop only at its next window: it lands without a spinner, which
    // nothing would end if it does not.
    if (_stopped.contains(fileId)) return;
    // Bytes are moving, so whatever the card was explaining is over. Only a
    // node's download keeps its state: a video can be played while it runs.
    final fromNode = _fillsFromNode(current);
    if (current == null) {
      // WebRTC race: progress arrived before FileHeader, so make a minimal entry.
      updated[fileId] = FileTransferState(
        fileId: fileId,
        fileName: '',
        sizeBytes: 0,
        totalChunks: totalChunks,
        chunksReceived: chunksReceived,
        isDownloading: true,
      );
    } else if (current.totalChunks == 0 && totalChunks > 0) {
      // For streamed transfers, chunks represent MB received / MB total.
      updated[fileId] = current.copyWith(
        totalChunks: totalChunks,
        chunksReceived: chunksReceived,
        isDownloading: true, // Active progress → actively downloading.
        clearAvailability: !fromNode,
      );
    } else {
      updated[fileId] = current.copyWith(
        chunksReceived: chunksReceived,
        clearAvailability: !fromNode,
      );
    }
    state = updated;
  }

  /// The media budget took these files' bytes (S10): their finished state goes, so
  /// each card reads its row again and offers the download.
  void forgetEvicted(List<String> fileIds) {
    final gone = fileIds.where(state.containsKey).toList();
    if (gone.isEmpty) return;
    state = Map<String, FileTransferState>.from(state)
      ..removeWhere((id, t) => gone.contains(id) && !t.isDownloading);
  }

  void onFileCompleted(String fileId, String diskPath) {
    final current = state[fileId];
    final updated = Map<String, FileTransferState>.from(state);
    if (current != null) {
      updated[fileId] = current.copyWith(
        isComplete: true,
        isDownloading: false,
        diskPath: diskPath,
        chunksReceived: current.totalChunks > 0 ? current.totalChunks : 1,
        declined: false,
        clearAvailability: true,
      );
    } else {
      // File completed without a prior header (e.g., received via sync then stream).
      updated[fileId] = FileTransferState(
        fileId: fileId,
        fileName: 'file',
        sizeBytes: 0,
        totalChunks: 1,
        chunksReceived: 1,
        isComplete: true,
        isDownloading: false,
        diskPath: diskPath,
      );
    }
    state = updated;
  }

  void onFileFailed(String fileId, String error) {
    // Only a send of ours that has no post yet goes by its message id.
    _notSent(fileId, error);
    final current = state[fileId];
    final updated = Map<String, FileTransferState>.from(state);
    updated[fileId] = FileTransferState(
      fileId: fileId,
      fileName: current?.fileName ?? 'file',
      sizeBytes: current?.sizeBytes ?? 0,
      totalChunks: 0,
      isSending: current?.isSending ?? false,
      error: error,
      viaNode: current?.viaNode ?? false,
    );
    state = updated;
  }

  /// Drops what an earlier rebuild of [contentId] left here once its cached file
  /// is gone (the media budget and "Clear vault cache" remove those without an
  /// event): whoever asks for the file again would take the old path for the
  /// answer.
  void forgetGoneRebuild(String contentId) {
    bool stale(FileTransferState t) {
      final path = t.diskPath;
      return t.contentId == contentId &&
          t.isComplete &&
          path != null &&
          !File(path).existsSync();
    }

    if (!state.values.any(stale)) return;
    state = Map<String, FileTransferState>.from(state)
      ..removeWhere((_, t) => stale(t));
  }

  /// [contentId] is matched against transfers that have contentId set.
  void onVaultDownloadComplete(String contentId, String diskPath) {
    final updated = Map<String, FileTransferState>.from(state);
    bool found = false;
    for (final entry in updated.entries) {
      if (entry.value.contentId == contentId) {
        updated[entry.key] = entry.value.copyWith(
          isComplete: true,
          isDownloading: false,
          diskPath: diskPath,
        );
        found = true;
        break;
      }
    }
    // If no entry matched by contentId, create one so the polling loop can find it.
    if (!found) {
      updated['vault:$contentId'] = FileTransferState(
        fileId: 'vault:$contentId',
        fileName: 'file',
        sizeBytes: 0,
        totalChunks: 1,
        chunksReceived: 1,
        isComplete: true,
        isDownloading: false,
        diskPath: diskPath,
        contentId: contentId,
      );
    }
    state = updated;
  }
}

final fileTransferProvider =
    NotifierProvider<FileTransferNotifier, Map<String, FileTransferState>>(
      FileTransferNotifier.new,
    );
