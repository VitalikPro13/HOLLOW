import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/call/call_person_tile.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/call/call_theme.dart';
import 'package:hollow/src/ui/call/no_turn_notice.dart';
import 'package:hollow/src/ui/call/share_tile.dart';
import 'package:hollow/src/ui/components/edge_scroll_row.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/overlay_hosts.dart';
import 'package:hollow/src/ui/components/ime_keys.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Turns one kind of call into what the stage draws. Watched from whichever
/// widget builds the stage, so the fullscreen route and the pane share it.
abstract class CallStageSource {
  const CallStageSource();

  /// Null once the call is gone.
  CallStageData? watchData(BuildContext context, WidgetRef ref);

  /// Whether people who are not friends can be here (rooms, meetings), whom a
  /// relay without TURN can leave unconnected. A DM call only reaches friends.
  bool get seatsNonFriends => false;

  /// What [CallBarModel.followWatched] reads: empty once the call is gone.
  List<CallShare> watchWatchedShares(BuildContext context, WidgetRef ref) =>
      watchData(context, ref)?.watchedShares ?? const [];

  CallBarModel? watchBar(
    BuildContext context,
    WidgetRef ref,
    CallStageData data, {
    required bool fullscreen,
    required VoidCallback? onFullscreen,
  });
}

/// The people strip above a focused source is collapsed. Session-sticky.
final callStripCollapsedProvider = StateProvider<bool>((_) => false);

/// The Layout control's offer for [data]: back to everyone while something is
/// centred, else the screen when there is one to centre on.
CallLayoutAction? stageLayoutAction(CallStageData data) {
  if (data.layoutFocus != null) return CallLayoutAction.showEveryone;
  if (data.focus != null || data.liveShares.isNotEmpty) {
    return CallLayoutAction.focusScreen;
  }
  return null;
}

void applyStageLayout(CallStageData data, CallLayoutAction action) {
  switch (action) {
    case CallLayoutAction.showEveryone:
      data.onGrid(true);
    case CallLayoutAction.focusScreen:
      if (data.focus != null) {
        data.onGrid(false);
      } else if (data.liveShares.isNotEmpty) {
        data.onFocus(data.liveShares.first.source);
      }
    case CallLayoutAction.backToChat:
      break;
  }
}

/// The call stage (D1): everyone as tiles, or one focused source with the
/// people strip ON TOP of it, and the bar floating at the bottom. Focus moves
/// only on a click (D7).
class CallStage extends ConsumerStatefulWidget {
  final CallStageSource source;

  /// Drawn inside [CallFullscreenRoute]: the focused source fills the window,
  /// the strip and bar float over it and fade when idle.
  final bool fullscreen;

  const CallStage({
    super.key,
    required this.source,
    this.fullscreen = false,
  });

  @override
  ConsumerState<CallStage> createState() => _CallStageState();
}

class _CallStageState extends ConsumerState<CallStage> {
  bool _chromeVisible = true;
  Timer? _hideTimer;
  int _pinned = 0;
  bool _closing = false;

  bool _watching = false;
  Timer? _barHold;

  bool get _reduced => ReduceMotionController.instance.isReduced;

  @override
  void initState() {
    super.initState();
    if (widget.fullscreen) {
      HardwareKeyboard.instance.addHandler(_onKey);
      _scheduleHide();
    }
  }

  @override
  void dispose() {
    if (widget.fullscreen) HardwareKeyboard.instance.removeHandler(_onKey);
    _hideTimer?.cancel();
    _barHold?.cancel();
    super.dispose();
  }

  // --- fullscreen chrome ------------------------------------------------------

  void _scheduleHide() {
    _hideTimer?.cancel();
    if (!widget.fullscreen || _reduced || _pinned > 0) return;
    _hideTimer = Timer(const Duration(seconds: 2), () {
      if (mounted && _pinned == 0) setState(() => _chromeVisible = false);
    });
  }

  void _showChrome() {
    if (!widget.fullscreen) return;
    if (!_chromeVisible) setState(() => _chromeVisible = true);
    _scheduleHide();
  }

  void _pin(bool on) {
    _pinned = (_pinned + (on ? 1 : -1)).clamp(0, 99);
    if (on) {
      _hideTimer?.cancel();
      if (!_chromeVisible) setState(() => _chromeVisible = true);
    } else {
      _scheduleHide();
    }
  }

