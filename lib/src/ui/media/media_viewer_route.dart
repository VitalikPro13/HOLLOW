import 'dart:async';
import 'dart:io' show File;
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:video_player/video_player.dart';

import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/perf_sentinel.dart';
import 'package:hollow/src/core/providers/app_shortcuts_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/chat/chat_input_shortcuts.dart';
import 'package:hollow/src/ui/chat/emoji_picker.dart';
import 'package:hollow/src/ui/components/attachment_image.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/ui/components/leaves_with_channel.dart';
import 'package:hollow/src/ui/components/overlay_hosts.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart';
import 'package:hollow/src/ui/shell/window_chrome_insets.dart';
import 'package:hollow/src/ui/media/media_info_panel.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_strip.dart';
import 'package:hollow/src/ui/media/media_video_page.dart';
import 'package:hollow/src/ui/media/media_viewer_controls.dart';
import 'package:hollow/src/ui/media/media_viewer_scope.dart';
import 'package:hollow/src/ui/media/media_zoom_math.dart';
import 'package:hollow/src/ui/media/media_zoom_view.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';

/// How many items each page of the conversation's media brings in.
const int _kPageSize = 40;

/// Distance from either end of the loaded list that triggers the next page.
const int _kPrefetchMargin = 3;

/// Drag distance past which a swipe down dismisses the viewer.
const double _kDismissDrag = 120;

/// How long the controls stay up after the last use before they fade.
const Duration kMediaChromeHideDelay = Duration(seconds: 2);

/// Crisp pixels past twice actual size. A viewing preference rather than a
/// setting, so it lives for the process and never reaches the disk.
@visibleForTesting
bool mediaViewerCrispPixels = true;

/// Opens the media viewer for [item], picking up the host's
/// [MediaViewerScope].
///
/// The scope is read HERE rather than inside the viewer, because the viewer is
/// a route and a route is built under the Navigator, not under the surface that
/// pushed it.
Future<void> openMediaViewer(
  BuildContext context,
  MediaItem item, {
  bool enterFullscreen = false,
}) {
  final scope = MediaViewerScope.maybeOf(context);
  return Navigator.of(context).push(mediaViewerRoute(
    item: item,
    mediaContext: scope?.mediaContext,
    actions: scope?.actions ?? MediaViewerActions.none,
    enterFullscreen: enterFullscreen,
    channelKey: ChannelSurface.keyOf(context),
  ));
}

/// The route the viewer lives on: opaque and full bleed, because a dialog's
/// blur barrier and inset box are the opposite of a viewer. It leaves with the
/// channel of [mediaContext], or with [channelKey] where the host has none.
Route<void> mediaViewerRoute({
  required MediaItem item,
  MediaContext? mediaContext,
  MediaViewerActions actions = MediaViewerActions.none,
  bool enterFullscreen = false,
  String? channelKey,
}) {
  const fade = Duration(milliseconds: 150);
  Widget page(BuildContext _) => LeavesWithChannel.over(
      mediaContext?.contextType == 'channel'
          ? mediaContext!.contextId
          : channelKey,
      MediaViewerView(
        item: item,
        mediaContext: mediaContext,
        actions: actions,
        enterFullscreen: enterFullscreen,
      ));
  if (isMobileMediaPlatform) {
    return hollowMobileRoute<void>(
      builder: page,
      transition: HollowRouteTransition.fade,
      duration: fade,
    );
  }
  final reduce = ReduceMotionController.instance.isReduced;
  return PageRouteBuilder<void>(
    opaque: true,
    fullscreenDialog: true,
    transitionDuration: reduce ? Duration.zero : fade,
    reverseTransitionDuration: reduce ? Duration.zero : fade,
    pageBuilder: (context, _, _) => page(context),
    transitionsBuilder: (_, anim, _, child) =>
        reduce ? child : FadeTransition(opacity: anim, child: child),
  );
}

/// One viewer for images, GIFs and video.
class MediaViewerView extends ConsumerStatefulWidget {
  final MediaItem item;
  final MediaContext? mediaContext;
  final MediaViewerActions actions;

  /// Opened from a video bubble, which took the window fullscreen on the way
  /// in. Leaving the fullscreen by any path then leaves the viewer too.
  final bool enterFullscreen;

  const MediaViewerView({
    super.key,
    required this.item,
    this.mediaContext,
    this.actions = MediaViewerActions.none,
    this.enterFullscreen = false,
  });

  @override
  ConsumerState<MediaViewerView> createState() => _MediaViewerViewState();
}

