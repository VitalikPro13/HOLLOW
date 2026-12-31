import 'dart:async';
import 'dart:convert' show base64Decode;
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:video_player/video_player.dart';
import 'package:visibility_detector/visibility_detector.dart';

import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/audio_playback_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/core/providers/video_playback_provider.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/vault_fetch.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/attachment_image.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_viewer_controls.dart';
import 'package:hollow/src/ui/media/media_playback_session.dart';
import 'package:hollow/src/ui/media/media_viewer_route.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';

/// Renders a video attachment inline in a message bubble.
///
/// Two sources, told apart by `attachment.videoThumb`: a VAULT video whose
/// `diskPath` is the `.webp` poster and whose bytes are reconstructed on first
/// play, or a DIRECT P2P video whose `diskPath` is the video itself. A direct
/// video shows the poster its sender shipped in the file card; a thumbnail is
/// cut from the bytes only for our own videos, or once the user opens one.
///
/// One video plays at a time, enforced through [currentlyPlayingVideoProvider].
class VideoMessageBubble extends ConsumerStatefulWidget {
  final FileAttachment attachment;

  /// Manual-download hook (issue #41). The bubble is the single face for every
  /// state, poster through download and progress to play, never a separate
  /// placeholder widget.
  final VoidCallback? onDownload;

  /// Why the bytes are not here yet: the caption under the poster and what the
  /// center control does. Defaults to the plain Download button.
  final FileCardStatus status;

  /// What the owning message is, so the viewer can act on it and walk the
  /// conversation. Absent where there is no message, as in a link card.
  final String? messageId;
  final String? senderId;
  final int? timestampMs;
  final bool isMine;

  /// A fixed album cell: the poster fills it and a tap opens the viewer,
  /// which owns playback, instead of playing inline in a tile.
  final Size? tileSize;

  /// The message's own server, whose vault holds the video; null for a direct
  /// message. Never the selected one: a split shows two.
  final String? serverId;

  /// The tile's corners inside its album.
  final BorderRadius? tileCorners;

  const VideoMessageBubble({
    super.key,
    required this.attachment,
    this.onDownload,
    this.status = const FileCardStatus(control: FileCardControl.download),
    this.messageId,
    this.senderId,
    this.timestampMs,
    this.isMine = false,
    this.tileSize,
    this.serverId,
    this.tileCorners,
  });

  @override
  ConsumerState<VideoMessageBubble> createState() => _VideoMessageBubbleState();
}

/// The hover fill of a control over media, in both themes.
final Color _kMediaHover = HollowColors.onMedia.withValues(alpha: 0.15);

enum _PlaybackState {
  thumbnail,
  preparing,
  playing,
}

class _VideoMessageBubbleState extends ConsumerState<VideoMessageBubble> {
  _PlaybackState _state = _PlaybackState.thumbnail;
  MediaPlaybackSession? _session;

  /// The press that fetches a vault video; Stop or a newer one ends the wait.
  int _fetch = 0;

  /// Why the last press brought no video, until the next one.
  String? _failure;

  /// Swallows the second half of a double click on Stop, which would land on
  /// the poster and ask for the video again.
  Timer? _justStopped;

  /// How much of the bubble shows, 0 to 1. The list keeps it mounted a while
  /// after it scrolled away.
  double _shown = 1;
  bool get _isVisible => _shown >= 0.5;

  /// Local thumbnail cache path for direct P2P videos. Null until extraction
  /// completes, and for a vault thumbnail, which is already an image on disk.
  String? _localThumbPath;
  bool _thumbExtractStarted = false;

  /// The user opened this video. Until then a video someone else sent is
  /// never handed to ffmpeg: it arrives with no interaction, and cutting a
  /// frame demuxes and decodes a stranger's container (C-FILES-02).
  bool _opened = false;

  /// Envelope-borne poster frame (FileHeader `thumb`, issue #41), so the bubble
  /// shows a real preview before any video bytes are local. The locally
  /// extracted 480p thumbnail supersedes it.
  Uint8List? _posterBytes;

  /// Intrinsic poster dimensions: the display-aspect fallback when the header
  /// carried no width or height (old sender, or a failed ffmpeg probe).
  Size? _posterDims;

  network_api.VideoThumbRef? get _vthumb => widget.attachment.videoThumb;

  /// This bubble's key in the "currently playing" provider.
  String get _playKey => widget.attachment.fileId;

  @override
  void initState() {
    super.initState();
    // Vault videos already have a thumbnail image at attachment.diskPath.
    _maybeExtractLocalThumb();
    _decodePoster();
  }

  @override
  void didUpdateWidget(covariant VideoMessageBubble old) {
    super.didUpdateWidget(old);
    // The diskPath may arrive only once the transfer completes, so extraction
    // is retried here.
    if (_localThumbPath == null) {
      _maybeExtractLocalThumb();
    }
    if (old.attachment.thumbB64 != widget.attachment.thumbB64) {
      _posterBytes = null;
      _posterDims = null;
      _decodePoster();
    }
  }