  bool _onKey(KeyEvent event) {
    if (event is! KeyDownEvent) return false;
    if (!mounted || ModalRoute.of(context)?.isCurrent != true) return false;
    if (ref.read(keybindCaptureActiveProvider)) return false;
    // A raw host that owns the keyboard (a kept preview) takes Escape first.
    if (OverlayHosts.keysHeld) return false;
    if (event.logicalKey == LogicalKeyboardKey.escape &&
        !keyBelongsToFocusedIme(event)) {
      _close();
      return true;
    }
    _showChrome();
    return false;
  }

  void _close() {
    if (_closing || !mounted) return;
    _closing = true;
    final host = widget.fullscreen
        ? context.findAncestorStateOfType<_CallFullscreenRouteState>()
        : null;
    if (host != null) {
      unawaited(host.leave());
      return;
    }
    final route = ModalRoute.of(context);
    if (route == null) return;
    if (route.isCurrent) {
      Navigator.of(context).pop();
    } else {
      Navigator.of(context).removeRoute(route);
    }
  }

  void _toggleFullscreen() {
    if (widget.fullscreen) {
      _close();
    } else {
      openCallFullscreen(context, widget.source);
    }
  }

  /// Holds the bar's presses once nothing is watched any more: its buttons
  /// leave and the centred bar slides, so the second press of a double press
  /// on Stop watching would open the share picker.
  void _holdBar(bool watching) {
    if (_watching && !watching) {
      _barHold?.cancel();
      _barHold = Timer(const Duration(milliseconds: 300), () {});
    }
    _watching = watching;
  }

  Widget _bar(CallBarModel bar) => CallStageBar(
        model: bar,
        pressesHeld: () => _barHold?.isActive ?? false,
        onMenu: widget.fullscreen ? _pin : null,
      );