class _MediaViewerViewState extends ConsumerState<MediaViewerView>
    with TickerProviderStateMixin, FullscreenMediaChrome<MediaViewerView> {
  late List<MediaItem> _items;
  late final PageController _pages;
  final TransformationController _transform = TransformationController();
  final GlobalKey _reactAnchor = GlobalKey();

  int _index = 0;
  int _rotation = 0;
  Size _viewport = Size.zero;
  Size? _imageSize;
  double _actualScale = 1.0;
  double _maxScale = 8.0;
  double _minScale = 1.0;
  FilterQuality _quality = FilterQuality.high;

  late final AnimationController _zoomAnim;
  Animation<Matrix4>? _zoomTween;

  bool _controlsVisible = true;
  Timer? _hideTimer;

  /// Control groups held right now (a resting mouse on a desktop, a press
  /// anywhere): while any is, nothing hides the controls (#193).
  int _chromeHeld = 0;
  bool _infoOpen = false;
  bool _saving = false;
  bool _deleting = false;
  bool _dismissed = false;
  bool _loadingOlder = false;
  bool _loadingNewer = false;
  bool _endOlder = false;
  bool _endNewer = false;
  double _dragDy = 0;
  int? _dragPointer;
  Offset _dragStart = Offset.zero;
  VideoPlayerController? _video;

  /// The item [_video] plays. A page reports its player a frame after it
  /// becomes current, and the page left behind (walked past or deleted) may
  /// have disposed its own already, so the player counts only for its item.
  String? _videoFileId;

  VideoPlayerController? get _currentVideo =>
      _videoFileId == _current.fileId ? _video : null;
  late final DateTime _openedAt;

  MediaItem get _current => _items[_index];
  bool get _reduced => ReduceMotionController.instance.isReduced;
  bool get _walkable => widget.mediaContext != null && _items.length > 1;

  @override
  void initState() {
    super.initState();
    _openedAt = DateTime.now();
    _items = [widget.item];
    _pages = PageController();
    _zoomAnim = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 180),
    )..addListener(_onZoomTick);
    _transform.addListener(_onTransform);
    beginFullscreenMedia(widget.item.pixelSize);
    if (widget.enterFullscreen) unawaited(enterWindowFullscreen());
    // On HardwareKeyboard, not a Shortcuts binding: an opaque page route has no
    // barrier, and focus may sit on a control.
    HardwareKeyboard.instance.addHandler(_onKey);
    OverlayHosts.register(this, _dismiss);
    _scheduleHide();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      PerfSentinel.emit('[SENTINEL] media viewer open '
          '${DateTime.now().difference(_openedAt).inMilliseconds}ms');
      unawaited(_loadAround());
    });
  }

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_onKey);
    OverlayHosts.unregister(this);
    _hideTimer?.cancel();
    _zoomAnim.dispose();
    _transform.dispose();
    _pages.dispose();
    endFullscreenMedia();
    super.dispose();
  }

  // --- the conversation's media ------------------------------------------

  /// Fills the list in both directions around the item the viewer opened at.
  Future<void> _loadAround() async {
    final context = widget.mediaContext;
    final ts = widget.item.timestampMs;
    if (context == null || ts == null) return;
    _loadingOlder = true;
    _loadingNewer = true;
    try {
      final results = await Future.wait([
        MediaLibrary.page(
          contextType: context.contextType,
          contextId: context.contextId,
          beforeMs: ts + 1,
          limit: _kPageSize,
        ),
        MediaLibrary.page(
          contextType: context.contextType,
          contextId: context.contextId,
          afterMs: ts,
          limit: _kPageSize,
        ),
      ]);
      if (!mounted) return;
      // Both pages arrive newest first; the viewer reads left to right in time.
      final older = results[0].reversed.toList();
      final newer = results[1].reversed.toList();
      _endOlder = results[0].length < _kPageSize;
      _endNewer = results[1].length < _kPageSize;
      final merged = <MediaItem>[...older, ...newer];
      var at = merged.indexWhere((m) => m.fileId == widget.item.fileId);
      if (at == -1) {
        at = older.length;
        merged.insert(at, widget.item);
      } else {
        // Keep the item we were handed: it carries the live player. Its hash
        // only exists on the stored row.
        merged[at] = widget.item.withContentId(merged[at].contentId);
      }
      setState(() {
        _items = merged;
        _index = at;
      });
      _pages.jumpToPage(at);
      _precacheNeighbours();
    } catch (_) {
      // A conversation whose media cannot be listed still views this one item.
    } finally {
      _loadingOlder = false;
      _loadingNewer = false;
    }
  }

  Future<void> _loadMore({required bool older}) async {
    final context = widget.mediaContext;
    if (context == null) return;
    if (older ? (_loadingOlder || _endOlder) : (_loadingNewer || _endNewer)) {
      return;
    }
    final edge = older ? _items.first.timestampMs : _items.last.timestampMs;
    if (edge == null) return;
    if (older) {
      _loadingOlder = true;
    } else {
      _loadingNewer = true;
    }
    try {
      final rows = await MediaLibrary.page(
        contextType: context.contextType,
        contextId: context.contextId,
        beforeMs: older ? edge : null,
        afterMs: older ? null : edge,
        limit: _kPageSize,
      );
      if (!mounted) return;
      final known = {for (final m in _items) m.fileId};
      final fresh =
          rows.reversed.where((m) => !known.contains(m.fileId)).toList();
      if (older) {
        _endOlder = rows.length < _kPageSize;
      } else {
        _endNewer = rows.length < _kPageSize;
      }
      if (fresh.isEmpty) return;
      setState(() {
        if (older) {
          _items = [...fresh, ..._items];
          _index += fresh.length;
        } else {
          _items = [..._items, ...fresh];
        }
      });
      // Prepending moves every index, so the controller is put back on the
      // page the user is actually looking at.
      if (older) _pages.jumpToPage(_index);
    } catch (_) {
      // Leave the list as it is; the user can still walk what loaded.
    } finally {
      if (older) {
        _loadingOlder = false;
      } else {
        _loadingNewer = false;
      }
    }
  }

  void _precacheNeighbours() {
    if (!mounted) return;
    final started = DateTime.now();
    var count = 0;
    for (final offset in const [-1, 1]) {
      final i = _index + offset;
      if (i < 0 || i >= _items.length) continue;
      final item = _items[i];
      final path = item.diskPath;
      if (path == null || item.kind == MediaKind.video) continue;
      if (!File(path).existsSync()) continue;
      count++;
      unawaited(precacheImage(AtRestImageProvider(path), context)
          .catchError((Object _) {}));
    }
    if (count == 0) return;
    PerfSentinel.emit('[SENTINEL] media viewer preload n=$count '
        '${DateTime.now().difference(started).inMilliseconds}ms');
  }

  // --- zoom ---------------------------------------------------------------

  void _onTransform() {
    final quality = MediaZoomMath.filterQualityFor(
      currentScale: _transform.value.getMaxScaleOnAxis(),
      actualScale: _actualScale,
      crisp: mediaViewerCrispPixels,
    );
    // Only the BUCKET rebuilds the image; the readout listens to the
    // controller on its own.
    if (quality != _quality) setState(() => _quality = quality);
  }

  void _onGeometry(Size viewport, Size imageSize) {
    final fit = MediaZoomMath.fitSize(imageSize, viewport);
    // MediaQuery under UiScale already multiplies the display ratio by the
    // interface zoom, so passing both again would count it twice.
    final actual = MediaZoomMath.actualScale(
      imagePixelWidth: imageSize.width,
      fitLogicalWidth: fit.width,
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      uiScale: 1.0,
    );
    if (viewport == _viewport &&
        imageSize == _imageSize &&
        (actual - _actualScale).abs() < 0.0001) {
      return;
    }
    setState(() {
      _viewport = viewport;
      _imageSize = imageSize;
      _actualScale = actual;
      _maxScale = MediaZoomMath.maxScaleFor(actual);
      _minScale = MediaZoomMath.minScaleFor(actual);
    });
  }

  void _onZoomTick() {
    final tween = _zoomTween;
    if (tween == null) return;
    _transform.value = tween.value;
    if (_zoomAnim.isCompleted) _zoomTween = null;
  }

  /// The image's rectangle on screen right now, in viewport coordinates.
  Rect? _imageRect() {
    final image = _imageSize;
    if (image == null || _viewport.isEmpty) return null;
    final fit = MediaZoomMath.fitSize(image, _viewport);
    final rect = Rect.fromCenter(
      center: _viewport.center(Offset.zero),
      width: fit.width,
      height: fit.height,
    );
    return MatrixUtils.transformRect(_transform.value, rect);
  }

  /// Z scales with X and Y: `getMaxScaleOnAxis` takes the LARGEST of the
  /// three, so a Z left at 1 hides every zoom below fit from the readout.
  Matrix4 _matrixFor(double scale, Offset translation) => Matrix4.identity()
    ..setEntry(0, 0, scale)
    ..setEntry(1, 1, scale)
    ..setEntry(2, 2, scale)
    ..setEntry(0, 3, translation.dx)
    ..setEntry(1, 3, translation.dy);

  void _zoomTo(double target, {Offset? focal}) {
    if (_viewport.isEmpty) return;
    final scale = target.clamp(_minScale, _maxScale);
    final matrix = _transform.value;
    final current = matrix.getMaxScaleOnAxis();
    final anchor = focal ?? _viewport.center(Offset.zero);
    final translation = Offset(matrix.storage[12], matrix.storage[13]);
    // The scene point under the anchor must stay under it.
    final scene = (anchor - translation) / current;
    final wanted = anchor - scene * scale;
    final next = Offset(
      _boundedTranslation(wanted.dx, _viewport.width, scale),
      _boundedTranslation(wanted.dy, _viewport.height, scale),
    );
    final destination = _matrixFor(scale, next);
    if (_reduced) {
      _zoomTween = null;
      _zoomAnim.stop();
      _transform.value = destination;
      return;
    }
    _zoomTween = Matrix4Tween(begin: matrix, end: destination)
        .animate(CurvedAnimation(parent: _zoomAnim, curve: Curves.easeOut));
    _zoomAnim.forward(from: 0);
  }

  /// Keeps the content inside the viewport, and centres it once it is smaller
  /// than one: below fit the slack is positive, which is not a clamp range.
  double _boundedTranslation(double value, double extent, double scale) {
    final slack = extent - extent * scale;
    if (slack >= 0) return slack / 2;
    return value.clamp(slack, 0.0);
  }

  void _resetZoom() {
    _zoomTween = null;
    _zoomAnim.stop();
    _transform.value = Matrix4.identity();
  }

  void _nudgeZoom(double factor) =>
      _zoomTo(_transform.value.getMaxScaleOnAxis() * factor);

  void _onDoubleTapAt(Offset local) {
    final next = MediaZoomMath.nextDoubleTapScale(
      _transform.value.getMaxScaleOnAxis(),
      _actualScale,
      _maxScale,
    );
    _zoomTo(next, focal: local);
  }

  // --- navigation ---------------------------------------------------------

  void _go(int delta) {
    final next = _index + delta;
    if (next < 0 || next >= _items.length) return;
    _resetZoom();
    if (_reduced) {
      _pages.jumpToPage(next);
      return;
    }
    _pages.animateToPage(next,
        duration: const Duration(milliseconds: 220), curve: Curves.easeOut);
  }

  void _onPageChanged(int index) {
    // Leaving zoom swaps the page physics, and that rebuild re-reports the
    // page we are already on; acting on it would throw away the zoom that
    // caused it.
    if (index == _index) return;
    _showControls();
    setState(() {
      _index = index;
      _rotation = 0;
      _imageSize = null;
      _actualScale = 1.0;
      _maxScale = 8.0;
      _minScale = 1.0;
    });
    _resetZoom();
    updateFullscreenMediaSize(_current.pixelSize);
    _precacheNeighbours();
    if (index <= _kPrefetchMargin) unawaited(_loadMore(older: true));
    if (index >= _items.length - 1 - _kPrefetchMargin) {
      unawaited(_loadMore(older: false));
    }
  }

  // --- chrome -------------------------------------------------------------

  void _scheduleHide() {
    _hideTimer?.cancel();
    if (_reduced || _infoOpen || _chromeHeld > 0) return;
    _hideTimer = Timer(kMediaChromeHideDelay, () {
      if (mounted) setState(() => _controlsVisible = false);
    });
  }

  void _showControls() {
    if (!_controlsVisible) setState(() => _controlsVisible = true);
    _scheduleHide();
  }

  void _chromeHold(bool held) {
    _chromeHeld += held ? 1 : -1;
    if (_chromeHeld < 0) _chromeHeld = 0;
    if (held) {
      _showControls();
    } else {
      _scheduleHide();
    }
  }

  /// Wraps one control group so using it keeps the controls up: see
  /// [_ChromeHold].
  Widget _holdsChrome(Widget child) => _ChromeHold(
        hoverHolds: !isMobileMediaPlatform,
        onHold: _chromeHold,
        onUse: _showControls,
        child: child,
      );

  void _toggleControls() {
    setState(() => _controlsVisible = !_controlsVisible);
    if (_controlsVisible) _scheduleHide();
  }

  void _onTapAt(Offset local) {
    if (isMobileMediaPlatform) {
      _toggleControls();
      return;
    }
    // Clicking the black around the image is how a desktop viewer closes,
    // but only at fit: past it the black is somewhere to pan to.
    final rect = _imageRect();
    final atFit = _transform.value.getMaxScaleOnAxis() <= 1.001;
    if (atFit && rect != null && !rect.contains(local)) {
      _dismiss();
      return;
    }
    _showControls();
  }

  void _dismiss() {
    if (_dismissed || !mounted) return;
    _dismissed = true;
    if (enteredFullscreen) {
      unawaited(handWindowBackFirst().then((_) => _popSelf()));
      return;
    }
    _popSelf();
  }

  void _popSelf() {
    if (!mounted) return;
    final route = ModalRoute.of(context);
    if (route == null) return;
    // A plain pop takes the TOP route, which on app lock is the cover pushed
    // above this one.
    if (route.isCurrent) {
      Navigator.of(context).pop();
    } else {
      Navigator.of(context).removeRoute(route);
    }
  }

  // --- keyboard -----------------------------------------------------------

  bool _onKey(KeyEvent event) {
    final handled = _handleKey(event);
    // A shortcut is use, like a mouse move; Escape may have closed us.
    if (handled && mounted && !_dismissed) _showControls();
    return handled;
  }

  bool _handleKey(KeyEvent event) {
    if (event is! KeyDownEvent) return false;
    if (!mounted || ModalRoute.of(context)?.isCurrent != true) return false;
    if (ref.read(keybindCaptureActiveProvider)) return false;
    // A kept sticker preview over the viewer's reaction picker owns Escape.
    if (OverlayHosts.keysHeld) return false;
    final hk = HardwareKeyboard.instance;
    final key = event.logicalKey;

    if (key == LogicalKeyboardKey.escape) {
      // Walked into fullscreen from inside the viewer: the first Escape hands
      // the window back and stays, the second closes. A viewer opened from a
      // video bubble leaves both at once (Part A), and a fullscreen the user
      // was already in stays theirs.
      if (!widget.enterFullscreen &&
          enteredFullscreen &&
          ref.read(fullscreenProvider)) {
        unawaited(exitWindowFullscreen());
        return true;
      }
      _dismiss();
      return true;
    }
    if (key == LogicalKeyboardKey.arrowLeft) {
      _go(-1);
      return true;
    }
    if (key == LogicalKeyboardKey.arrowRight) {
      _go(1);
      return true;
    }
    // AltGr reports as Ctrl+Alt on Windows, so a held Alt is the user typing a
    // layout character, never this shortcut.
    if (hk.isControlPressed &&
        !hk.isAltPressed &&
        key == LogicalKeyboardKey.keyC) {
      unawaited(_copyImage());
      return true;
    }

    final binds =
        ref.read(appShortcutsProvider).valueOrNull ?? kAppShortcutDefaults;
    bool match(AppShortcut s) => binds[s]!.matchesEvent(event, hk);

    if (match(AppShortcut.mediaZoomIn)) {
      _nudgeZoom(1.25);
      return true;
    }
    if (match(AppShortcut.mediaZoomOut)) {
      _nudgeZoom(1 / 1.25);
      return true;
    }
    if (match(AppShortcut.mediaZoomFit)) {
      _zoomTo(1.0);
      return true;
    }
    if (match(AppShortcut.mediaActualSize)) {
      _zoomTo(_actualScale);
      return true;
    }
    if (match(AppShortcut.mediaRotate)) {
      _rotate();
      return true;
    }
    if (match(AppShortcut.mediaInfo)) {
      _toggleInfo();
      return true;
    }
    if (match(AppShortcut.mediaSaveAs)) {
      unawaited(_saveAs());
      return true;
    }

    final video = _currentVideo;
    if (video == null) return false;
    if (match(AppShortcut.mediaPlayPause)) {
      video.value.isPlaying ? video.pause() : video.play();
      return true;
    }
    if (match(AppShortcut.mediaMute)) {
      video.setVolume(video.value.volume == 0 ? 1 : 0);
      return true;
    }
    if (match(AppShortcut.mediaLoop)) {
      video.setLooping(!video.value.isLooping);
      return true;
    }
    return false;
  }

  // --- actions ------------------------------------------------------------

  void _rotate() {
    setState(() => _rotation = (_rotation + 1) % 4);
    _resetZoom();
  }

  void _toggleInfo() {
    if (isMobileMediaPlatform) {
      unawaited(_openPhoneDetails());
      return;
    }
    setState(() => _infoOpen = !_infoOpen);
    _showControls();
  }

  void _toggleCrisp() {
    setState(() => mediaViewerCrispPixels = !mediaViewerCrispPixels);
    _onTransform();
  }

  Future<void> _saveAs() async {
    final save = widget.actions.onSaveAs;
    if (save == null || _saving) return;
    setState(() => _saving = true);
    try {
      await save(_current.attachment);
    } catch (e) {
      if (mounted) {
        HollowToast.show(
            context,
            friendlyError(e, fallback: "Couldn't save the file. Try again."),
            type: HollowToastType.error);
      }
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  Future<void> _copyImage() async {
    final path = _current.diskPath;
    if (path == null || _current.kind == MediaKind.video) return;
    try {
      final ok = await copyImageToClipboard(path);
      if (!mounted) return;
      HollowToast.show(
        context,
        ok ? 'Image copied' : 'Could not copy this image',
        type: ok ? HollowToastType.success : HollowToastType.error,
      );
    } catch (_) {
      if (mounted) {
        HollowToast.show(context, 'Could not copy this image',
            type: HollowToastType.error);
      }
    }
  }

  void _reply() {
    final messageId = _current.messageId;
    final reply = widget.actions.onReply;
    if (messageId == null || reply == null) return;
    _dismiss();
    reply(messageId);
  }

  void _jumpToMessage() {
    final messageId = _current.messageId;
    final jump = widget.actions.onJumpTo;
    if (messageId == null || jump == null) return;
    _dismiss();
    jump(messageId);
  }

  void _react() {
    final messageId = _current.messageId;
    final react = widget.actions.onReact;
    if (messageId == null || react == null) return;
    void send(String emoji) {
      unawaited(react(messageId, emoji).catchError((Object _) {
        if (mounted) {
          HollowToast.show(context, 'Could not add the reaction',
              type: HollowToastType.error);
        }
      }));
    }

    _showControls();
    if (isMobileMediaPlatform) {
      // A sheet, as a message's own reactions on a phone: a popover anchored
      // to the top bar (or to More) covered the bar and left the safe area.
      unawaited(showHollowSheet<void>(
        context: context,
        scrollControlled: true,
        builder: (sheetContext) => Padding(
          padding: _sheetClearance(sheetContext),
          child: SafeArea(
            top: false,
            left: false,
            right: false,
            child: SizedBox(
              height: MediaQuery.sizeOf(sheetContext).height * 0.5,
              child: EmojiPickerBody(
                serverId: null,
                onSelect: (emoji) {
                  Navigator.pop(sheetContext);
                  send(emoji);
                },
              ),
            ),
          ),
        ),
      ));
      return;
    }
    final anchorContext = _reactAnchor.currentContext;
    showEmojiPicker(
      context: context,
      anchorPosition: anchorContext == null
          ? overlayPositionOf(context, Offset.zero)
          : overlayAnchorOf(anchorContext),
      onSelect: send,
    );
  }

  Future<void> _delete() async {
    final messageId = _current.messageId;
    final delete = widget.actions.onDelete;
    if (messageId == null || delete == null || _deleting) return;
    // None of the three panes confirm a delete of their own, so the viewer is
    // the only place this question gets asked.
    // The dialog runs the delete and stays open, loading, until it lands; a
    // failure shows inside it.
    final confirmed = await showHollowConfirm(
      context: context,
      title: 'Delete this message?',
      message:
          'The message and its file go away for everyone in this conversation.',
      confirmLabel: 'Delete',
      destructive: true,
      onConfirm: () async {
        if (mounted) setState(() => _deleting = true);
        try {
          await delete(messageId);
        } finally {
          if (mounted) setState(() => _deleting = false);
        }
      },
    );
    if (!confirmed || !mounted) return;
    if (_items.length <= 1) {
      _dismiss();
      return;
    }
    final removed = _index;
    setState(() {
      _items = [..._items]..removeAt(removed);
      _index = removed >= _items.length - 1 ? _items.length - 1 : removed;
    });
    _pages.jumpToPage(_index);
  }

  void _openOverflow(Offset globalPosition) {
    final specs = _actionSpecs(includeNavigation: false);
    showHollowMenu(
      context: context,
      anchor: overlayPositionOf(context, globalPosition),
      builder: (menuContext, menuRef) => [
        for (final spec in specs)
          HollowMenuItem(
            label: spec.label,
            icon: spec.icon,
            isDanger: spec.danger,
            enabled: spec.onTap != null,
            onTap: spec.onTap,
          ),
      ],
    );
  }

  // --- build --------------------------------------------------------------

  /// Every action of the current item, shared by the bars and the menu.
  List<MediaControlSpec> _actionSpecs({bool includeNavigation = true}) {
    final item = _current;
    final isImage = item.kind != MediaKind.video;
    final canCopy = isImage && canCopyImageToClipboard && item.diskPath != null;
    return [
      if (includeNavigation && isImage)
        MediaControlSpec(
          icon: LucideIcons.scanSearch,
          label: 'Actual size',
          onTap: () => _zoomTo(_actualScale),
        ),
      if (includeNavigation && isImage)
        MediaControlSpec(
          icon: LucideIcons.grid2x2,
          label: 'Crisp pixels',
          active: mediaViewerCrispPixels,
          onTap: _toggleCrisp,
        ),
      if (isImage)
        MediaControlSpec(
          icon: LucideIcons.rotateCw,
          label: 'Rotate',
          onTap: _rotate,
          secondary: true,
        ),
      MediaControlSpec(
        icon: LucideIcons.info,
        label: 'Details',
        active: _infoOpen,
        onTap: _toggleInfo,
      ),
      if (widget.actions.onSaveAs != null)
        MediaControlSpec(
          icon: LucideIcons.download,
          label: 'Save as',
          busy: _saving,
          onTap: _saveAs,
        ),
      if (canCopy)
        MediaControlSpec(
          icon: LucideIcons.copy,
          label: 'Copy image',
          onTap: () => unawaited(_copyImage()),
          secondary: true,
        ),
      if (widget.actions.onReply != null && item.messageId != null)
        MediaControlSpec(
          icon: LucideIcons.reply,
          label: 'Reply',
          onTap: _reply,
        ),
      if (widget.actions.onReact != null && item.messageId != null)
        MediaControlSpec(
          icon: LucideIcons.smilePlus,
          label: 'React',
          onTap: _react,
        ),
      if (item.isMine && widget.actions.onDelete != null)
        MediaControlSpec(
          icon: LucideIcons.trash2,
          label: 'Delete',
          danger: true,
          busy: _deleting,
          onTap: _delete,
          secondary: true,
        ),
    ];
  }

  @override
  Widget build(BuildContext context) {
    // Leaving the OS fullscreen leaves a viewer that entered it, so F11, the
    // control bar and the app lock all close it. A viewer opened in-window is
    // unaffected, which is what keeps F11 a window toggle for an image.
    if (widget.enterFullscreen) {
      ref.listen<bool>(fullscreenProvider, (previous, next) {
        if (previous == true && next == false) _dismiss();
      });
    } else {
      // Left by some other route (F11, the app lock): the window is the
      // user's again, so closing the viewer must not touch it.
      ref.listen<bool>(fullscreenProvider, (previous, next) {
        if (previous == true && next == false && enteredFullscreen) {
          unawaited(exitWindowFullscreen());
        }
      });
    }
    final isFullscreen = ref.watch(fullscreenProvider);
    final fade = _reduced ? 1.0 : (_controlsVisible ? 1.0 : 0.0);
    final specs = _actionSpecs();

    return Material( // design-ignore: route host, the Material ancestor the sliders need
      color: HollowColors.mediaBlack.withValues(
          alpha: 1.0 - (_dragDy.abs() / (_kDismissDrag * 3)).clamp(0.0, 0.6)),
      child: MouseRegion(
        onHover: (_) => _showControls(),
        child: Listener(
          onPointerDown: _onPointerDown,
          onPointerMove: _onPointerMove,
          onPointerUp: _onPointerUp,
          onPointerCancel: (_) => _endDrag(),
          // The desktop panel takes a column of its own, so it never covers
          // the controls or the strip; the mobile sheet sits over them.
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Expanded(
                child: Stack(
                  children: [
                    Positioned.fill(
                      child: Transform.translate(
                        offset: Offset(0, _dragDy),
                        child: _buildPages(isFullscreen),
                      ),
                    ),
                    _buildTopBar(specs, fade),
                    if (_walkable) ..._buildChevrons(fade),
                    _buildBottom(fade),
                  ],
                ),
              ),
              if (_infoOpen && !isMobileMediaPlatform)
                Padding(
                  // The window controls float over this column's top.
                  padding: EdgeInsets.only(top: windowChromeTop(ref)),
                  child: _buildInfo(),
                ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildPages(bool isFullscreen) {
    final zoomed = _transform.value.getMaxScaleOnAxis() > 1.001;
    return PageView.builder(
      controller: _pages,
      allowImplicitScrolling: true,
      physics: zoomed || _items.length <= 1
          ? const NeverScrollableScrollPhysics()
          : const PageScrollPhysics(),
      onPageChanged: _onPageChanged,
      itemCount: _items.length,
      itemBuilder: (context, i) {
        final item = _items[i];
        final isCurrent = i == _index;
        if (item.kind == MediaKind.video) {
          return MediaVideoPage(
            key: ValueKey('media-video-${item.fileId}'),
            item: item,
            isCurrent: isCurrent,
            isFullscreen: isFullscreen,
            onFullscreen: _videoFullscreenAction(),
            // On a phone a tap shows or hides the controls, as on an image,
            // and play is the transport's button; a desktop click plays.
            tapPlays: !isMobileMediaPlatform,
            onTap: isMobileMediaPlatform ? _toggleControls : _showControls,
            holdsChrome: _holdsChrome,
            onController: (controller) {
              // A page that let its player go says so even off screen: coming
              // back to the same item must not find the closed player here.
              if (controller == null && _videoFileId == item.fileId) {
                WidgetsBinding.instance.addPostFrameCallback((_) {
                  if (mounted && _videoFileId == item.fileId) {
                    setState(() {
                      _video = null;
                      _videoFileId = null;
                    });
                  }
                });
                return;
              }
              if (!isCurrent) return;
              if (_video == controller && _videoFileId == item.fileId) return;
              // Reported from the page's own build phase, so the rebuild this
              // needs waits for the frame to finish.
              WidgetsBinding.instance.addPostFrameCallback((_) {
                if (mounted &&
                    (_video != controller || _videoFileId != item.fileId)) {
                  setState(() {
                    _video = controller;
                    _videoFileId = item.fileId;
                  });
                }
              });
            },
          );
        }
        return MediaZoomView(
          key: ValueKey('media-image-${item.fileId}'),
          item: item,
          transform: _transform,
          quarterTurns: isCurrent ? _rotation : 0,
          minScale: _minScale,
          maxScale: _maxScale,
          filterQuality: _quality,
          isCurrent: isCurrent,
          onGeometry: isCurrent ? _onGeometry : null,
          onTapAt: _onTapAt,
          onDoubleTapAt: _onDoubleTapAt,
          onSecondaryTapAt: _openOverflow,
        );
      },
    );
  }

  /// What the player's own fullscreen button does: leave the way we came in.
  VoidCallback? _videoFullscreenAction() {
    if (isMobileMediaPlatform || !FullscreenNotifier.supported) return null;
    if (widget.enterFullscreen) return _dismiss;
    return _toggleWindowFullscreen;
  }

  void _toggleWindowFullscreen() {
    if (ref.read(fullscreenProvider)) {
      unawaited(exitWindowFullscreen());
    } else {
      unawaited(enterWindowFullscreen());
    }
  }

  /// The side inset every control keeps: the wider of the two, so a phone
  /// notch on either long edge leaves both margins even.
  static double _sideInset(EdgeInsets safe) => math.max(safe.left, safe.right);

  /// Where the top bar starts: below whatever covers the top (the floating
  /// window controls in the Dock layout, a phone's notch), the whole row moved
  /// down so its gaps stay even on every side; a tighter gap there, since the
  /// band above already reads as space.
  double _topBarTop() {
    final topInset =
        math.max(windowChromeTop(ref), MediaQuery.paddingOf(context).top);
    return topInset > 0 ? topInset + HollowSpacing.sm : HollowSpacing.lg;
  }

  /// A phone top bar's height: one touch control in a [MediaControlBar].
  static const double _phoneBarHeight =
      kMediaTouchTarget + HollowSpacing.xxs * 2 + 2;

  Widget _buildTopBar(List<MediaControlSpec> specs, double fade) {
    final mobile = isMobileMediaPlatform;
    final visible = fade > 0;
    final side = _sideInset(MediaQuery.paddingOf(context));
    final close = MediaControlButton(
      touch: mobile,
      spec: MediaControlSpec(
        icon: LucideIcons.x,
        label: 'Close',
        onTap: _dismiss,
      ),
    );
    return Positioned(
      top: _topBarTop(),
      left: side + HollowSpacing.lg,
      right: side + HollowSpacing.lg,
      child: AnimatedOpacity(
        opacity: fade,
        duration: const Duration(milliseconds: 200),
        child: IgnorePointer(
          ignoring: !visible,
          child: mobile
              ? LayoutBuilder(builder: (context, box) {
                  // The toolbar keeps room for More and the landscape toggle;
                  // past that the counter gives way first, never the toolbar.
                  const floor =
                      kMediaControlBarChrome + kMediaTouchControlSlot * 2;
                  return Row(
                    children: [
                      ConstrainedBox(
                        constraints: BoxConstraints(
                          maxWidth: math.max(0.0,
                              box.maxWidth - floor - HollowSpacing.sm),
                        ),
                        child: _holdsChrome(MediaControlBar(children: [
                          close,
                          Flexible(
                            child: MediaCounterLabel(
                                index: _index, total: _items.length),
                          ),
                        ])),
                      ),
                      const SizedBox(width: HollowSpacing.sm),
                      Expanded(
                        child: Align(
                          alignment: Alignment.centerRight,
                          child: LayoutBuilder(
                            builder: (context, box) =>
                                _holdsChrome(_phoneToolbar(box.maxWidth)),
                          ),
                        ),
                      ),
                    ],
                  );
                })
              : Row(
                  children: [
                    _holdsChrome(MediaControlBar(children: [
                      close,
                      MediaCounterLabel(index: _index, total: _items.length),
                    ])),
                    const Spacer(),
                    if (_current.kind != MediaKind.video) ...[
                      _holdsChrome(MediaControlBar(children: [
                        MediaZoomReadout(
                          transform: _transform,
                          actualScale: _actualScale,
                        ),
                      ])),
                      const SizedBox(width: HollowSpacing.sm),
                    ],
                    _holdsChrome(MediaControlBar(children: [
                      for (final spec in specs) _barButton(spec),
                    ])),
                  ],
                ),
        ),
      ),
    );
  }

  Widget _barButton(MediaControlSpec spec, {bool touch = false}) => Padding(
        key: spec.label == 'React' ? _reactAnchor : null,
        padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.xxs),
        child: MediaControlButton(spec: spec, touch: touch),
      );

  /// A phone's one toolbar, [width] wide at most: the item's actions, More
  /// for what did not fit or is rarely needed, and the landscape toggle last.
  /// One place on purpose: a second bar floated over the middle of the
  /// picture, and over a landscape video.
  Widget _phoneToolbar(double width) {
    final specs = _actionSpecs(includeNavigation: false);
    var inline = specs.where((s) => !s.secondary).toList();
    var tucked = specs.where((s) => s.secondary).toList();
    final slots =
        ((width - kMediaControlBarChrome) / kMediaTouchControlSlot).floor();
    // The landscape toggle always shows, and More whenever anything waits.
    if (inline.length > slots - 1 - (tucked.isEmpty ? 0 : 1)) {
      final keep = (slots - 2).clamp(0, inline.length);
      tucked = [...inline.sublist(keep), ...tucked];
      inline = inline.sublist(0, keep);
    }
    return MediaControlBar(children: [
      for (final spec in inline) _barButton(spec, touch: true),
      if (tucked.isNotEmpty)
        _barButton(
          MediaControlSpec(
            icon: LucideIcons.ellipsis,
            label: 'More actions',
            // An action behind More that is still running shows here.
            busy: tucked.any((s) => s.busy),
            onTap: () => _openPhoneMore(tucked),
          ),
          touch: true,
        ),
      // The label carries the state, as on the full-screen share's button.
      _barButton(
        MediaControlSpec(
          icon: LucideIcons.rotateCw,
          label: forcedLandscape ? 'Back to portrait' : 'Rotate to landscape',
          onTap: toggleForcedLandscape,
        ),
        touch: true,
      ),
    ]);
  }

  /// What a phone sheet's content keeps clear of on each side: the share of
  /// the side inset the centred sheet still overlaps. A full SafeArea would
  /// pad again a sheet the width cap already moved clear of the notch.
  EdgeInsets _sheetClearance(BuildContext sheetContext) {
    final width = MediaQuery.sizeOf(sheetContext).width;
    final edge = (width - math.min(width, kMediaSheetMaxWidth)) / 2;
    final side = math.max(
        0.0, _sideInset(MediaQuery.paddingOf(sheetContext)) - edge);
    return EdgeInsets.symmetric(horizontal: side);
  }

  /// The tallest a phone sheet may be: a tall sheet, ending below the top bar.
  double _sheetHeightFactor() {
    final height = MediaQuery.sizeOf(context).height;
    final below = _topBarTop() + _phoneBarHeight + HollowSpacing.sm;
    if (height <= below) return kSheetTallHeightFactor;
    return math.min(kSheetTallHeightFactor, (height - below) / height);
  }

  void _openPhoneMore(List<MediaControlSpec> specs) {
    _showControls();
    Widget row(BuildContext sheetContext, MediaControlSpec spec) {
      final hollow = HollowTheme.of(sheetContext);
      final onTap = spec.onTap;
      return HollowListRow(
        touch: true,
        title: spec.label,
        leading: Icon(spec.icon, size: 20, color: hollow.textSecondary),
        onTap: onTap == null || spec.busy
            ? null
            : () {
                Navigator.pop(sheetContext);
                onTap();
              },
      );
    }

    unawaited(showHollowSheet<void>(
      context: context,
      // Everything can spill here on a small phone, and a landscape phone is
      // short: the rows scroll under the top bar's floor.
      scrollControlled: true,
      maxHeightFactor: _sheetHeightFactor(),
      builder: (sheetContext) => Padding(
        padding: _sheetClearance(sheetContext),
        child: SafeArea(
          top: false,
          left: false,
          right: false,
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                for (final spec in specs.where((s) => !s.danger))
                  row(sheetContext, spec),
                // The destructive action stands apart, last, as in the other
                // phone action sheets.
                if (specs.any((s) => s.danger)) ...[
                  if (specs.any((s) => !s.danger)) const HollowDivider(),
                  for (final spec in specs.where((s) => s.danger))
                    row(sheetContext, spec),
                ],
                const SizedBox(height: HollowSpacing.sm),
              ],
            ),
          ),
        ),
      ),
    ));
  }

  /// Details on a phone: the one sheet idiom, with its handle and pull.
  Future<void> _openPhoneDetails() async {
    if (_infoOpen) return;
    final item = _current;
    setState(() => _infoOpen = true);
    await showHollowSheet<void>(
      context: context,
      scrollControlled: true,
      maxHeightFactor: _sheetHeightFactor(),
      builder: (sheetContext) => Padding(
        padding: _sheetClearance(sheetContext),
        child: MediaInfoPanel(
          item: item,
          isSidePanel: false,
          bottomInset: MediaQuery.paddingOf(sheetContext).bottom,
          onClose: () => Navigator.pop(sheetContext),
          onJumpToMessage: widget.actions.onJumpTo == null ||
                  item.messageId == null
              ? null
              : () {
                  Navigator.pop(sheetContext);
                  _jumpToMessage();
                },
        ),
      ),
    );
    if (!mounted) return;
    setState(() => _infoOpen = false);
    _showControls();
  }

  List<Widget> _buildChevrons(double fade) {
    Widget side({required bool forward}) {
      final onTap = forward
          ? (_index < _items.length - 1 ? () => _go(1) : null)
          : (_index > 0 ? () => _go(-1) : null);
      final chevron = MediaChevron(
          forward: forward, onTap: onTap, touch: isMobileMediaPlatform);
      final inset = _sideInset(MediaQuery.paddingOf(context));
      return Positioned(
          left: forward ? null : inset + HollowSpacing.md,
          right: forward ? inset + HollowSpacing.md : null,
          top: 0,
          bottom: 0,
          child: Center(
            child: AnimatedOpacity(
              opacity: fade,
              duration: const Duration(milliseconds: 200),
              child: IgnorePointer(
                ignoring: fade == 0,
                // An end with nowhere to go is an empty slot, which holds
                // nothing up.
                child: onTap == null ? chevron : _holdsChrome(chevron),
              ),
            ),
          ),
        );
    }

    return [side(forward: false), side(forward: true)];
  }

  Widget _buildBottom(double fade) {
    final video = _current.isVideo ? _currentVideo : null;
    final safe = MediaQuery.paddingOf(context);
    final side = _sideInset(safe);
    return Positioned(
      left: side,
      right: side,
      bottom: safe.bottom,
      child: AnimatedOpacity(
        opacity: fade,
        duration: const Duration(milliseconds: 200),
        child: IgnorePointer(
          ignoring: fade == 0,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (video != null)
                _holdsChrome(MediaVideoControls(
                  controller: video,
                  isFullscreen: ref.watch(fullscreenProvider),
                  onFullscreen: _videoFullscreenAction(),
                )),
              if (_walkable)
                _holdsChrome(MediaStrip(
                  items: _items,
                  index: _index,
                  onSelect: (i) => _go(i - _index),
                )),
            ],
          ),
        ),
      ),
    );
  }

  /// The desktop side panel; a phone opens [_openPhoneDetails] instead.
  Widget _buildInfo() => MediaInfoPanel(
        item: _current,
        onClose: _toggleInfo,
        onJumpToMessage: widget.actions.onJumpTo == null ||
                _current.messageId == null
            ? null
            : _jumpToMessage,
      );

  // --- swipe down to dismiss (mobile) -------------------------------------

  void _onPointerDown(PointerDownEvent event) {
    if (!isMobileMediaPlatform || _dragPointer != null) return;
    if (_transform.value.getMaxScaleOnAxis() > 1.001) return;
    _dragPointer = event.pointer;
    _dragStart = event.position;
  }

  void _onPointerMove(PointerMoveEvent event) {
    if (event.pointer != _dragPointer) return;
    final delta = event.position - _dragStart;
    // A horizontal intent belongs to the PageView, which owns the gesture
    // arena; this only follows a clearly downward finger.
    if (delta.dy <= 0 || delta.dy.abs() < delta.dx.abs()) return;
    setState(() => _dragDy = delta.dy);
  }

  void _onPointerUp(PointerUpEvent event) {
    if (event.pointer != _dragPointer) return;
    final travelled = _dragDy;
    _endDrag();
    if (travelled > _kDismissDrag) _dismiss();
  }

  void _endDrag() {
    _dragPointer = null;
    if (_dragDy != 0 && mounted) setState(() => _dragDy = 0);
  }
}