  /// Decodes the header poster. The bytes are a tiny base64 blob, so only the
  /// intrinsic dimensions go async, and only when the attachment has no w/h.
  void _decodePoster() {
    final b64 = widget.attachment.thumbB64;
    if (b64 == null || b64.isEmpty) return;
    Uint8List bytes;
    try {
      bytes = base64Decode(b64);
    } catch (_) {
      return;
    }
    _posterBytes = bytes;
    final hasDims = widget.attachment.width != null &&
        widget.attachment.height != null &&
        widget.attachment.height! > 0;
    if (hasDims) return;
    decodeImageFromList(bytes).then((img) {
      final dims = Size(img.width.toDouble(), img.height.toDouble());
      img.dispose();
      if (mounted && dims.height > 0) {
        setState(() => _posterDims = dims);
      }
    }).catchError((_) {});
  }

  @override
  void dispose() {
    _justStopped?.cancel();
    _releaseSession();
    super.dispose();
  }

  /// Drops this bubble's hold. The fullscreen view may still be rendering the
  /// same session, so the controller dies only once nobody holds it.
  void _releaseSession() {
    final session = _session;
    _session = null;
    if (session == null) return;
    session.removeListener(_onSessionChanged);
    session.release(this).catchError((Object _) {});
  }

  void _onSessionChanged() {
    if (mounted) setState(() {});
  }

  Future<void> _maybeExtractLocalThumb() async {
    if (_vthumb != null) return;
    final videoPath = _resolveVideoPath();
    if (videoPath == null) {
      // Gone from this device: bytes that land anew get a try of their own.
      _thumbExtractStarted = false;
      return;
    }
    if (_thumbExtractStarted) return;

    final cached = VideoThumbnailService.cachedThumbFor(videoPath);
    if (cached != null) {
      _thumbExtractStarted = true;
      if (mounted) setState(() => _localThumbPath = cached);
      return;
    }
    // The sender's poster rides the file card; a received video waits for the
    // tap, which calls back here. In an imported archive "mine" is the
    // archive's own claim and the bytes are its exporter's, so it waits too.
    final received = !widget.isMine ||
        VideoThumbnailService.archiveViewOf(videoPath) != null;
    if (received && !_opened) return;
    if (!_opened &&
        !ref
            .read(fileTransferProvider.notifier)
            .mayCutForCard(widget.attachment.fileId)) {
      return;
    }

    _thumbExtractStarted = true;
    final extracted = await VideoThumbnailService.ensureCachedThumb(videoPath);
    if (extracted != null && mounted) {
      setState(() => _localThumbPath = extracted);
    }
  }

  /// The thumbnail image to display, or null when the bubble must fall back to
  /// its placeholder.
  String? _resolveThumbnailImagePath() {
    // For a vault video attachment.diskPath IS the thumbnail .webp.
    if (_vthumb != null) {
      final p = widget.attachment.diskPath;
      if (p != null && File(p).existsSync()) return p;
      return null;
    }
    return _localThumbPath;
  }

  String? _resolveVideoPath() {
    if (_vthumb != null) return null;
    final attachPath = widget.attachment.diskPath;
    if (attachPath != null && File(attachPath).existsSync()) return attachPath;
    final transfer = ref.read(fileTransferProvider)[widget.attachment.fileId];
    final transferPath = transfer?.diskPath;
    if (transferPath != null && File(transferPath).existsSync()) return transferPath;
    return null;
  }

  bool _canPlay() {
    if (_vthumb != null) return true;
    return _resolveVideoPath() != null || _nodeStreamPeer() != null;
  }

  /// The author whose storage node is filling this video right now, if any:
  /// Play then streams it from the loopback while chunks arrive.
  String? _nodeStreamPeer() {
    final a = ref.read(fileTransferProvider)[widget.attachment.fileId]?.availability;
    if (a == null) return null;
    return a.state == FileAvailabilityState.node ||
            a.state == FileAvailabilityState.ownNode
        ? a.peerId
        : null;
  }

  /// The user asked for this video, so its bytes may now be decoded.
  void _markOpened() {
    if (_opened) return;
    _opened = true;
    unawaited(_maybeExtractLocalThumb());
  }