  // --- build --------------------------------------------------------------------

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final data = widget.source.watchData(context, ref);
    if (data == null) {
      if (widget.fullscreen) {
        WidgetsBinding.instance.addPostFrameCallback((_) => _close());
      }
      return const SizedBox.shrink();
    }
    _holdBar(data.watchedShares.isNotEmpty);
    // A full screen of our own share films the screen showing it.
    final ownShareFocused = _ownShareFocused(data);
    if (widget.fullscreen && ownShareFocused) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _close());
      return const ColoredBox(color: HollowColors.mediaBlack);
    }
    final bar = widget.source.watchBar(
      context,
      ref,
      data,
      fullscreen: widget.fullscreen,
      onFullscreen: ownShareFocused ? null : _toggleFullscreen,
    );
    return widget.fullscreen
        ? _fullscreenStage(hollow, data, bar)
        : _paneStage(hollow, data, bar);
  }

  Widget _paneStage(HollowTheme hollow, CallStageData data, CallBarModel? bar) {
    final focus = data.layoutFocus;
    return ColoredBox(
      color: hollow.background,
      child: Stack(
        children: [
          Positioned.fill(
            child: Padding(
              padding: EdgeInsets.fromLTRB(
                HollowSpacing.lg,
                HollowSpacing.lg,
                HollowSpacing.lg,
                bar == null ? HollowSpacing.lg : CallMetrics.barReserve,
              ),
              child: Column(
                children: [
                  if (widget.source.seatsNonFriends)
                    NoTurnNotice(
                      people: data.people,
                      center: true,
                      padding: const EdgeInsets.only(bottom: HollowSpacing.md),
                    ),
                  Expanded(
                    child: focus == null
                        ? StageGrid(tiles: _gridTiles(data))
                        : _focusLayout(hollow, data, focus),
                  ),
                ],
              ),
            ),
          ),
          if (bar != null)
            Positioned(
              left: HollowSpacing.lg,
              right: HollowSpacing.lg,
              bottom: HollowSpacing.lg,
              child: Center(
                child: FittedBox(
                  fit: BoxFit.scaleDown,
                  child: _bar(bar),
                ),
              ),
            ),
        ],
      ),
    );
  }

  Widget _fullscreenStage(
      HollowTheme hollow, CallStageData data, CallBarModel? bar) {
    final focus = data.layoutFocus;
    final visible = _chromeVisible || _reduced;
    Widget fade(Widget child) => MouseRegion(
          onEnter: (_) => _pin(true),
          onExit: (_) => _pin(false),
          child: Focus(
            canRequestFocus: false,
            skipTraversal: true,
            onFocusChange: _pin,
            child: AnimatedOpacity(
              opacity: visible ? 1 : 0,
              duration: visible ? HollowDurations.fast : HollowDurations.normal,
              child: IgnorePointer(ignoring: !visible, child: child),
            ),
          ),
        );

    final Widget main;
    if (focus == null) {
      main = Padding(
        padding: const EdgeInsets.all(HollowSpacing.xl),
        child: StageGrid(tiles: _gridTiles(data)),
      );
    } else {
      main = _focusedTile(data, focus, fullscreen: true, chrome: visible);
    }

    final strip = focus == null ? const <Widget>[] : _stripTiles(data, focus);
    // The pane's Hide the people holds here too, for the whole session (#194).
    final collapsed = ref.watch(callStripCollapsedProvider);
    const stripHeight =
        CallMetrics.stripTileHeight + CallMetrics.ringOutset * 2;
    return ColoredBox(
      color: HollowColors.mediaBlack,
      child: MouseRegion(
        onHover: (_) => _showChrome(),
        child: Stack(
            children: [
              // Raw pointer downs, not a double-tap recognizer: one in the
              // arena would hold every single click on the bar for 300 ms.
              Positioned.fill(
                child: DoubleClickListener(onDoubleClick: _close, child: main),
              ),
              // On the focused tile's own inset (its title and Stop watching
              // row), so the toggle lines up under Stop watching.
              if (strip.isNotEmpty && !collapsed)
                Positioned(
                  left: ShareTile.chromeInset,
                  right: ShareTile.chromeInset,
                  top: HollowSpacing.lg,
                  child: fade(SizedBox(
                    height: stripHeight,
                    child: Row(
                      children: [
                        Expanded(
                          child: EdgeScrollRow(
                            center: true,
                            semanticLabel: 'people',
                            fadeColor: HollowColors.mediaBlack,
                            padding:
                                const EdgeInsets.all(CallMetrics.ringOutset),
                            children: _spaced(strip),
                          ),
                        ),
                        const SizedBox(width: HollowSpacing.xs),
                        _stripToggle(collapsed: false, onMedia: true),
                      ],
                    ),
                  )),
                )
              else if (strip.isNotEmpty)
                // Only the toggle, on the spot it holds beside the strip.
                Positioned(
                  right: ShareTile.chromeInset,
                  top: HollowSpacing.lg,
                  child: fade(SizedBox(
                    height: stripHeight,
                    child: Center(
                      child: _stripToggle(collapsed: true, onMedia: true),
                    ),
                  )),
                ),
              if (bar != null)
                Positioned(
                  left: HollowSpacing.xl,
                  right: HollowSpacing.xl,
                  bottom: HollowSpacing.lg,
                  child: fade(Center(
                    child: FittedBox(
                      fit: BoxFit.scaleDown,
                      child: _bar(bar),
                    ),
                  )),
                ),
            ],
          ),
      ),
    );
  }

  // --- layouts ------------------------------------------------------------------

  bool _ownShareFocused(CallStageData data) {
    final focus = data.layoutFocus;
    return focus != null && (data.shareFor(focus)?.isMine ?? false);
  }

  /// Clicking a share focuses it. Focus on our own share closes the full
  /// screen (see build), so from there a click shows it in the window (#194).
  VoidCallback _focusTap(CallStageData data, CallShare share) =>
      () => data.onFocus(share.source);

  /// Our own share inside the full screen draws its placeholder: a live
  /// preview there films the full screen showing it.
  CallShare _withoutPreview(CallShare share) => CallShare(
        owner: share.owner,
        master: share.master,
        isMine: share.isMine,
        name: share.name,
        watched: share.watched,
        quality: share.quality,
        watchers: share.watchers,
        firstWatcherName: share.firstWatcherName,
        route: share.route,
      );

  /// Offers first, then live shares, then people, you first.
  List<Widget> _gridTiles(CallStageData data) => [
        for (final s in data.shares)
          if (s.isOffer)
            _shareTile(data, s, CallTileSize.large, onTap: _focusTap(data, s)),
        for (final s in data.shares)
          if (!s.isOffer)
            _shareTile(data, s, CallTileSize.large, onTap: _focusTap(data, s)),
        for (final p in data.people) _personTile(data, p, CallTileSize.large),
      ];

  Widget _shareTile(CallStageData data, CallShare share, CallTileSize size,
      {required VoidCallback? onTap, bool chrome = true}) {
    return ShareTile(
      key: ValueKey('share:${share.owner}'),
      share: widget.fullscreen && share.isMine ? _withoutPreview(share) : share,
      size: size,
      chromeVisible: chrome,
      onTap: onTap,
      tapHint: widget.fullscreen && share.isMine
          ? 'Leaves full screen to show it'
          : null,
      onWatch: () => data.onWatch(share.owner),
      onStopWatching: () => data.onStopWatching(share.owner),
      onRetryWatch: data.onRetryWatch == null
          ? null
          : () => data.onRetryWatch!(share.owner),
      onStopSharing: data.onStopSharing,
    );
  }

  Widget _personTile(CallStageData data, CallPerson person, CallTileSize size) {
    return CallPersonTile(
      key: ValueKey('person:${person.id}'),
      person: person,
      size: size,
      onTap: person.cameraOn ? () => data.onFocus(person.cameraSource) : null,
    );
  }

  /// The strip: the shares not focused, then everyone but a focused camera's
  /// owner.
  List<Widget> _stripTiles(CallStageData data, CallSourceId focus) {
    Widget sized(Widget child) => SizedBox(
          width: CallMetrics.stripTileWidth,
          height: CallMetrics.stripTileHeight,
          child: child,
        );
    return [
      for (final s in data.shares)
        if (s.source != focus)
          sized(_shareTile(data, s, CallTileSize.strip,
              onTap: _focusTap(data, s))),
      for (final p in data.people)
        if (!(focus.kind == CallSourceKind.camera && focus.owner == p.id))
          sized(_personTile(data, p, CallTileSize.strip)),
    ];
  }

  List<Widget> _spaced(List<Widget> tiles) => [
        for (var i = 0; i < tiles.length; i++) ...[
          if (i > 0) const SizedBox(width: HollowSpacing.sm),
          tiles[i],
        ],
      ];

  Widget _focusedTile(CallStageData data, CallSourceId focus,
      {required bool fullscreen, bool chrome = true}) {
    final share = data.shareFor(focus);
    if (share != null) {
      return _shareTile(
        data,
        share,
        CallTileSize.large,
        chrome: chrome,
        onTap: fullscreen
            ? _showChrome
            : (share.isMine ? null : _toggleFullscreen),
      );
    }
    final person = data.cameraFor(focus);
    if (person == null) return const SizedBox.shrink();
    return CallPersonTile(
      key: ValueKey('focus:${person.id}'),
      person: person,
      size: CallTileSize.large,
      onTap: fullscreen ? _showChrome : null,
      onDoubleTap: fullscreen ? null : _toggleFullscreen,
    );
  }

  /// Hide or Show the people, by what the strip is now. [onMedia] over the
  /// full screen's video.
  Widget _stripToggle({required bool collapsed, bool onMedia = false}) =>
      HollowIconButton(
        icon: collapsed ? LucideIcons.chevronDown : LucideIcons.chevronUp,
        label: collapsed ? 'Show the people' : 'Hide the people',
        onMedia: onMedia,
        onPressed: () =>
            ref.read(callStripCollapsedProvider.notifier).state = !collapsed,
      );

  Widget _focusLayout(
      HollowTheme hollow, CallStageData data, CallSourceId focus) {
    final collapsed = ref.watch(callStripCollapsedProvider);
    final strip = _stripTiles(data, focus);
    return Column(
      children: [
        if (strip.isNotEmpty && !collapsed)
          SizedBox(
            height: CallMetrics.stripTileHeight + CallMetrics.ringOutset * 2,
            child: Row(
              children: [
                Expanded(
                  child: EdgeScrollRow(
                    center: true,
                    semanticLabel: 'people',
                    fadeColor: hollow.background,
                    padding: const EdgeInsets.all(CallMetrics.ringOutset),
                    children: _spaced(strip),
                  ),
                ),
                const SizedBox(width: HollowSpacing.xs),
                _stripToggle(collapsed: false),
              ],
            ),
          )
        else if (strip.isNotEmpty)
          // The toggle keeps the right end in both states, so it is never
          // hunted for.
          Row(
            children: [
              Expanded(child: _SpeakingLine(people: data.people)),
              const SizedBox(width: HollowSpacing.xs),
              _stripToggle(collapsed: true),
            ],
          ),
        if (strip.isNotEmpty) const SizedBox(height: HollowSpacing.md),
        Expanded(
          child: LayoutBuilder(builder: (context, box) {
            var w = box.maxWidth;
            var h = w * 9 / 16;
            if (h > box.maxHeight) {
              h = box.maxHeight;
              w = h * 16 / 9;
            }
            return Center(
              child: SizedBox(
                width: w,
                height: h,
                child: _focusedTile(data, focus, fullscreen: false),
              ),
            );
          }),
        ),
      ],
    );
  }
}

