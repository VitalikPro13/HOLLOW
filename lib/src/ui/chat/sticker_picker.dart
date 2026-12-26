import 'dart:async';
import 'dart:io' show Platform;
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'package:hollow/src/core/build_variant.dart';
import '../../core/friendly_error.dart';
import '../../core/providers/gif_provider.dart';
import '../../core/providers/member_panel_provider.dart';
import '../../core/providers/server_provider.dart';
import '../../core/providers/sticker_provider.dart';
import '../../core/services/gif_thumb_cache.dart';
import '../../rust/api/gifs.dart' as gifs_api;
import '../../rust/api/stickers.dart' as stickers_api;
import '../../theme/hollow_colors.dart';
import '../../theme/hollow_shadows.dart';
import '../../theme/hollow_spacing.dart';
import '../../theme/hollow_theme.dart';
import '../../theme/hollow_typography.dart';
import '../components/animated_gif_image.dart';
import '../components/edge_scroll_row.dart';
import '../components/hollow_button.dart';
import '../components/hollow_chip.dart';
import '../components/hollow_pressable.dart';
import '../components/hollow_text_field.dart';
import '../components/hollow_toast.dart';
import '../components/popup_animator.dart';
import 'emote_image.dart';
import 'expression_preview.dart';
import 'gif_picker.dart' show GifMenuItem, showGifMenu;
import 'expression_manage.dart';
import 'picker_footer.dart';
import 'sticker_pack_actions.dart';
import '../components/hollow_icon_button.dart';
import '../components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/overlay_hosts.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/core/services/picked_copies.dart';

/// Picks a file, makes it a sticker and keeps it in [pack]. The upload outlives
/// the surface that started it (the picker closes mid-convert): the provider
/// container is taken once, up front, and only the toasts wait for a mounted
/// context. True when it landed.
Future<bool> uploadStickerTo(BuildContext context, String pack) async {
  final container = ProviderScope.containerOf(context, listen: false);
  final processed = await pickAndProcessSticker(context);
  if (processed == null) return false;
  try {
    await stickers_api.addPersonalSticker(
      pack: pack,
      hash: processed.hash,
      name: '',
      animated: processed.animated,
      w: processed.w,
      h: processed.h,
      source: 'upload',
    );
    return true;
  } catch (e) {
    if (context.mounted) {
      HollowToast.show(context,
          friendlyError(e, fallback: "Couldn't add the sticker. Try again."),
          type: HollowToastType.error);
    }
    return false;
  } finally {
    container.invalidate(personalStickersProvider);
  }
}

/// Picks an image file and processes it at STICKER bounds (≤512px, ≤512 KB,
/// alpha and animation preserved). Null on cancel, a toast on failure.
///
/// The file goes to Rust by PATH, so an oversized one is refused before it is
/// read and Dart never holds its bytes. No name prompt, unlike
/// `pickAndNameEmote`: a sticker is only ever picked visually.
Future<stickers_api.ProcessedSticker?> pickAndProcessSticker(
    BuildContext context) async {
  String? path;
  try {
    final result = await PickedCopies.pickFiles(
      type: FileType.custom,
      allowedExtensions: const ['png', 'jpg', 'jpeg', 'webp', 'gif'],
      dialogTitle: 'Upload a sticker',
    );
    path = result?.files.firstOrNull?.path;
  } catch (_) {
    if (context.mounted) {
      HollowToast.show(context, 'Could not open the file picker',
          type: HollowToastType.error);
    }
    return null;
  }
  if (path == null) return null;
  try {
    return await stickers_api
        .processAndStoreStickerFile(path: path)
        .whenComplete(() => unawaited(PickedCopies.forget([path!])));
  } catch (e) {
    if (context.mounted) {
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: "Couldn't use that image as a sticker. Try another one."),
          type: HollowToastType.error);
    }
    return null;
  }
}

/// The sticker picker (issue #29): the user's own vault, the server's pack, the
/// KLIPY catalog and recents.
///
/// A pick hands the caller an `[a:s:hash:w:h]` wire token. The host SENDS it
/// rather than staging it (issue #36, one block asset per message) and the
/// panel stays open, so a vertical mosaic is repeated clicks. [serverId] adds
/// the Server tab and feeds the KLIPY content-rating clamp; omitting
/// [onSharePack] hides "Share to this chat".
///
/// PLACEMENT IS PROVISIONAL: everything lives in [StickerPickerBody] and this
/// overlay is a thin host, so a later move is a change of host, not of picker.
void showStickerPicker({
  required BuildContext context,
  required Offset anchorPosition,
  required void Function(String token) onSelect,
  Future<void> Function(String path, String fileName)? onSharePack,
  String? serverId,
  ExpressionManage? onManage,
}) {
  final overlay = Overlay.of(context);
  late OverlayEntry entry;
  final anim = PopupAnimationController();

  // Rapid-double-fire guard, as in the other pickers.
  var removed = false;
  void teardown() {
    if (removed) return;
    removed = true;
    OverlayHosts.unregister(entry);
    // Play the exit, THEN drop the entry.
    anim.dismiss(() {
      entry.remove();
      entry.dispose();
    });
  }

  entry = OverlayEntry(
    // The barrier must stop taking clicks the instant the exit starts, or a
    // dismiss followed straight away by a click eats the second one.
    builder: (ctx) => anim.wrapEntry(_StickerPickerOverlay(
      anchorPosition: anchorPosition,
      anim: anim,
      serverId: serverId,
      onSelect: onSelect,
      onSharePack: onSharePack == null
          ? null
          : (path, name) async {
              // Sending closes the panel, or it floats over the message that
              // just landed behind it.
              teardown();
              await onSharePack(path, name);
            },
      onDismiss: teardown,
      onManage: onManage == null
          ? null
          : (target) {
              teardown();
              onManage(target);
            },
    )),
  );

  overlay.insert(entry);
  OverlayHosts.register(entry, teardown);
}