  Future<void> _onPlayTapped({bool fullscreen = false}) async {
    // A tap while one is preparing would ask Rust for a second stream.
    if (!_canPlay() ||
        _state == _PlaybackState.preparing ||
        (_justStopped?.isActive ?? false)) {
      return;
    }
    _markOpened();
    ref.read(currentlyPlayingVideoProvider.notifier).state = _playKey;
    // The audio slot keeps the last clip's key after it ended, so only a clip
    // that took it since the press counts.
    final audio = ref.read(currentlyPlayingAudioProvider);
    final shown = math.min(0.5, _shown);
    // A video can take minutes to come, and the person does other things
    // meanwhile.
    bool stillWanted() =>
        ref.read(currentlyPlayingVideoProvider) == _playKey &&
        ref.read(currentlyPlayingAudioProvider) == audio &&
        _shown >= shown;

    final vthumb = _vthumb;
    String? videoPath;
    if (vthumb != null) {
      final fetch = ++_fetch;
      setState(() {
        _state = _PlaybackState.preparing;
        _failure = null;
      });
      videoPath = await _resolveVaultVideoPath(vthumb, fetch);
      if (!mounted || fetch != _fetch) return;
      if (videoPath == null || !stillWanted()) {
        setState(() => _state = _PlaybackState.thumbnail);
        return;
      }
    } else {
      videoPath = _resolveVideoPath();
    }

    final nodePeer = videoPath == null ? _nodeStreamPeer() : null;
    if (nodePeer != null) {
      final session = await _ensureNodeSession(nodePeer, stillWanted);
      if (session != null && mounted && fullscreen) {
        _openFullscreen(session, backToPoster: widget.tileSize != null);
      }
      return;
    }
    if (videoPath == null) return;

    final session = await _ensureSession(videoPath, stillWanted);
    if (session == null || !mounted) return;
    if (fullscreen) _openFullscreen(session);
  }

  /// The disk path of the vault video, fetched when it is not here; null when it
  /// did not come, with [_failure] saying why.
  Future<String?> _resolveVaultVideoPath(
      network_api.VideoThumbRef vthumb, int fetch) async {
    final serverId = widget.serverId;
    if (serverId == null) return null;
    final container = ProviderScope.containerOf(context, listen: false);
    String? error;
    try {
      final got = await fetchFromVault(
        container,
        serverId: serverId,
        contentId: vthumb.cid,
        wanted: () => mounted && fetch == _fetch,
      );
      if (got.path != null) return got.path;
      error = got.error;
    } catch (e) {
      debugPrint('[VideoBubble] vault download failed: $e');
      error = '';
    }
    if (error != null && mounted && fetch == _fetch) {
      _failure = vaultFailureLineFor(container, error, widget.senderId);
    }
    return null;
  }

  /// Ends the fetch here and in the node, which would else go on asking members
  /// for the video.
  void _stopFetching() {
    _fetch++;
    final serverId = widget.serverId;
    if (serverId != null) {
      ref
          .read(vaultStatusProvider.notifier)
          .onDownloadStopped(serverId, _vthumb!.cid);
    }
    _justStopped = Timer(const Duration(milliseconds: 400), () {});
    setState(() => _state = _PlaybackState.thumbnail);
    network_api
        .cancelFileRequest(fileId: widget.attachment.fileId)
        .catchError((Object e) {
      debugPrint('[VideoBubble] could not stop the download: $e');
    });
  }

  /// The session for [videoPath], reusing the live one so that opening the
  /// fullscreen view never restarts playback from zero. Null, back at the
  /// poster, once it is no longer [wanted].
  Future<MediaPlaybackSession?> _ensureSession(
      String videoPath, bool Function() wanted) async {
    final existing = _session;
    if (existing != null &&
        !existing.isReleased &&
        existing.diskPath == videoPath) {
      if (mounted && _state != _PlaybackState.playing) {
        setState(() => _state = _PlaybackState.playing);
      }
      return existing;
    }

    if (mounted) setState(() => _state = _PlaybackState.preparing);
    try {
      final session = await MediaPlaybackSession.open(videoPath);
      session.retain(this);
      if (!mounted || !wanted()) {
        session.release(this).catchError((Object _) {});
        if (mounted) setState(() => _state = _PlaybackState.thumbnail);
        return null;
      }
      _releaseSession();
      _session = session;
      session.addListener(_onSessionChanged);
      await session.controller.play();
      if (mounted) setState(() => _state = _PlaybackState.playing);
      return session;
    } catch (e) {
      debugPrint('[VideoBubble] failed to initialize player: $e');
      if (mounted) setState(() => _state = _PlaybackState.thumbnail);
      return null;
    }
  }

  /// Play on a video a storage node is still filling: Rust hands out the URL
  /// once the first and last chunks are here; until then the poster and the
  /// progress stay and Play stays available. Null too once it is no longer
  /// [wanted].
  Future<MediaPlaybackSession?> _ensureNodeSession(
      String peer, bool Function() wanted) async {
    final key = 'node:${widget.attachment.fileId}';
    final existing = _session;
    if (existing != null && !existing.isReleased && existing.diskPath == key) {
      if (mounted) setState(() => _state = _PlaybackState.playing);
      return existing;
    }
    if (mounted) setState(() => _state = _PlaybackState.preparing);
    try {
      final url = await AtRest.nodeStreamUrl(widget.attachment.fileId, peer);
      final session = await MediaPlaybackSession.openUrl(url, key);
      session.retain(this);
      if (!mounted || !wanted()) {
        session.release(this).catchError((Object _) {});
        if (mounted) setState(() => _state = _PlaybackState.thumbnail);
        return null;
      }
      _releaseSession();
      _session = session;
      session.addListener(_onSessionChanged);
      await session.controller.play();
      if (mounted) setState(() => _state = _PlaybackState.playing);
      return session;
    } catch (e) {
      debugPrint('[VideoBubble] node stream not ready: $e');
      if (mounted) setState(() => _state = _PlaybackState.thumbnail);
      // The download finished meanwhile: play the file itself.
      if ('$e'.contains(AtRest.nodeStreamComplete)) {
        final path = _resolveVideoPath();
        if (path != null) return _ensureSession(path, wanted);
      }
      return null;
    }
  }