/// Everyone as 16:9 tiles, as large as fit, the group centred; past four rows
/// it scrolls. [footer] sits under the group (Join voice on a room you are not
/// in).
class StageGrid extends StatelessWidget {
  final List<Widget> tiles;
  final Widget? footer;

  const StageGrid({super.key, required this.tiles, this.footer});

  static const double gap = HollowSpacing.lg;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(builder: (context, box) {
      final n = tiles.length;
      if (n == 0) return Center(child: footer ?? const SizedBox.shrink());
      final cols = stageGridColumns(n);
      final rows = (n / cols).ceil();
      final footerRoom =
          footer == null ? 0.0 : HollowSpacing.xl + HollowSpacing.xxl;
      final width = box.maxWidth - CallMetrics.ringOutset * 2;
      final height = box.maxHeight - CallMetrics.ringOutset * 2 - footerRoom;
      var tileW = (width - gap * (cols - 1)) / cols;
      var tileH = tileW * 9 / 16;
      final scrolls = rows > 4;
      if (!scrolls) {
        final maxH = (height - gap * (rows - 1)) / rows;
        if (tileH > maxH) {
          tileH = maxH;
          tileW = tileH * 16 / 9;
        }
      }
      if (tileW <= 0 || tileH <= 0) return const SizedBox.shrink();

      final rowWidgets = <Widget>[];
      for (var r = 0; r < rows; r++) {
        final start = r * cols;
        final end = (start + cols).clamp(0, n);
        if (r > 0) rowWidgets.add(const SizedBox(height: gap));
        rowWidgets.add(Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            for (var i = start; i < end; i++) ...[
              if (i > start) const SizedBox(width: gap),
              SizedBox(width: tileW, height: tileH, child: tiles[i]),
            ],
          ],
        ));
      }
      if (footer != null) {
        rowWidgets
          ..add(const SizedBox(height: HollowSpacing.xl))
          ..add(footer!);
      }
      final group = Padding(
        padding: const EdgeInsets.all(CallMetrics.ringOutset),
        child: Column(mainAxisSize: MainAxisSize.min, children: rowWidgets),
      );
      if (!scrolls) return Center(child: group);
      return SingleChildScrollView(child: Center(child: group));
    });
  }
}