class _StickerPickerOverlay extends StatelessWidget {
  final Offset anchorPosition;
  final PopupAnimationController anim;
  final void Function(String token) onSelect;
  final Future<void> Function(String path, String fileName)? onSharePack;
  final VoidCallback onDismiss;
  final String? serverId;
  final ExpressionManage? onManage;

  const _StickerPickerOverlay({
    required this.anchorPosition,
    required this.anim,
    required this.onSelect,
    required this.onDismiss,
    this.onSharePack,
    this.serverId,
    this.onManage,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final screenSize = MediaQuery.of(context).size;

    final pickerWidth = screenSize.width < 400 ? screenSize.width - 16 : 360.0;
    final pickerHeight =
        screenSize.height < 520 ? screenSize.height - 32 : 440.0;

    double left = anchorPosition.dx - pickerWidth + 30;
    double top = anchorPosition.dy - pickerHeight - 8;

    if (left < 8) left = 8;
    if (left + pickerWidth > screenSize.width - 8) {
      left = screenSize.width - pickerWidth - 8;
    }
    // The growth origin flips with the panel, so the animation always starts
    // at the opening control.
    var flippedBelow = false;
    if (top < 8) {
      flippedBelow = true;
      top = (anchorPosition.dy + 30).clamp(
          8.0, (screenSize.height - pickerHeight - 8).clamp(8.0, double.infinity));
    }

    return Stack(
      children: [
        Positioned.fill(
          child: GestureDetector(
            behavior: HitTestBehavior.translucent,
            onTap: onDismiss,
          ),
        ),
        Positioned(
          left: left,
          top: top,
          child: PopupAnimator(
            controller: anim,
            rise: true,
            alignment:
                flippedBelow ? Alignment.topRight : Alignment.bottomRight,
            child: Material( // design-ignore: overlay host, a raw OverlayEntry has no Material above it for the search field
              color: Colors.transparent,
              child: Container(
                width: pickerWidth,
                height: pickerHeight,
                decoration: BoxDecoration(
                  color: hollow.overlay,
                  borderRadius: BorderRadius.circular(hollow.radiusMd),
                  border: Border.all(color: hollow.border),
                  boxShadow: HollowShadows.float,
                ),
                child: ClipRRect(
                  borderRadius: BorderRadius.circular(hollow.radiusMd),
                  // Deliberately NOT dismissing on pick: each pick SENDS, and a
                  // vertical mosaic is several sticker messages in a row.
                  child: StickerPickerBody(
                    onSelect: onSelect,
                    onSharePack: onSharePack,
                    serverId: serverId,
                    onManage: onManage,
                  ),
                ),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

/// Browse modes. Only KLIPY talks to the proxy, and only while its tab shows.
enum StickerPickerTab { mine, server, klipy, recent }

/// One grid entry, whatever its source. A KLIPY row carries the catalog item
/// until it is picked; a local one pulls its bytes over the asset rail.
@immutable
class _Cell {
  final String hash;
  final int w;
  final int h;
  final String label;
  final String? pack;

  /// Non-null for a KLIPY row that has not been downloaded yet.
  final gifs_api.GifItem? remote;

  const _Cell({
    required this.hash,
    required this.w,
    required this.h,
    this.label = '',
    this.pack,
    this.remote,
  });

  String get key => remote?.id ?? hash;
}

class StickerPickerBody extends ConsumerStatefulWidget {
  final void Function(String token) onSelect;

  /// Drops a written `.hollow-pack` into the open conversation. Null hides the
  /// "Share to this chat" action.
  final Future<void> Function(String path, String fileName)? onSharePack;

  /// Server the composer belongs to: adds the Server tab and clamps the KLIPY
  /// content rating for servers not flagged NSFW.
  final String? serverId;

  /// Opens Settings > Stickers, GIFs & emotes (or the server's page). Null
  /// hides the Manage buttons.
  final ExpressionManage? onManage;

  const StickerPickerBody({
    super.key,
    required this.onSelect,
    this.onSharePack,
    this.serverId,
    this.onManage,
  });

  @override
  ConsumerState<StickerPickerBody> createState() => _StickerPickerBodyState();
}

class _StickerPickerBodyState extends ConsumerState<StickerPickerBody> {
  final _searchController = TextEditingController();
  String _search = '';
  int _querySeq = 0;

  late final bool _online = ref.read(onlineCatalogsProvider);
  late StickerPickerTab _tab = _restoreTab();

  /// Reopens on the tab the user left (issue #36).
  ///
  /// A saved tab is not always reachable: `server` renders an empty body with
  /// no chip lit in a DM or a conference. Resolved here rather than at the
  /// write site, where the tab was legitimate.
  StickerPickerTab _restoreTab() {
    final fallback = widget.serverId != null
        ? StickerPickerTab.server
        : StickerPickerTab.mine;
    final saved = ref.read(stickerLastTabProvider);
    if (saved == null) return fallback;
    final tab = StickerPickerTab.values
        .where((t) => t.name == saved)
        .firstOrNull;
    if (tab == null || (tab == StickerPickerTab.klipy && !_online)) {
      return fallback;
    }
    if (tab == StickerPickerTab.server && widget.serverId == null) {
      return StickerPickerTab.mine;
    }
    return tab;
  }

  bool _loading = false;
  String? _error;
  List<gifs_api.GifItem> _remote = const [];
  String? _pickingKey;

  /// Selected pack on the Mine tab; null = all.
  String? _packFilter;

  /// The inline "New pack" field is open (from a sticker's "Add to pack").
  /// Inline rather than a dialog because the desktop picker is a raw
  /// OverlayEntry, and a dialog route renders BEHIND it.
  bool _creatingPack = false;

  /// The sticker that goes into the pack being created, if any.
  stickers_api.PersonalSticker? _packSeed;
  final _packNameController = TextEditingController();
  bool _uploading = false;

  /// Search only ever drives the KLIPY tab; local tabs filter in place.
  bool get _networkView => _tab == StickerPickerTab.klipy;

  /// Rating for the next KLIPY request: the user's setting, clamped for a
  /// server not flagged NSFW.
  String get _rating {
    final rating = ref.read(gifRatingHereProvider);
    final sid = widget.serverId;
    if (sid == null) return rating;
    final nsfw = ref.read(serverIsNsfwProvider(sid)).valueOrNull ?? false;
    return clampGifRating(rating, serverAllowsNsfw: nsfw);
  }

  @override
  void initState() {
    super.initState();
    _searchController.addListener(() {
      final q = _searchController.text.trim().toLowerCase();
      if (q == _search) return;
      setState(() => _search = q);
      if (_networkView) _runQuery();
    });
  }

  @override
  void dispose() {
    _searchController.dispose();
    _packNameController.dispose();
    super.dispose();
  }

  void _selectTab(StickerPickerTab tab) {
    if (_tab == tab) return;
    setState(() {
      _tab = tab;
      _error = null;
    });
    ref.read(stickerLastTabProvider.notifier).noteTab(tab.name);
    // Bumps the seq either way, so a KLIPY reply still in flight can never land
    // on a local tab.
    if (tab == StickerPickerTab.klipy) {
      _runQuery();
    } else {
      _querySeq++;
      if (_loading) setState(() => _loading = false);
    }
  }

  void _runQuery() {
    final q = _search;
    // ALWAYS bump: this is what cancels whatever is in flight.
    final seq = ++_querySeq;
    final catalog = ref.read(stickerCatalogProvider);
    final rating = _rating;

    // A warm page renders with no spinner frame at all.
    final warm = catalog.peek(q, 1, rating);
    if (warm != null) {
      setState(() {
        _remote = warm.items;
        _loading = false;
        _error = null;
      });
      return;
    }

    setState(() {
      _loading = true;
      _error = null;
    });
    // The debounce re-checks the seq BEFORE issuing: a superseded query must
    // never reach the proxy, whose rate valve counts every hit.
    Future<gifs_api.GifPage?> run() async {
      if (q.isNotEmpty) {
        await Future.delayed(const Duration(milliseconds: 250));
        if (!mounted || seq != _querySeq) return null;
      }
      return catalog.page(q, 1, rating);
    }

    run().then((p) {
      if (!mounted || seq != _querySeq || p == null) return;
      setState(() {
        _remote = p.items;
        _loading = false;
      });
    }).catchError((Object e) {
      if (!mounted || seq != _querySeq) return;
      setState(() {
        _loading = false;
        _error = friendlyError(e,
            fallback: 'Check your connection and try again.');
      });
    });
  }

  Future<void> _pick(_Cell cell) async {
    if (_pickingKey != null) return;
    final remote = cell.remote;
    if (remote == null) {
      _emit(cell.hash, cell.w, cell.h);
      return;
    }
    if (!_online) return;
    setState(() => _pickingKey = cell.key);
    try {
      final stored = await stickers_api.stickerFetchAndStore(
        id: remote.id,
        sourceUrl: remote.fullUrl,
      );
      if (!mounted) return;
      _emit(stored.hash, stored.w, stored.h);
    } catch (e) {
      if (mounted) {
        HollowToast.show(
            context,
            friendlyError(e,
                fallback: "Couldn't get that sticker. Try again."),
            type: HollowToastType.error);
      }
    } finally {
      if (mounted) setState(() => _pickingKey = null);
    }
  }

  void _emit(String hash, int w, int h) {
    ref
        .read(stickerRecentsProvider.notifier)
        .noteUsed(RecentSticker(hash: hash, w: w, h: h));
    // Built in Dart rather than through `stickers_api.stickerToken`, a SYNC FFI
    // call that throws outright when the bridge is not up. The grammar is
    // dual-defined anyway (assetTokenRegex here, parse_asset_token in Rust).
    widget.onSelect('[a:s:$hash:$w:$h]');
  }

  /// Saves a KLIPY sticker into the personal vault. The download IS the import:
  /// the transcode produces a content-addressed local blob that never touches
  /// the network again. Stored dimensions come from the transcode, not from the
  /// catalog row, because the encoder may have scaled it down.
  Future<void> _saveToVault(_Cell cell, String pack) async {
    final remote = cell.remote;
    if (remote == null || !_online) return;
    try {
      final stored = await stickers_api.stickerFetchAndStore(
        id: remote.id,
        sourceUrl: remote.fullUrl,
      );
      await stickers_api.addPersonalSticker(
        pack: pack,
        hash: stored.hash,
        name: _clipLabel(cell.label),
        animated: stored.animated,
        w: stored.w,
        h: stored.h,
        source: 'klipy:${remote.id}',
      );
      ref.invalidate(personalStickersProvider);
      if (mounted) HollowToast.show(context, 'Saved to your stickers');
    } catch (e) {
      if (mounted) {
        HollowToast.show(
            context,
            friendlyError(e,
                fallback: "Couldn't save the sticker. Try again."),
            type: HollowToastType.error);
      }
    }
  }

  String _clipLabel(String raw) {
    final max = ref.read(stickerLimitsProvider).labelChars;
    final t = raw.trim();
    return t.length > max ? t.substring(0, max) : t;
  }

  Future<void> _uploadOwnSticker(String pack) async {
    if (_uploading) return;
    setState(() => _uploading = true);
    try {
      await uploadStickerTo(context, pack);
    } finally {
      if (mounted) setState(() => _uploading = false);
    }
  }

  @override
  Widget build(BuildContext context) =>
      ExpressionPreviewArea(child: _body(context));

  Widget _body(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(
              HollowSpacing.sm, HollowSpacing.sm, HollowSpacing.sm, 0),
          child: HollowTextField(
            controller: _searchController,
            hintText: _networkView ? 'Search KLIPY' : 'Search your stickers…',
            isDense: true,
            prefixIcon: const Icon(LucideIcons.search, size: 14),
            // On mobile the autofocus summons the keyboard over the sheet.
            autofocus: !(Platform.isAndroid || Platform.isIOS),
          ),
        ),
        Padding(
          padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.sm, vertical: 6),
          child: EdgeScrollRow(
            children: [
              if (widget.serverId != null)
                _tabItem(StickerPickerTab.server, 'Server'),
              _tabItem(StickerPickerTab.mine, 'Mine'),
              if (_online) _tabItem(StickerPickerTab.klipy, 'KLIPY'),
              _tabItem(StickerPickerTab.recent, 'Recent'),
            ],
          ),
        ),
        const HollowDivider(),
        Expanded(child: _content(hollow)),
        if (_networkView) _poweredBy(hollow),
      ],
    );
  }

  Widget _poweredBy(HollowTheme hollow) => Padding(
        padding: const EdgeInsets.symmetric(vertical: HollowSpacing.xs),
        child: Text(
          'Powered by KLIPY',
          style: HollowTypography.micro.copyWith(color: hollow.textTertiary),
        ),
      );

  Widget _tabItem(StickerPickerTab tab, String label) {
    return Padding(
      padding: const EdgeInsets.only(right: HollowSpacing.sm),
      child: HollowChip(
        label: label,
        selected: _tab == tab,
        semanticLabel: '$label stickers tab',
        onTap: () => _selectTab(tab),
      ),
    );
  }

  Widget _content(HollowTheme hollow) {
    switch (_tab) {
      case StickerPickerTab.server:
        return _serverTab(hollow);
      case StickerPickerTab.mine:
        return _mineTab(hollow);
      case StickerPickerTab.klipy:
        return _klipyTab(hollow);
      case StickerPickerTab.recent:
        return _recentTab(hollow);
    }
  }

  bool _matches(String label, String pack) =>
      _search.isEmpty ||
      label.toLowerCase().contains(_search) ||
      pack.toLowerCase().contains(_search);

  /// A list that has not arrived renders nothing, and one that failed says so:
  /// neither may read as "you have none".
  Widget? _notLoaded(
      AsyncValue<Object?> async, String failedTitle, VoidCallback retry) {
    if (async.hasValue) return null;
    if (!async.hasError) return const SizedBox.shrink();
    return HollowEmptyState(
      title: failedTitle,
      action: HollowButton.ghost(
        onPressed: retry,
        child: const Text('Try again'),
      ),
    );
  }

  Widget _serverTab(HollowTheme hollow) {
    final serverId = widget.serverId!;
    final provider = serverStickersProvider(serverId);
    final async = ref.watch(provider);
    final notLoaded = _notLoaded(async, "Server stickers didn't load",
        () => ref.invalidate(provider));
    final all = async.value ?? const <stickers_api.ServerSticker>[];
    final cells = [
      for (final s in all)
        if (_matches(s.name, s.pack))
          _Cell(hash: s.hash, w: s.w, h: s.h, label: s.name, pack: s.pack),
    ];
    // The link is a convenience; the permission gate stays on the page itself.
    final canManage =
        (ref.watch(myPermissionsProvider(serverId)).valueOrNull ?? 0) &
                Permission.manageEmotes !=
            0;
    final manage = widget.onManage;
    final grid = notLoaded ??
        (cells.isEmpty
            ? all.isEmpty
                ? const HollowEmptyState(
                    title: 'No server stickers yet',
                    description: 'Admins add them in Server Settings.',
                  )
                : const HollowEmptyState(title: 'No matches')
            : _grid(hollow, cells));
    if (!canManage || manage == null) return grid;
    return Column(
      children: [
        Expanded(child: grid),
        Padding(
          padding: const EdgeInsets.all(HollowSpacing.sm),
          child: Align(
            alignment: Alignment.centerRight,
            child: HollowIconButton(
              icon: LucideIcons.slidersHorizontal,
              label: 'Manage server stickers',
              size: HollowChip.onTouchPlatform ? 44 : 32,
              onPressed: () =>
                  manage(ExpressionManageTarget.serverStickers),
            ),
          ),
        ),
      ],
    );
  }

  /// Every pack the strip shows: Ungrouped first while it holds stickers,
  /// then the person's order, packs the order does not name yet after it.
  List<String> _visiblePacks(List<stickers_api.PersonalSticker> all) =>
      orderedStickerPacks(
        rows: all,
        declared: ref.watch(stickerPacksProvider),
        order: ref.watch(stickerPackOrderProvider),
      );

  Widget _mineTab(HollowTheme hollow) {
    final async = ref.watch(personalStickersProvider);
    final notLoaded = _notLoaded(async, "Your stickers didn't load",
        () => ref.invalidate(personalStickersProvider));
    final all = async.valueOrNull ?? const <stickers_api.PersonalSticker>[];
    final packs = _visiblePacks(all);
    // A pack that was emptied or renamed away must not stay selected.
    final filter = packs.contains(_packFilter) ? _packFilter : null;

    final List<_Cell> cells;
    if (filter == null) {
      // "All" DEDUPES by hash: a sticker may sit in several packs at once, and
      // one row per pack reads as a duplicate rather than as membership.
      final seen = <String>{};
      cells = [
        for (final s in all)
          if (_matches(s.name, s.pack) && seen.add(s.hash))
            _Cell(hash: s.hash, w: s.w, h: s.h, label: s.name, pack: s.pack),
      ];
    } else {
      cells = [
        for (final s in all)
          if (_matches(s.name, s.pack) && s.pack == filter)
            _Cell(hash: s.hash, w: s.w, h: s.h, label: s.name, pack: s.pack),
      ];
    }
    final named = filter != null && filter.isNotEmpty;
    final share = widget.onSharePack;
    final manage = widget.onManage;
    final packHasStickers = named && all.any((s) => s.pack == filter);

    return Column(
      children: [
        if (_creatingPack)
          _packNameField(hollow, packs)
        else if (packs.isNotEmpty)
          _PackStrip(
            packs: packs,
            selected: filter,
            covers: {
              for (final p in packs)
                if (p.isNotEmpty)
                  p: all.where((s) => s.pack == p).firstOrNull,
            },
            onSelect: (pack) => setState(() => _packFilter = pack),
          ),
        Expanded(
          child: notLoaded ??
              (cells.isEmpty
                  ? all.isEmpty && filter == null
                      ? HollowEmptyState(
                          title: 'Your stickers work in every chat',
                          description: _online
                              ? 'Upload artwork, or save some from the KLIPY tab.'
                              : 'Upload artwork to start.',
                        )
                      : filter != null && _search.isEmpty
                          ? const HollowEmptyState(
                              title: 'This pack is empty',
                              description: 'Upload into it, or right-click a '
                                  'sticker to add it here.',
                            )
                          : const HollowEmptyState(title: 'No matches')
                  : _grid(hollow, cells, removable: true)),
        ),
        PickerFooter(
          label: named ? 'Upload to “$filter”' : 'Upload a sticker',
          semanticLabel:
              named ? 'Upload a sticker to $filter' : 'Upload a sticker',
          busy: _uploading,
          onPressed: () => _uploadOwnSticker(filter ?? ''),
          actions: [
            // A pack is shared as a file into THIS chat; only the picker knows
            // which chat that is.
            if (named && share != null && packHasStickers)
              PickerFooterAction(
                icon: LucideIcons.share2,
                label: 'Share “$filter” to this chat',
                onPressed: () => shareStickerPackToChat(context, filter, share),
              ),
            if (manage != null)
              pickerManageAction('Manage stickers',
                  () => manage(ExpressionManageTarget.stickers)),
          ],
        ),
      ],
    );
  }

  /// The inline "New pack" field a sticker's "Add to pack" opens. Creating
  /// refuses a name already in use (any case): silently merging into an
  /// existing pack loses the distinction the person was drawing.
  Widget _packNameField(HollowTheme hollow, List<String> packs) {
    Future<void> submit() async {
      final name = _packNameController.text.trim();
      final seed = _packSeed;
      setState(() {
        _creatingPack = false;
        _packSeed = null;
      });
      if (name.isEmpty) return;
      if (!createStickerPack(ref, name, existing: packs)) {
        HollowToast.show(context, 'You already have a pack called “$name”',
            type: HollowToastType.error);
        return;
      }
      if (seed != null) await _addTo(seed, name);
      if (mounted) setState(() => _packFilter = name);
    }

    void cancel() => setState(() {
          _creatingPack = false;
          _packSeed = null;
        });

    return Padding(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.sm, HollowSpacing.sm, HollowSpacing.sm, 0),
      child: Row(
        children: [
          Expanded(
            child: HollowTextField(
              controller: _packNameController,
              hintText: 'New pack name',
              isDense: true,
              autofocus: true,
              maxLength: ref.read(stickerLimitsProvider).labelChars,
              showCounter: false,
              onSubmitted: (_) => submit(),
            ),
          ),
          const SizedBox(width: HollowSpacing.xs),
          HollowIconButton(
            icon: LucideIcons.check,
            label: 'Create pack',
            onPressed: submit,
          ),
          HollowIconButton(
            icon: LucideIcons.x,
            label: 'Cancel',
            onPressed: cancel,
          ),
        ],
      ),
    );
  }

  Widget _recentTab(HollowTheme hollow) {
    final recents = ref.watch(stickerRecentsProvider);
    if (recents.isEmpty) {
      return const HollowEmptyState(title: 'Stickers you send show up here');
    }
    return _grid(
      hollow,
      [for (final r in recents) _Cell(hash: r.hash, w: r.w, h: r.h)],
      recent: true,
    );
  }

  Widget _klipyTab(HollowTheme hollow) {
    if (_loading) {
      return const Center(child: HollowSpinner.medium(delayed: true));
    }
    final err = _error;
    if (err != null) {
      return HollowEmptyState(
        title: "Stickers didn't load",
        description: err,
        action: HollowButton.ghost(
          onPressed: _runQuery,
          child: const Text('Try again'),
        ),
      );
    }
    if (_remote.isEmpty) {
      return const HollowEmptyState(title: 'No stickers found');
    }
    return _grid(
      hollow,
      [
        for (final item in _remote)
          _Cell(
            hash: '',
            w: item.w,
            h: item.h,
            label: item.title,
            remote: item,
          ),
      ],
      savable: true,
    );
  }

  Widget _grid(
    HollowTheme hollow,
    List<_Cell> cells, {
    bool removable = false,
    bool savable = false,
    bool recent = false,
  }) {
    return GridView.builder(
      padding: const EdgeInsets.all(HollowSpacing.sm),
      gridDelegate: const SliverGridDelegateWithMaxCrossAxisExtent(
        maxCrossAxisExtent: 76,
        mainAxisSpacing: 4,
        crossAxisSpacing: 4,
      ),
      itemCount: cells.length,
      itemBuilder: (context, i) {
        final cell = cells[i];
        return _StickerCell(
          key: ValueKey(cell.key),
          cell: cell,
          picking: _pickingKey == cell.key,
          enabled: _pickingKey == null,
          onTap: () => _pick(cell),
          onSave:
              savable ? () => _saveToVault(cell, _packFilter ?? '') : null,
          actions: (pos) => _actionsFor(cell, pos,
              removable: removable, savable: savable, recent: recent),
        );
      },
    );
  }

  /// A cell's own actions, for its right-click menu and its kept preview.
  List<GifMenuItem> _actionsFor(
    _Cell cell,
    Offset globalPosition, {
    required bool removable,
    required bool savable,
    required bool recent,
  }) {
    final inPack = _packFilter != null && _packFilter!.isNotEmpty;
    return <GifMenuItem>[
      if (savable)
        GifMenuItem(
          icon: LucideIcons.bookmarkPlus,
          label: 'Save to my stickers',
          onTap: () => _saveToVault(cell, _packFilter ?? ''),
        ),
      // A sticker can sit in several packs at once, so adding never moves it
      // out of where it already is.
      if (removable)
        GifMenuItem(
          icon: LucideIcons.folderPlus,
          label: 'Add to pack…',
          onTap: () => _addToPackMenu(cell, globalPosition),
        ),
      if (recent)
        GifMenuItem(
          icon: LucideIcons.x,
          label: 'Remove from recent',
          onTap: () =>
              ref.read(stickerRecentsProvider.notifier).remove(cell.hash),
        ),
      // Two different destructive actions: leaving ONE pack is not deleting the
      // sticker.
      if (removable && inPack)
        GifMenuItem(
          icon: LucideIcons.folderMinus,
          label: 'Remove from “${_packFilter!}”',
          onTap: () => _removeFrom(cell, _packFilter!),
        ),
      if (removable)
        GifMenuItem(
          icon: LucideIcons.trash2,
          label: inPack ? 'Delete everywhere' : 'Delete sticker',
          danger: true,
          onTap: () => _deleteEverywhere(cell),
        ),
    ];
  }

  /// Second-level menu listing every pack this sticker is not already in.
  void _addToPackMenu(_Cell cell, Offset globalPosition) {
    final all = ref.read(personalStickersProvider).valueOrNull ??
        const <stickers_api.PersonalSticker>[];
    final already = {
      for (final s in all)
        if (s.hash == cell.hash) s.pack,
    };
    final row = all.firstWhere((s) => s.hash == cell.hash,
        orElse: () => stickers_api.PersonalSticker(
              pack: '',
              hash: cell.hash,
              name: cell.label,
              animated: false,
              w: cell.w,
              h: cell.h,
              source: 'upload',
            ));
    final targets =
        _visiblePacks(all).where((p) => p.isNotEmpty && !already.contains(p));

    showGifMenu(
      context,
      globalPosition,
      header: 'Add to pack',
      items: [
        for (final p in targets)
          GifMenuItem(
            icon: LucideIcons.folder,
            label: p,
            onTap: () => _addTo(row, p),
          ),
        GifMenuItem(
          icon: LucideIcons.plus,
          label: 'New pack…',
          onTap: () {
            _packNameController.text = '';
            setState(() {
              _creatingPack = true;
              _packSeed = row;
            });
          },
        ),
      ],
    );
  }

  Future<void> _addTo(stickers_api.PersonalSticker row, String pack) async {
    try {
      await stickers_api.addPersonalSticker(
        pack: pack,
        hash: row.hash,
        name: row.name,
        animated: row.animated,
        w: row.w,
        h: row.h,
        source: row.source,
      );
      ref.invalidate(personalStickersProvider);
      if (!mounted) return;
      HollowToast.show(context, 'Added to “$pack”',
          type: HollowToastType.success);
    } catch (e) {
      if (!mounted) return;
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: "Couldn't add it to the pack. Try again."),
          type: HollowToastType.error);
    }
  }

  Future<void> _removeFrom(_Cell cell, String pack) async {
    try {
      await stickers_api.removePersonalSticker(pack: pack, hash: cell.hash);
      ref.invalidate(personalStickersProvider);
    } catch (_) {
      if (mounted) {
        HollowToast.show(context, 'Could not remove from pack',
            type: HollowToastType.error);
      }
    }
  }

  /// Drops the sticker from EVERY pack. The blob stays cached, because it is
  /// content-addressed and a sent message still points at it.
  Future<void> _deleteEverywhere(_Cell cell) async {
    final all = ref.read(personalStickersProvider).valueOrNull ??
        const <stickers_api.PersonalSticker>[];
    final packs = [
      for (final s in all)
        if (s.hash == cell.hash) s.pack,
    ];
    try {
      for (final p in packs) {
        await stickers_api.removePersonalSticker(pack: p, hash: cell.hash);
      }
      ref.invalidate(personalStickersProvider);
    } catch (_) {
      if (mounted) {
        HollowToast.show(context, 'Could not remove sticker',
            type: HollowToastType.error);
      }
    }
  }
}

class _StickerCell extends ConsumerStatefulWidget {
  final _Cell cell;
  final bool picking;
  final bool enabled;
  final VoidCallback onTap;
  final List<GifMenuItem> Function(Offset globalPosition) actions;

  /// One-tap "save to my stickers" corner badge. Null where saving is
  /// meaningless (the vault itself, recents, a server's set).
  final VoidCallback? onSave;

  const _StickerCell({
    super.key,
    required this.cell,
    required this.picking,
    required this.enabled,
    required this.onTap,
    required this.actions,
    this.onSave,
  });

  @override
  ConsumerState<_StickerCell> createState() => _StickerCellState();
}

class _StickerCellState extends ConsumerState<_StickerCell> {
  Uint8List? _still;
  Uint8List? _sm;
  bool _stillRequested = false;
  bool _smRequested = false;
  bool _hovering = false;

  @override
  void initState() {
    super.initState();
    if (widget.cell.remote != null) _loadStill();
  }

  @override
  void didUpdateWidget(covariant _StickerCell old) {
    super.didUpdateWidget(old);
    if (old.cell.key != widget.cell.key) {
      _still = null;
      _sm = null;
      _stillRequested = false;
      _smRequested = false;
      if (widget.cell.remote != null) _loadStill();
    }
  }

  void _loadStill() {
    final remote = widget.cell.remote;
    if (remote == null || _stillRequested) return;
    _stillRequested = true;
    final id = remote.id;
    GifThumbCache.instance.load(remote.stillUrl).then((bytes) {
      if (!mounted || widget.cell.remote?.id != id || bytes == null) return;
      setState(() => _still = bytes);
    }).catchError((_) {});
  }

  void _loadSm() {
    final remote = widget.cell.remote;
    if (remote == null || _smRequested) return;
    _smRequested = true;
    final id = remote.id;
    GifThumbCache.instance.load(remote.smUrl).then((bytes) {
      if (!mounted || widget.cell.remote?.id != id || bytes == null) return;
      setState(() => _sm = bytes);
    }).catchError((_) {});
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final label = widget.cell.label.trim();
    final semantic = label.isEmpty ? 'Insert sticker' : 'Insert sticker $label';

    return MouseRegion(
      onEnter: (_) => setState(() => _hovering = true),
      onExit: (_) => setState(() => _hovering = false),
      child: ExpressionPreviewTarget(
        data: ExpressionPreviewData(
          label: label.isEmpty ? 'Sticker' : label,
          // A catalog sticker previews from a small thumbnail: it keeps the
          // GIF box rather than blowing that up.
          pixels: widget.cell.remote == null
              ? Size(widget.cell.w.toDouble(), widget.cell.h.toDouble())
              : null,
          media: (ctx) => _image(hollow, preview: true, previewContext: ctx),
        ),
        onSend: widget.enabled ? widget.onTap : null,
        actions: widget.actions,
        child: HollowPressable(
          onTap: widget.enabled ? widget.onTap : null,
          semanticLabel: semantic,
          borderRadius: BorderRadius.circular(hollow.radiusMd),
          padding: const EdgeInsets.all(HollowSpacing.xxs),
          child: Stack(
            fit: StackFit.expand,
            children: [
              _image(hollow),
              // One-tap save, because a right-click menu is not a gesture that
              // exists on a phone.
              if (widget.onSave != null && (_hovering || _touch))
                Positioned(
                  right: 0,
                  top: 0,
                  child: _saveButton(hollow),
                ),
              if (widget.picking)
                Container(
                  color: HollowColors.mediaBlack.withValues(alpha: 0.45),
                  child: const Center(
                    child: HollowSpinner(color: HollowColors.onMedia),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }

  /// Touch has no hover, so the badge is always up on a phone.
  bool get _touch => Platform.isAndroid || Platform.isIOS;

  Widget _saveButton(HollowTheme hollow) {
    return HollowPressable(
      onTap: widget.onSave,
      semanticLabel: 'Save this sticker to my stickers',
      borderRadius: BorderRadius.circular(hollow.radiusMd),
      padding: const EdgeInsets.all(HollowSpacing.xs),
      // Never animates from transparent (feedback_hover_state_patterns).
      backgroundColor: HollowColors.mediaScrim,
      child: const Icon(LucideIcons.bookmarkPlus,
          size: 12, color: HollowColors.onMedia),
    );
  }

  /// The sticker in its cell, or at [preview] size (animated, whatever the
  /// autoplay setting: the person is holding it to look at it).
  Widget _image(HollowTheme hollow,
      {bool preview = false, BuildContext? previewContext}) {
    final aspect = widget.cell.w / widget.cell.h;
    final previewWidth = aspect >= 1
        ? kExpressionPreviewMedia
        : kExpressionPreviewMedia * aspect;
    // LOCAL: a content-addressed blob, so a missing hash pulls itself over the
    // asset rail and flips in when it lands.
    if (widget.cell.remote == null) {
      final box = preview
          ? expressionPreviewBox(previewContext ?? context,
              Size(widget.cell.w.toDouble(), widget.cell.h.toDouble()))
          : const Size.square(68);
      return ChatAssetImage(
        kind: 's',
        hash: widget.cell.hash,
        aspect: aspect,
        width: box.width,
        height: box.height,
      );
    }
    if (preview) {
      // Built in the preview's context: nothing here may watch a provider.
      _loadSm();
      return SizedBox(
        width: previewWidth,
        height: previewWidth / aspect,
        child: _remoteImage(hollow, animate: true),
      );
    }

    // REMOTE: a catalog thumbnail, still until hovered or autoplayed.
    final focused = ref.watch(windowFocusedProvider);
    final wantsAnim =
        focused && (ref.watch(gifAutoplayProvider) || _hovering);
    if (wantsAnim) _loadSm();
    return _remoteImage(hollow, animate: wantsAnim);
  }

  Widget _remoteImage(HollowTheme hollow, {required bool animate}) {
    final sm = _sm;
    final still = _still;
    if (animate && sm != null) {
      return AnimatedGifImage(bytes: sm, fit: BoxFit.contain);
    }
    if (still != null) {
      return Image.memory(
        still,
        fit: BoxFit.contain,
        gaplessPlayback: true,
        filterQuality: FilterQuality.medium,
        errorBuilder: (_, _, _) => const SizedBox.shrink(),
      );
    }
    return DecoratedBox(
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
      ),
    );
  }
}

/// The Mine tab's pack strip (Rong's carousel, #192): All packs, Ungrouped
/// while it holds stickers, then one tile per pack showing its first sticker,
/// in the person's order. It scrolls sideways past the panel.
class _PackStrip extends StatelessWidget {
  final List<String> packs;

  /// null = All packs.
  final String? selected;
  final Map<String, stickers_api.PersonalSticker?> covers;
  final ValueChanged<String?> onSelect;

  const _PackStrip({
    required this.packs,
    required this.selected,
    required this.covers,
    required this.onSelect,
  });

  @override
  Widget build(BuildContext context) {
    final touch = HollowChip.onTouchPlatform;
    final side = touch ? 44.0 : 36.0;
    return SizedBox(
      height: side + HollowSpacing.sm * 2,
      child: EdgeScrollRow(
        semanticLabel: 'Sticker packs',
        padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.sm, vertical: HollowSpacing.sm),
        children: [
          _PackTile(
            side: side,
            label: 'All packs',
            icon: LucideIcons.layoutGrid,
            selected: selected == null,
            onTap: () => onSelect(null),
          ),
          for (final p in packs) ...[
            const SizedBox(width: HollowSpacing.xs),
            _PackTile(
              side: side,
              label: p.isEmpty ? 'Ungrouped' : p,
              icon: p.isEmpty ? LucideIcons.inbox : LucideIcons.package,
              cover: p.isEmpty ? null : covers[p],
              selected: selected == p,
              onTap: () => onSelect(p),
            ),
          ],
        ],
      ),
    );
  }
}

class _PackTile extends StatelessWidget {
  final double side;
  final String label;
  final IconData icon;
  final stickers_api.PersonalSticker? cover;
  final bool selected;
  final VoidCallback onTap;

  const _PackTile({
    required this.side,
    required this.label,
    required this.icon,
    required this.selected,
    required this.onTap,
    this.cover,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final inner = side - HollowSpacing.sm;
    final art = cover;
    return HollowTooltip(
      message: label,
      child: Semantics(
        selected: selected,
        child: HollowPressable(
          onTap: onTap,
          semanticLabel: cover == null && icon == LucideIcons.layoutGrid
              ? label
              : 'Sticker pack $label',
          borderRadius: BorderRadius.circular(hollow.radiusMd),
          backgroundColor: selected ? hollow.accentMuted : null,
          hoverColor: hollow.hover,
          padding: const EdgeInsets.all(HollowSpacing.xs),
          child: SizedBox(
            width: inner,
            height: inner,
            child: art != null
                ? ChatAssetImage(
                    kind: 's',
                    hash: art.hash,
                    aspect: art.w / art.h,
                    width: inner,
                    height: inner,
                  )
                : Icon(icon,
                    size: side > 40 ? 20 : 16,
                    color:
                        selected ? hollow.accentText : hollow.textSecondary),
          ),
        ),
      ),
    );
  }
}