  void _onVisibilityChanged(VisibilityInfo info) {
    final wasVisible = _isVisible;
    _shown = info.visibleFraction;
    // The fullscreen view covers the bubble, so scrolling out from under it is
    // not a reason to pause what the user is watching.
    if (_session?.viewerHolds == true) return;
    if (wasVisible && !_isVisible && _state == _PlaybackState.playing) {
      _session?.controller.pause();
    }
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);

    // Neither listener may tear the session down under the fullscreen view.
    ref.listen<String?>(currentlyPlayingVideoProvider, (prev, next) {
      if (_session?.viewerHolds == true) return;
      if (next != _playKey && _state == _PlaybackState.playing) {
        _releaseSession();
        if (mounted) setState(() => _state = _PlaybackState.thumbnail);
      }
    });

    // Audio and video share one playback slot.
    ref.listen<String?>(currentlyPlayingAudioProvider, (prev, next) {
      if (_session?.viewerHolds == true) return;
      if (next != null && _state == _PlaybackState.playing) {
        _releaseSession();
        if (mounted) setState(() => _state = _PlaybackState.thumbnail);
      }
    });

    final size = _resolveDisplaySize();

    return VisibilityDetector(
      key: ValueKey('video_bubble_${widget.attachment.fileId}'),
      onVisibilityChanged: _onVisibilityChanged,
      child: RepaintBoundary(
        child: ClipRRect(
          borderRadius: _corners(hollow),
          child: SizedBox(
            width: size.width,
            height: size.height,
            child: switch (_state) {
              _PlaybackState.thumbnail => _buildThumbnail(hollow),
              _PlaybackState.preparing => _buildPreparing(),
              _PlaybackState.playing => _buildPlaying(hollow),
            },
          ),
        ),
      ),
    );
  }

  BorderRadius _corners(HollowTheme hollow) =>
      widget.tileCorners ??
      BorderRadius.circular(hollow.pictureRadius(hollow.radiusMd,
          shortest: _resolveDisplaySize().shortestSide));

  /// The bubble's display dimensions, from the FileHeader's pixel dimensions so
  /// image and video bubbles share one source of truth.
  ///
  /// Falls back to the poster's intrinsic aspect and then to 16:9, for an old
  /// client or a failed ffmpeg probe that left no dimensions.
  Size _resolveDisplaySize() {
    final tile = widget.tileSize;
    if (tile != null) return tile;
    const maxWidth = 320.0;
    const maxHeight = 260.0;
    double? srcW = widget.attachment.width?.toDouble();
    double? srcH = widget.attachment.height?.toDouble();
    if ((srcW == null || srcH == null || srcH <= 0) && _posterDims != null) {
      srcW = _posterDims!.width;
      srcH = _posterDims!.height;
    }
    if (srcW != null && srcH != null && srcH > 0) {
      final aspect = srcW / srcH;
      double w, h;
      if (aspect > maxWidth / maxHeight) {
        w = maxWidth;
        h = maxWidth / aspect;
      } else {
        h = maxHeight;
        w = maxHeight * aspect;
      }
      return Size(w, h);
    }
    return const Size(maxWidth, maxWidth * 9 / 16);
  }

  /// Poster layer shared by the thumbnail and preparing states, in precedence
  /// order: local extracted thumbnail, header poster, dark gradient. Never a
  /// flat black slab.
  Widget _posterLayer(String? thumbPath) {
    if (thumbPath != null) {
      return AttachmentImage(
        path: thumbPath,
        fit: BoxFit.cover,
        gaplessPlayback: true,
        errorWidget: _posterFallbackLayer(),
      );
    }
    return _posterFallbackLayer();
  }

  Widget _posterFallbackLayer() {
    final poster = _posterBytes;
    if (poster != null) {
      return Image.memory(
        poster,
        fit: BoxFit.cover,
        gaplessPlayback: true,
        errorBuilder: (_, e, s) => const _VideoBackdrop(),
      );
    }
    return const _VideoBackdrop();
  }

  Widget _buildThumbnail(HollowTheme hollow) {
    final thumbPath = _resolveThumbnailImagePath();
    final canPlay = _canPlay();

    // Per-file select: fileTransferProvider replaces its whole map on EVERY
    // chunk event, so an unrelated download rebuilds every visible thumbnail.
    final transfer = ref.watch(
        fileTransferProvider.select((t) => t[widget.attachment.fileId]));
    final isDownloading = transfer != null &&
        !transfer.isComplete &&
        !transfer.declined &&
        (transfer.isDownloading || transfer.totalChunks > 0);
    final progress = isDownloading ? transfer.progress : 0.0;
    final control = widget.status.control;
    // Why the bytes are missing, said over the poster instead of behind an
    // inert button.
    final blocked = !canPlay &&
        !isDownloading &&
        widget.status.caption != null &&
        control != FileCardControl.download;
    // No local bytes and nothing in flight makes the center control a download
    // button rather than an inert play button (issue #41).
    final showDownload = !canPlay &&
        !isDownloading &&
        widget.onDownload != null &&
        control == FileCardControl.download;

    final isTile = widget.tileSize != null;
    // Its line needs the whole bubble, the badges' corners too.
    final failure = _failure != null && !isTile;
    final tapAction = canPlay
        ? (isTile ? _onTileTapped : _onPlayTapped)
        : (showDownload ? () => widget.onDownload!() : null);
    // A surface that takes no taps must not be announced as a button, nor offer
    // "Download" to a screen reader.
    final name = _vthumb?.name ?? widget.attachment.fileName;
    final semanticLabel = canPlay
        ? 'Play $name'
        : (showDownload ? 'Download $name' : null);

    return HollowFocusRing(
      enabled: tapAction != null,
      onActivate: tapAction,
      borderRadius: _corners(hollow),
      child: MouseRegion(
      cursor: tapAction != null ? SystemMouseCursors.click : MouseCursor.defer,
      child: GestureDetector(
        onTap: tapAction,
        child: Semantics(
        button: tapAction != null,
        label: semanticLabel,
        child: Stack(
          fit: StackFit.expand,
          children: [
            _posterLayer(thumbPath),
            if (blocked)
              Container(
                color: HollowColors.mediaBlack.withValues(alpha: 0.65),
                child: Center(
                  child: Padding(
                    padding:
                        const EdgeInsets.symmetric(horizontal: HollowSpacing.md),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (control == FileCardControl.busy)
                          const HollowSpinner.large()
                        else
                          Icon(LucideIcons.cloudOff,
                              color: hollow.textSecondary, size: 32),
                        const SizedBox(height: HollowSpacing.xs),
                        Text(widget.status.caption!,
                          textAlign: TextAlign.center,
                          style: HollowTypography.caption.copyWith(
                            color: hollow.textSecondary)),
                      ],
                    ),
                  ),
                ),
              )
            else if (isDownloading && !canPlay)
              // The progress ring takes the same circle the play and download
              // buttons occupy, so the swap never reads as a different widget.
              Center(
                child: _CenterCircle(
                  child: HollowSpinner.large(
                    value: progress > 0 ? progress.clamp(0.0, 1.0) : null,
                    color: HollowColors.onMedia,
                  ),
                ),
              )
            else if (failure)
              Container(
                color: HollowColors.mediaBlack.withValues(alpha: 0.65),
                padding: const EdgeInsets.all(HollowSpacing.md),
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    const Icon(LucideIcons.play,
                        color: HollowColors.onMedia, size: 28),
                    const SizedBox(height: HollowSpacing.sm),
                    // At a large text size a narrow bubble has no room for the
                    // whole line, which shrinks rather than losing its end.
                    Flexible(
                      child: LayoutBuilder(
                        builder: (context, box) => FittedBox(
                          fit: BoxFit.scaleDown,
                          child: SizedBox(
                            width: box.maxWidth,
                            child: Text(
                              _failure!,
                              textAlign: TextAlign.center,
                              style: HollowTypography.bodySmall
                                  .copyWith(color: HollowColors.onMedia),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
              )
            else
              Center(
                child: _CenterCircle(
                  child: Icon(
                    canPlay
                        ? LucideIcons.play
                        : control == FileCardControl.none
                            ? LucideIcons.videoOff
                            : LucideIcons.download,
                    color: HollowColors.onMedia,
                    size: 28,
                  ),
                ),
              ),
            // No poster says which video this is (an imported archive's,
            // whose card carries none), so its name does.
            if (thumbPath == null && _posterBytes == null && !isTile)
              Positioned(
                left: HollowSpacing.sm,
                top: HollowSpacing.sm,
                right: HollowSpacing.sm,
                child: Align(
                  alignment: Alignment.centerLeft,
                  child: _Badge(text: widget.attachment.fileName, hollow: hollow),
                ),
              ),
            if (isDownloading)
              Positioned(
                left: 0,
                right: 0,
                bottom: 0,
                child: LinearProgressIndicator(
                  value: progress > 0 ? progress : null,
                  minHeight: 3,
                  color: hollow.accent,
                  backgroundColor: HollowColors.onMedia.withValues(alpha: 0.1),
                ),
              ),
            if (isDownloading)
              Positioned(
                left: HollowSpacing.sm,
                bottom: HollowSpacing.sm + 3,
                child: _Badge(
                  text: '${(progress * 100).toInt()}%',
                  hollow: hollow,
                ),
              )
            else if (_vthumb != null && _vthumb!.durMs > 0 && !failure)
              Positioned(
                left: HollowSpacing.sm,
                bottom: HollowSpacing.sm,
                child: _Badge(text: _formatDuration(_vthumb!.durMs), hollow: hollow),
              ),
            if (!isTile && !failure)
            Positioned(
              right: HollowSpacing.sm,
              bottom: HollowSpacing.sm,
              child: _Badge(
                text: _formatBytes(
                  _vthumb != null
                      ? _vthumb!.size.toInt()
                      : widget.attachment.sizeBytes,
                ),
                hollow: hollow,
              ),
            ),
          ],
        ),
        ),
      ),
      ),
    );
  }

  Widget _buildPreparing() {
    final thumbPath = _resolveThumbnailImagePath();
    final vthumb = _vthumb;
    final serverId = widget.serverId;
    // Null while nobody is asked for a piece: the video is here or opening.
    final percent = ref.watch(vaultStatusProvider.select((all) {
      final status = all[serverId]?.activeDownloads[vthumb?.cid];
      return status == null || status.phase == 'failed'
          ? null
          : (status.progress * 100).floor().clamp(0, 99);
    }));
    final label = percent == null
        ? 'Opening the video...'
        : percent == 0
            ? 'Getting the video...'
            : 'Getting the video, $percent%';

    return Stack(
      fit: StackFit.expand,
      children: [
        _posterLayer(thumbPath),
        Container(color: HollowColors.mediaBlack.withValues(alpha: 0.65)),
        Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            HollowSpinner.large(
              value: percent == null || percent == 0 ? null : percent / 100,
              color: HollowColors.onMedia,
            ),
            const SizedBox(height: HollowSpacing.sm),
            Flexible(
              child: Text(
                label,
                style: HollowTypography.bodySmall
                    .copyWith(color: HollowColors.onMedia),
                textAlign: TextAlign.center,
              ),
            ),
            if (percent != null) ...[
              const SizedBox(height: HollowSpacing.md),
              HollowPressable(
                onTap: _stopFetching,
                semanticLabel: 'Stop getting this video',
                borderRadius: BorderRadius.circular(
                    HollowTheme.of(context).radiusMd),
                border: Border.all(
                    color: HollowColors.onMedia.withValues(alpha: 0.85)),
                // The theme's own hover surface is as light as the label.
                hoverColor: _kMediaHover,
                // A finger needs 44 px.
                padding: EdgeInsets.symmetric(
                  horizontal: HollowSpacing.md,
                  vertical: isMobileMediaPlatform
                      ? HollowSpacing.md
                      : HollowSpacing.xs,
                ),
                child: Text(
                  'Stop',
                  style: HollowTypography.label
                      .copyWith(color: HollowColors.onMedia),
                ),
              ),
            ],
          ],
        ),
      ],
    );
  }

  /// The playing state. While the fullscreen view holds the session the bubble
  /// draws its poster instead: two VideoPlayer widgets on one controller
  /// double-render through fvp on Windows.
  Widget _buildPlaying(HollowTheme hollow) {
    final session = _session;
    if (session == null) return _buildThumbnail(hollow);
    if (session.viewerHolds) {
      return Stack(
        fit: StackFit.expand,
        children: [
          _posterLayer(_resolveThumbnailImagePath()),
          Container(color: HollowColors.mediaBlack.withValues(alpha: 0.55)),
        ],
      );
    }
    return InlineVideoPlayer(
      controller: session.controller,
      hollow: hollow,
      onFullscreen: () => _openFullscreen(session),
    );
  }

  /// An album cell opens the viewer. A video a storage node is still filling
  /// has no path for the viewer to open, so the cell opens its node stream and
  /// hands that to the viewer.
  void _onTileTapped() {
    if (_vthumb == null && _resolveVideoPath() == null && _nodeStreamPeer() != null) {
      _markOpened();
      unawaited(_onPlayTapped(fullscreen: true));
      return;
    }
    _openInViewer();
  }

  /// Opens the viewer on this video without an inline session: an album
  /// cell is too small to play in, and the viewer opens its own.
  void _openInViewer() {
    _markOpened();
    final path = _resolveVideoPath();
    final item = MediaItem(
      attachment: widget.attachment,
      messageId: widget.messageId,
      senderId: widget.senderId,
      timestampMs: widget.timestampMs,
      isMine: widget.isMine,
    );
    unawaited(openMediaViewer(
      context,
      path == null ? item : item.withDiskPath(path),
    ).then((_) => restoreAppOrientation()));
  }

  /// Hands the live session to the viewer. The controller is never disposed
  /// for the handoff, so position and play state survive both ways.
  /// [backToPoster]: an album cell, too small to keep playing in, drops the
  /// session and shows its poster again once the viewer closes.
  void _openFullscreen(MediaPlaybackSession session, {bool backToPoster = false}) {
    session.attachViewer();
    openMediaViewer(
      context,
      MediaItem(
        attachment: widget.attachment,
        messageId: widget.messageId,
        senderId: widget.senderId,
        timestampMs: widget.timestampMs,
        isMine: widget.isMine,
        session: session,
      ),
      enterFullscreen: true,
    ).then((_) {
      session.releaseViewer();
      restoreAppOrientation();
      if (backToPoster && mounted && identical(_session, session)) {
        _releaseSession();
        setState(() => _state = _PlaybackState.thumbnail);
      }
    });
  }
}