/// With the strip collapsed, who is talking still shows: "Mira is speaking".
class _SpeakingLine extends ConsumerWidget {
  final List<CallPerson> people;
  const _SpeakingLine({required this.people});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final talking = [
      for (final p in people)
        if (ref.watch(p.speaking) && !p.muted) p
    ];
    if (talking.isEmpty) return const SizedBox.shrink();
    final first = talking.first;
    final verb = talking.length > 1
        ? ' and others are speaking'
        : (first.isSelf ? ' are speaking' : ' is speaking');
    return NameLine(
      name: first.name,
      paint: callNamePaint(hollow,
          isSelf: first.isSelf,
          master: first.master,
          field: ref.watch(shownNameColorProvider(first.master))),
      rest: verb,
      style: HollowTypography.label.copyWith(color: hollow.textSecondary),
    );
  }
}

/// Opens [source]'s stage fullscreen (D11): the window goes fullscreen through
/// [fullscreenProvider] and comes back exactly as it was found.
///
/// The stage has no transition either way and goes up at the window's resize
/// (when the provider flips), so the first frame at the monitor's size is the
/// stage and every earlier one the shell (#170). A fade, or a stage pushed
/// before the window grew, drew in-between frames on the way in and out.
Future<void> openCallFullscreen(
    BuildContext context, CallStageSource source) async {
  if (_openingCallFullscreen) return;
  final navigator = Navigator.of(context, rootNavigator: true);
  final container = ProviderScope.containerOf(context, listen: false);
  bool locked() => container.read(appLockedProvider);
  if (locked()) return;
  Future<void>? shown;
  void show({required bool enteredWindow}) {
    // Nothing goes above the lock cover. A lock that lands while the window
    // grows leaves the stage unshown, and the notifier's own lock listener
    // hands the window back.
    if (shown != null || locked()) return;
    shown = navigator.push(PageRouteBuilder<void>(
      opaque: true,
      fullscreenDialog: true,
      transitionDuration: Duration.zero,
      reverseTransitionDuration: Duration.zero,
      pageBuilder: (_, _, _) =>
          CallFullscreenRoute(source: source, enteredWindow: enteredWindow),
    ));
  }

  // Already fullscreen (F11) or no window to fill: the stage just covers it.
  if (container.read(fullscreenProvider) || !FullscreenNotifier.supported) {
    show(enteredWindow: false);
    return shown;
  }
  _openingCallFullscreen = true;
  final sub = container.listen<bool>(fullscreenProvider, (_, next) {
    if (next) show(enteredWindow: true);
  });
  try {
    final entered = await container.read(fullscreenProvider.notifier).enter();
    show(enteredWindow: entered);
  } finally {
    sub.close();
    _openingCallFullscreen = false;
  }
  return shown;
}