/// One control group's use, reported to the viewer.
///
/// A press holds the controls up until its pointer lifts, wherever the pointer
/// has wandered by then (a Listener still gets the up). A resting mouse holds
/// them on a desktop only: Android drops hover exits (a lifted S Pen, a DeX
/// mouse), so there hover is use, never a hold. Keyboard focus arriving is use.
/// A group removed while held never gets its exit from Flutter, so it releases
/// its own hold, or the count would keep the controls up for good.
class _ChromeHold extends StatefulWidget {
  final bool hoverHolds;
  final ValueChanged<bool> onHold;
  final VoidCallback onUse;
  final Widget child;

  const _ChromeHold({
    required this.hoverHolds,
    required this.onHold,
    required this.onUse,
    required this.child,
  });

  @override
  State<_ChromeHold> createState() => _ChromeHoldState();
}

class _ChromeHoldState extends State<_ChromeHold> {
  bool _hovered = false;
  final Set<int> _pressed = {};
  bool _held = false;

  void _update() {
    final held = _hovered || _pressed.isNotEmpty;
    if (held == _held) return;
    _held = held;
    widget.onHold(held);
  }

  void _hover(bool inside) {
    if (!widget.hoverHolds) {
      if (inside) widget.onUse();
      return;
    }
    _hovered = inside;
    _update();
  }

  void _release(int pointer) {
    _pressed.remove(pointer);
    _update();
  }

  @override
  void dispose() {
    if (_held) {
      _held = false;
      widget.onHold(false);
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Focus(
        canRequestFocus: false,
        skipTraversal: true,
        onFocusChange: (focused) {
          if (focused) widget.onUse();
        },
        child: MouseRegion(
          onEnter: (_) => _hover(true),
          onExit: (_) => _hover(false),
          child: Listener(
            onPointerDown: (e) {
              _pressed.add(e.pointer);
              _update();
            },
            onPointerUp: (e) => _release(e.pointer),
            onPointerCancel: (e) => _release(e.pointer),
            child: widget.child,
          ),
        ),
      );
}