/// Inline player wrapper owning the control bar's auto-fade timer.
///
/// The [controller] belongs to the PARENT: this widget never disposes it.
/// Shared with [LinkPreviewCard] (issue #45) so both surfaces get the same
/// controls rather than a second half-built player.
class InlineVideoPlayer extends StatefulWidget {
  final VideoPlayerController controller;
  final HollowTheme hollow;

  /// Fullscreen handoff. Cards pass null, because their source is a remote URL
  /// and the fullscreen viewer takes a disk path.
  final VoidCallback? onFullscreen;

  /// Inside the media viewer, where the same control leaves the fullscreen.
  final bool isFullscreen;

  const InlineVideoPlayer({
    super.key,
    required this.controller,
    required this.hollow,
    this.onFullscreen,
    this.isFullscreen = false,
  });

  @override
  State<InlineVideoPlayer> createState() => InlineVideoPlayerState();
}

class InlineVideoPlayerState extends State<InlineVideoPlayer> {
  bool _controlsVisible = true;
  Timer? _hideTimer;
  bool _isHovering = false;

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onControllerTick);
    _scheduleHide();
  }

  @override
  void dispose() {
    _hideTimer?.cancel();
    widget.controller.removeListener(_onControllerTick);
    super.dispose();
  }

  void _onControllerTick() {
    if (mounted) setState(() {});
  }

  void _scheduleHide() {
    _hideTimer?.cancel();
    if (_isHovering || !widget.controller.value.isPlaying) return;
    _hideTimer = Timer(const Duration(seconds: 1), () {
      if (mounted) setState(() => _controlsVisible = false);
    });
  }

  void _showControlsAndReschedule() {
    if (!_controlsVisible) {
      setState(() => _controlsVisible = true);
    }
    _scheduleHide();
  }

  void _onHoverEnter(_) {
    _isHovering = true;
    _showControlsAndReschedule();
  }

  void _onHoverExit(_) {
    _isHovering = false;
    _scheduleHide();
  }

  void _togglePlayPause() {
    final c = widget.controller;
    if (c.value.isPlaying) {
      c.pause();
    } else {
      c.play();
    }
    _showControlsAndReschedule();
  }

  @override
  Widget build(BuildContext context) {
    final c = widget.controller;
    final hollow = widget.hollow;

    return MouseRegion(
      onEnter: _onHoverEnter,
      onExit: _onHoverExit,
      onHover: (_) => _showControlsAndReschedule(),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: _togglePlayPause,
        child: Stack(
          fit: StackFit.expand,
          children: [
            Container(
              color: HollowColors.mediaBlack,
              child: Center(
                child: AspectRatio(
                  aspectRatio: c.value.aspectRatio,
                  child: VideoPlayer(c),
                ),
              ),
            ),
            Positioned(
              left: 0,
              right: 0,
              bottom: 0,
              child: AnimatedOpacity(
                opacity: _controlsVisible ? 1.0 : 0.0,
                duration: HollowDurations.fast,
                child: IgnorePointer(
                  ignoring: !_controlsVisible,
                  child: _ControlBar(
                    controller: c,
                    hollow: hollow,
                    onPlayPause: _togglePlayPause,
                    onFullscreen: widget.onFullscreen,
                    isFullscreen: widget.isFullscreen,
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _ControlBar extends StatelessWidget {
  final VideoPlayerController controller;
  final HollowTheme hollow;
  final VoidCallback onPlayPause;

  /// Null hides the button: a link-preview card has no disk path to hand the
  /// media viewer.
  final VoidCallback? onFullscreen;
  final bool isFullscreen;

  const _ControlBar({
    required this.controller,
    required this.hollow,
    required this.onPlayPause,
    this.onFullscreen,
    this.isFullscreen = false,
  });

  /// Below this the bubble is too narrow for the time and the slider both, and
  /// the four controls matter more.
  static const double _timeFloor = 220;

  @override
  Widget build(BuildContext context) {
    final value = controller.value;
    final isPlaying = value.isPlaying;
    final durationMs = value.duration.inMilliseconds;

    return Container(
      decoration: BoxDecoration(
        gradient: LinearGradient( // design-ignore: legibility scrim under the controls, fading to the video
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [
            Colors.transparent,
            HollowColors.mediaBlack.withValues(alpha: 0.75),
          ],
        ),
      ),
      padding: const EdgeInsets.fromLTRB(
        HollowSpacing.xs,
        HollowSpacing.lg,
        HollowSpacing.xs,
        HollowSpacing.xxs,
      ),
      child: LayoutBuilder(
        builder: (context, constraints) {
          final showTime = constraints.maxWidth >= _timeFloor;
          return Row(
            children: [
              _IconBtn(
                icon: isPlaying ? LucideIcons.pause : LucideIcons.play,
                onTap: onPlayPause,
              ),
              const SizedBox(width: HollowSpacing.xs),
              if (showTime) ...[
                Text(
                  '${formatMediaDuration(value.position)} / '
                  '${formatMediaDuration(value.duration)}',
                  style: HollowTypography.caption.copyWith(
                    color: HollowColors.onMedia,
                    fontFeatures: const [FontFeature.tabularFigures()],
                    decoration: TextDecoration.none,
                  ),
                ),
                const SizedBox(width: HollowSpacing.xs),
              ],
              Expanded(
                child: HollowSlider(
                  onMedia: true,
                  min: 0,
                  max: durationMs.toDouble().clamp(1, double.infinity),
                  value: value.position.inMilliseconds
                        .clamp(0, durationMs)
                        .toDouble(),
                  onChanged: (v) =>
                        controller.seekTo(Duration(milliseconds: v.toInt())),
                ),
              ),
              const SizedBox(width: HollowSpacing.xs),
              VerticalVolumePopover(
                controller: controller,
                iconSize: 16,
                padding: const EdgeInsets.all(HollowSpacing.sm),
              ),
              if (onFullscreen != null) ...[
                const SizedBox(width: HollowSpacing.xs),
                _IconBtn(
                  icon: isFullscreen
                      ? LucideIcons.minimize2
                      : LucideIcons.maximize2,
                  onTap: onFullscreen!,
                ),
              ],
            ],
          );
        },
      ),
    );
  }
}

class _IconBtn extends StatelessWidget {
  final IconData icon;
  final VoidCallback onTap;

  const _IconBtn({required this.icon, required this.onTap});

  @override
  Widget build(BuildContext context) {
    String label;
    if (icon == LucideIcons.play) {
      label = 'Play video';
    } else if (icon == LucideIcons.pause) {
      label = 'Pause video';
    } else if (icon == LucideIcons.maximize2) {
      label = 'Enter fullscreen';
    } else if (icon == LucideIcons.minimize2) {
      label = 'Exit fullscreen';
    } else {
      label = 'Video control';
    }
    return HollowPressable(
      onTap: onTap,
      semanticLabel: label,
      borderRadius: BorderRadius.circular(HollowTheme.of(context).radiusXs),
      padding: const EdgeInsets.all(HollowSpacing.sm),
      hoverColor: _kMediaHover,
      child: Icon(icon, color: HollowColors.onMedia, size: 16),
    );
  }
}

/// The single 64 px scrim circle every center control lives in, so a control
/// swap never reads as a different widget.
class _CenterCircle extends StatelessWidget {
  final Widget child;

  const _CenterCircle({required this.child});

  @override
  Widget build(BuildContext context) {
    return Container(
      width: 64,
      height: 64,
      decoration: BoxDecoration(
        color: HollowColors.mediaBlack.withValues(alpha: 0.55),
        shape: BoxShape.circle,
        border: Border.all(
          color: HollowColors.onMedia.withValues(alpha: 0.85),
          width: 2,
        ),
      ),
      child: Center(child: child),
    );
  }
}

/// Background for a video bubble with no poster. Dark in both themes, because
/// the white-on-scrim center controls need the contrast.
class _VideoBackdrop extends StatelessWidget {
  const _VideoBackdrop();

  @override
  Widget build(BuildContext context) {
    return const ColoredBox(color: HollowColors.mediaBlack);
  }
}

class _Badge extends StatelessWidget { // design-ignore: a scrim label over video, not a theme surface
  final String text;
  final HollowTheme hollow;

  const _Badge({required this.text, required this.hollow});

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.sm,
        vertical: HollowSpacing.xxs,
      ),
      decoration: BoxDecoration(
        color: HollowColors.mediaBlack.withValues(alpha: 0.65),
        borderRadius: BorderRadius.circular(hollow.radiusXs),
      ),
      child: Text(
        text,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: HollowTypography.caption.copyWith(
          color: HollowColors.onMedia,
          fontWeight: FontWeight.w500,
        ),
      ),
    );
  }
}

String _formatDuration(int ms) {
  final totalSec = (ms / 1000).round();
  final m = totalSec ~/ 60;
  final s = totalSec % 60;
  return '$m:${s.toString().padLeft(2, '0')}';
}

String _formatBytes(int b) {
  if (b < 1024) return '$b B';
  if (b < 1024 * 1024) return '${(b / 1024).toStringAsFixed(1)} KB';
  if (b < 1024 * 1024 * 1024) {
    return '${(b / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
  return '${(b / (1024 * 1024 * 1024)).toStringAsFixed(1)} GB';
}