/// One open at a time: a second click while the window is still growing
/// would stack a second stage.
bool _openingCallFullscreen = false;

/// The fullscreen stage's route: holds the window fullscreen while it is up.
class CallFullscreenRoute extends ConsumerStatefulWidget {
  final CallStageSource source;

  /// The window went fullscreen for this stage, so leaving it hands the
  /// window back.
  final bool enteredWindow;

  const CallFullscreenRoute({
    super.key,
    required this.source,
    this.enteredWindow = false,
  });

  @override
  ConsumerState<CallFullscreenRoute> createState() =>
      _CallFullscreenRouteState();
}

class _CallFullscreenRouteState extends ConsumerState<CallFullscreenRoute>
    with FullscreenMediaChrome<CallFullscreenRoute> {
  @override
  void initState() {
    super.initState();
    beginFullscreenMedia(null);
    if (widget.enteredWindow) adoptWindowFullscreen();
    OverlayHosts.register(this, () => unawaited(leave()));
    // Pushed under a lock some other way (the lock's dismissAll ran before
    // this stage registered), or the window fell back before the stage built
    // its listener: it leaves on its own.
    if (ref.read(appLockedProvider) ||
        (widget.enteredWindow && !ref.read(fullscreenProvider))) {
      WidgetsBinding.instance.addPostFrameCallback((_) => unawaited(leave()));
    }
  }

  @override
  void dispose() {
    OverlayHosts.unregister(this);
    endFullscreenMedia();
    super.dispose();
  }

  bool _dismissed = false;

  void _dismiss() {
    if (_dismissed || !mounted) return;
    final route = ModalRoute.of(context);
    if (route == null) return;
    _dismissed = true;
    if (route.isCurrent) {
      Navigator.of(context).pop();
    } else {
      Navigator.of(context).removeRoute(route);
    }
  }

  bool _leaving = false;

  /// Closes the stage the way it opened: the window gives up the monitor and
  /// the stage leaves in the frame drawn at the window's own size (the
  /// provider flip below), else once the window has answered (#170).
  Future<void> leave() async {
    if (_leaving) return;
    _leaving = true;
    if (enteredFullscreen) await exitWindowFullscreen();
    _dismiss();
  }

  @override
  Widget build(BuildContext context) {
    // Leaving the window's fullscreen some other way (the OS, F11) leaves
    // this surface too, so nothing is left filling a boxed window.
    ref.listen<bool>(fullscreenProvider, (prev, next) {
      if (prev == true && !next && (enteredFullscreen || _leaving)) {
        _dismiss();
      }
    });
    // Never call content while locked, even for the frame before it leaves.
    if (ref.watch(appLockedProvider)) {
      return const ColoredBox(color: HollowColors.mediaBlack);
    }
    return CallStage(source: widget.source, fullscreen: true);
  }
}
