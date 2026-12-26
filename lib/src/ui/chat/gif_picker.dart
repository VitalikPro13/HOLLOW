import 'dart:io' show Platform;
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'package:hollow/src/core/build_variant.dart';
import '../../core/friendly_error.dart';
import '../../core/providers/gif_library_provider.dart';
import '../../core/providers/own_gif_provider.dart';
import '../../rust/api/own_gifs.dart' as own_gifs_api;
import '../../core/providers/gif_provider.dart';
import '../../core/providers/member_panel_provider.dart';
import '../../core/providers/server_provider.dart';
import '../../core/services/gif_thumb_cache.dart';
import '../../rust/api/gifs.dart' as gifs_api;
import '../../rust/api/network.dart' as network_api;
import '../../theme/hollow_colors.dart';
import '../../theme/hollow_shadows.dart';
import '../../theme/hollow_spacing.dart';
import '../../theme/hollow_theme.dart';
import '../../theme/hollow_typography.dart';
import '../components/animated_gif_image.dart';
import '../components/hollow_button.dart';
import '../components/hollow_chip.dart';
import '../components/hollow_icon_button.dart';
import '../components/hollow_pressable.dart';
import '../components/hollow_text_field.dart';
import '../components/hollow_toast.dart';
import '../components/edge_scroll_row.dart';
import '../components/overlay_anchor.dart';
import '../components/popup_animator.dart';
import 'package:hollow/src/ui/chat/expression_preview.dart';
import 'package:hollow/src/ui/chat/emote_image.dart';
import 'package:hollow/src/ui/chat/expression_manage.dart';
import 'package:hollow/src/ui/chat/own_gif_upload.dart';
import 'package:hollow/src/ui/chat/picker_footer.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/overlay_hosts.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';

/// The GIF picker (issue #26): Popular, Favourites and Recent plus search
/// through the Hollow website's no-log Klipy proxy. Where the online catalogues
/// are out ([onlineCatalogsProvider]) only what is on the device is left.
///
/// A pick re-encodes the source into a content-addressed WebP blob and hands
/// the caller an opaque `[a:g:hash:w:h]` wire token. [serverId] feeds the
/// content-rating clamp only; DMs and conferences pass null.
void showGifPicker({
  required BuildContext context,
  required Offset anchorPosition,
  required void Function(String token) onSelect,
  String? serverId,
  ExpressionManage? onManage,
}) {
  final overlay = Overlay.of(context);
  late OverlayEntry entry;
  final anim = PopupAnimationController();

  // Rapid-double-fire guard, as in the emoji picker.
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
    builder: (ctx) => anim.wrapEntry(_GifPickerOverlay(
      anchorPosition: anchorPosition,
      anim: anim,
      serverId: serverId,
      // A pick SENDS and the panel STAYS OPEN, mirroring the sticker picker
      // (issue #36), so sending two GIFs is not two trips through the button.
      onSelect: onSelect,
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

class _GifPickerOverlay extends StatelessWidget {
  final Offset anchorPosition;
  final PopupAnimationController anim;
  final void Function(String token) onSelect;
  final VoidCallback onDismiss;
  final String? serverId;
  final ExpressionManage? onManage;

  const _GifPickerOverlay({
    required this.anchorPosition,
    required this.anim,
    required this.onSelect,
    required this.onDismiss,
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
                  child: GifPickerBody(
                      onSelect: onSelect,
                      serverId: serverId,
                      onManage: onManage),
                ),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

/// Browse modes. Only Popular (and a search outside Mine) talks to the proxy;
/// Mine reads your own GIFs, the other two [gifLibraryProvider].
enum GifPickerTab { popular, mine, favorites, recent }

class GifPickerBody extends ConsumerStatefulWidget {
  final void Function(String token) onSelect;

  /// Server the composer belongs to; feeds the content rating clamp only.
  final String? serverId;

  /// Opens Settings > Stickers, GIFs & emotes on GIFs. Null hides Manage.
  final ExpressionManage? onManage;

  const GifPickerBody(
      {super.key, required this.onSelect, this.serverId, this.onManage});

  @override
  ConsumerState<GifPickerBody> createState() => _GifPickerBodyState();
}

class _GifPickerBodyState extends ConsumerState<GifPickerBody> {
  final _searchController = TextEditingController();
  final _scrollController = ScrollController();
  final _listNameController = TextEditingController();
  String _search = '';
  int _querySeq = 0;

  late final bool _online = ref.read(onlineCatalogsProvider);
  late GifPickerTab _tab = _online ? GifPickerTab.popular : GifPickerTab.mine;

  /// Selected favourites list; null = All.
  String? _collectionId;

  /// The inline "New list" field is open. Inline rather than a dialog because
  /// the desktop picker is a raw OverlayEntry, and a dialog route renders
  /// BEHIND it.
  bool _creatingList = false;

  bool _loading = false;
  bool _loadingMore = false;
  String? _error;
  List<gifs_api.GifItem> _items = const [];
  int _page = 1;
  bool _hasNext = false;
  String? _pickingId;
  double _scrollOffset = 0;

  static const _maxPages = 5; // bounds the non-lazy masonry

  /// True when the grid shows proxy results rather than the local library. A
  /// search wins over every tab but Mine, where it filters your own GIFs; with
  /// no catalogue to search it filters every tab.
  bool get _networkView =>
      _online &&
      _tab != GifPickerTab.mine &&
      (_search.isNotEmpty || _tab == GifPickerTab.popular);

  /// Rating for the next request: the user's setting, clamped for a server not
  /// flagged NSFW. `build` listens for changes separately.
  String get _rating {
    final rating = ref.read(gifRatingHereProvider);
    final sid = widget.serverId;
    if (sid == null) return rating;
    final nsfw = ref.read(serverIsNsfwProvider(sid)).valueOrNull ?? false;
    return clampGifRating(rating, serverAllowsNsfw: nsfw);
  }

  /// Release-visible diagnostics. Never logs query TEXT, only lengths, counts
  /// and timings.
  static void _dbg(String msg) {
    try {
      network_api.logFromDart(message: '[HOLLOW-GIF-UI] $msg').catchError((_) {});
    } catch (_) {}
  }

  @override
  void initState() {
    super.initState();
    _searchController.addListener(() {
      final q = _searchController.text.trim().toLowerCase();
      if (q == _search) return;
      setState(() => _search = q);
      _runQuery();
    });
    _scrollController.addListener(() {
      final pos = _scrollController.position;
      // Content that FITS the viewport must never auto-paginate: the threshold
      // holds on every tick and avalanches into unasked-for downloads.
      if (pos.maxScrollExtent > 0 &&
          pos.pixels > pos.maxScrollExtent - 300) {
        _loadMore();
      }
      // Visibility gates use full-viewport margins, so 40px granularity keeps
      // scrolling from rebuilding every cell per frame.
      if ((pos.pixels - _scrollOffset).abs() > 40) {
        setState(() => _scrollOffset = pos.pixels);
      }
    });
    _runQuery();
  }

  @override
  void dispose() {
    _searchController.dispose();
    _scrollController.dispose();
    _listNameController.dispose();
    super.dispose();
  }

  void _selectTab(GifPickerTab tab) {
    // While searching, even the already-selected tab is a real action: it is
    // how you leave the search.
    final searching = _search.isNotEmpty;
    if (_tab == tab && !searching) return;
    setState(() {
      _tab = tab;
      _collectionId = null;
      _creatingList = false;
      _scrollOffset = 0;
    });
    _resetScroll();
    if (searching) {
      // Clearing the field fires the controller listener, which runs the query;
      // calling _runQuery here too issues a second, superseded one.
      _searchController.clear();
    } else {
      // Bumps the seq either way, so a Popular request still in flight can
      // never land on a library view.
      _runQuery();
    }
  }

  void _resetScroll() {
    // The shared controller keeps its offset, so the jump waits for the new
    // view to attach.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _scrollController.hasClients) _scrollController.jumpTo(0);
    });
  }

  void _runQuery() {
    final q = _search;
    // ALWAYS bump: this is what cancels whatever is in flight.
    final seq = ++_querySeq;
    if (!_networkView) {
      if (_loading || _error != null) {
        setState(() {
          _loading = false;
          _error = null;
        });
      }
      return;
    }
    final catalog = ref.read(gifCatalogProvider);
    final rating = _rating;
    final t0 = DateTime.now();

    // A warm cache page renders with no spinner frame at all: opening must
    // never show one.
    final warm = catalog.peek(q, 1, rating);
    if (warm != null) {
      _dbg('query seq=$seq len=${q.length} WARM ${warm.items.length} items');
      setState(() {
        _applyFirstPage(warm);
        _loading = false;
        _error = null;
      });
      return;
    }

    _dbg('query seq=$seq len=${q.length} cold start');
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
      if (p != null) {
        _dbg('query seq=$seq done ${p.items.length} items in '
            '${DateTime.now().difference(t0).inMilliseconds}ms '
            '(current seq=$_querySeq mounted=$mounted)');
      }
      if (!mounted || seq != _querySeq || p == null) return;
      setState(() {
        _applyFirstPage(p);
        _loading = false;
      });
    }).catchError((e) {
      _dbg('query seq=$seq ERROR in '
          '${DateTime.now().difference(t0).inMilliseconds}ms: '
          '${e.runtimeType} (current seq=$_querySeq mounted=$mounted)');
      if (!mounted || seq != _querySeq) return;
      setState(() {
        _loading = false;
        _error = "GIFs didn't load. Check your connection.";
      });
    });
  }

  void _applyFirstPage(gifs_api.GifPage p) {
    _items = p.items;
    _page = 1;
    _hasNext = p.hasNext;
    if (_scrollController.hasClients) _scrollController.jumpTo(0);
    _scrollOffset = 0;
    if (p.items.isEmpty &&
        p.backoffUntil * 1000 > DateTime.now().millisecondsSinceEpoch) {
      _error = 'GIF search is busy. Try again in a moment';
    } else {
      _error = null;
    }
  }

  void _loadMore() {
    if (!_networkView) return; // the library grids are complete as rendered
    if (_loadingMore || _loading || !_hasNext || _page >= _maxPages) return;
    final seq = _querySeq;
    final next = _page + 1;
    setState(() => _loadingMore = true);
    ref.read(gifCatalogProvider).page(_search, next, _rating).then((p) {
      if (!mounted || seq != _querySeq) return;
      setState(() {
        _loadingMore = false;
        _page = next;
        _hasNext = p.hasNext && next < _maxPages;
        final seen = _items.map((e) => e.id).toSet();
        _items = [..._items, ...p.items.where((e) => !seen.contains(e.id))];
      });
    }).catchError((_) {
      if (!mounted || seq != _querySeq) return;
      setState(() => _loadingMore = false);
    });
  }

  Future<void> _pick(gifs_api.GifItem item) async {
    if (_pickingId != null) return;
    _dbg('pick start');
    final t0 = DateTime.now();
    setState(() => _pickingId = item.id);
    try {
      // sourceUrl matters only in direct mode, for a favourite whose variants
      // have left Rust's session registry. Proxy mode builds its own URL.
      final stored = await gifs_api.gifFetchAndStore(
          id: item.id, sourceUrl: item.fullUrl);
      _dbg('pick ok in ${DateTime.now().difference(t0).inMilliseconds}ms');
      ref.read(gifLibraryProvider.notifier).noteUsed(item);
      if (!mounted) return;
      widget.onSelect('[a:g:${stored.hash}:${stored.w}:${stored.h}]');
    } catch (e) {
      _dbg('pick ERROR in ${DateTime.now().difference(t0).inMilliseconds}ms: '
          '$e');
      if (!mounted) return;
      HollowToast.show(context, 'Could not add GIF',
          type: HollowToastType.error);
    } finally {
      // The panel SURVIVES the pick, so this must clear on the success path
      // too, or every later pick freezes behind `if (_pickingId != null)`.
      if (mounted) setState(() => _pickingId = null);
    }
  }

  @override
  Widget build(BuildContext context) =>
      ExpressionPreviewArea(child: _body(context));

  Widget _body(BuildContext context) {
    final hollow = HollowTheme.of(context);
    // Results are cached per rating, so a rating change must re-issue the
    // query or the old grid sits there. `ref.listen` belongs in build and
    // no-ops in initState, and the re-query waits a frame because _runQuery
    // calls setState from inside someone else's build.
    void requery(_, _) => WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) _runQuery();
        });
    ref.listen(gifRatingHereProvider, requery);
    if (widget.serverId != null) {
      ref.listen(serverIsNsfwProvider(widget.serverId!), requery);
    }
    final mine = _tab == GifPickerTab.mine;
    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(
              HollowSpacing.sm, HollowSpacing.sm, HollowSpacing.sm, 0),
          child: HollowTextField(
            controller: _searchController,
            // KLIPY's attribution terms ask for this exact placeholder
            // wherever the search reaches KLIPY.
            hintText: mine || !_online ? 'Search your GIFs' : 'Search KLIPY',
            isDense: true,
            prefixIcon: const Icon(LucideIcons.search, size: 14),
            // On mobile the autofocus summons the keyboard over the sheet.
            autofocus: !(Platform.isAndroid || Platform.isIOS),
          ),
        ),
        // The tabs stay PUT while searching and only lose their selected
        // state: a row that vanishes as you type hides where you came from.
        _tabRow(hollow),
        const HollowDivider(),
        Expanded(child: _content(hollow)),
        if (mine)
          PickerFooter(
            // The Converting cell in the grid shows the work; the button stays
            // free for the next file.
            label: 'Upload a GIF',
            onPressed: () => uploadOwnGifs(context),
            actions: [
              if (widget.onManage != null)
                pickerManageAction('Manage GIFs',
                    () => widget.onManage!(ExpressionManageTarget.gifs)),
            ],
          )
        // Without the catalogue only the favourites still come from KLIPY.
        else if (_online || _tab == GifPickerTab.favorites)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: HollowSpacing.xs),
            child: Text(
              'Powered by KLIPY',
              style:
                  HollowTypography.micro.copyWith(color: hollow.textTertiary),
            ),
          ),
      ],
    );
  }

  Widget _tabRow(HollowTheme hollow) {
    // Only a KLIPY GIF can be starred, so without the catalogue the tab is for
    // favourites an ordinary build of Hollow left on this device.
    final favourites = _online ||
        _tab == GifPickerTab.favorites ||
        ref.watch(gifLibraryProvider.select((l) => l.favorites.isNotEmpty));
    // Scrollable so a larger-text setting cannot overflow the 360px panel.
    return EdgeScrollRow(
      semanticLabel: 'tabs',
      padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.sm, vertical: HollowSpacing.xs),
      children: [
        if (_online) ...[
          _tabItem(GifPickerTab.popular, 'Popular'),
          const SizedBox(width: HollowSpacing.sm),
        ],
        _tabItem(GifPickerTab.mine, 'Mine'),
        const SizedBox(width: HollowSpacing.sm),
        if (favourites) ...[
          _tabItem(GifPickerTab.favorites, 'Favourites'),
          const SizedBox(width: HollowSpacing.sm),
        ],
        _tabItem(GifPickerTab.recent, 'Recent'),
      ],
    );
  }

  Widget _tabItem(GifPickerTab tab, String label) {
    return HollowChip(
      label: label,
      // A KLIPY search is its own view, so nothing is selected while the field
      // has text and tapping a tab is the way back out. A search that filters
      // the tab leaves it selected.
      selected: _tab == tab && (_search.isEmpty || !_networkView),
      semanticLabel: '$label GIFs tab',
      onTap: () => _selectTab(tab),
    );
  }

  Widget _content(HollowTheme hollow) {
    if (!_networkView) {
      return switch (_tab) {
        GifPickerTab.mine => _mineView(hollow),
        GifPickerTab.favorites => _favoritesView(hollow),
        _ => _recentView(hollow),
      };
    }
    if (_loading) {
      return const Center(child: HollowSpinner.medium(delayed: true));
    }
    if (_error != null) {
      return HollowEmptyState(
        title: _error!,
        action: HollowButton.ghost(
          onPressed: _runQuery,
          child: const Text('Try again'),
        ),
      );
    }
    if (_items.isEmpty) return const HollowEmptyState(title: 'No GIFs found');
    return _grid(hollow, [for (final i in _items) _Entry.remote(i)]);
  }

  /// Your own GIFs, with a "Converting" cell first for each upload under way.
  Widget _mineView(HollowTheme hollow) {
    final async = ref.watch(personalGifsProvider);
    final converting = ref.watch(ownGifUploadsProvider);
    if (!async.hasValue) {
      if (!async.hasError) return const SizedBox.shrink();
      return HollowEmptyState(
        title: "Your GIFs didn't load",
        action: HollowButton.ghost(
          onPressed: () => ref.invalidate(personalGifsProvider),
          child: const Text('Try again'),
        ),
      );
    }
    final all = async.value!;
    final shown = _search.isEmpty
        ? all
        : all.where((g) => g.name.toLowerCase().contains(_search)).toList();
    if (shown.isEmpty && converting == 0) {
      return all.isEmpty
          ? const HollowEmptyState(
              title: 'No GIFs of your own yet',
              description: 'Upload one from your files, or save a GIF someone '
                  'sent you.',
            )
          : const HollowEmptyState(title: 'No matches');
    }
    return _grid(hollow, [
      for (var i = 0; i < converting; i++) const _Entry.converting(),
      for (final g in shown) _Entry.own(g.hash, g.w, g.h, g.name),
    ], inMine: true);
  }

  Widget _favoritesView(HollowTheme hollow) {
    final library = ref.watch(gifLibraryProvider);
    final base = ref.watch(gifProxyUrlProvider);
    final all = library.favoritesIn(_collectionId);
    final saved = all.where(_titleMatches).toList();
    return Column(
      children: [
        _listRow(hollow, library),
        Expanded(
          child: saved.isEmpty
              ? all.isNotEmpty
                  ? const HollowEmptyState(title: 'No matches')
                  : _collectionId == null
                  ? HollowEmptyState(
                      title: 'No favourites yet',
                      description: _online
                          ? 'Tap the star on any GIF to keep it here.'
                          : null,
                    )
                  : const HollowEmptyState(
                      title: 'This list is empty',
                      description: 'Right-click a favourite to add it.',
                    )
              : _grid(hollow, [for (final g in saved) _Entry.remote(g.toItem(base))],
                  inFavorites: true),
        ),
      ],
    );
  }

  /// Choosing a list is picking, so it stays here; renaming and deleting a
  /// list live in Settings > Stickers, GIFs & emotes.
  Widget _listRow(HollowTheme hollow, GifLibrary library) {
    if (_creatingList) return _listNameField(hollow);
    final current = library.collections
        .where((c) => c.id == _collectionId)
        .firstOrNull;
    final label = current?.name ?? 'All lists';
    return Padding(
      padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.sm, vertical: HollowSpacing.xs),
      child: Align(
        alignment: Alignment.centerLeft,
        child: PickerListDropdown(
          label: label,
          semanticLabel: 'Favourites list: $label',
          onOpen: (at) => _openListPicker(library, at),
        ),
      ),
    );
  }

  void _openListPicker(GifLibrary library, Offset at) {
    showGifMenu(
      context,
      at,
      header: 'Favourites lists',
      items: [
        GifMenuItem(
          icon: LucideIcons.star,
          label: 'All lists',
          checked: _collectionId == null,
          onTap: () => setState(() => _collectionId = null),
        ),
        for (final c in library.collections)
          GifMenuItem(
            icon: LucideIcons.list,
            label: c.name,
            checked: _collectionId == c.id,
            onTap: () => setState(() => _collectionId = c.id),
          ),
        GifMenuItem(
          icon: LucideIcons.plus,
          label: 'New list',
          onTap: () {
            _listNameController.text = '';
            setState(() => _creatingList = true);
          },
        ),
      ],
    );
  }

  Widget _listNameField(HollowTheme hollow) {
    void commit() {
      final id = ref
          .read(gifLibraryProvider.notifier)
          .createCollection(_listNameController.text);
      setState(() {
        _creatingList = false;
        if (id != null) _collectionId = id;
      });
    }

    return Padding(
      padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.sm, vertical: HollowSpacing.xs),
      child: Row(
        children: [
          Expanded(
            child: HollowTextField(
              controller: _listNameController,
              hintText: 'New list name',
              isDense: true,
              autofocus: true,
              maxLength: kMaxGifListNameLength,
              onSubmitted: (_) => commit(),
            ),
          ),
          const SizedBox(width: HollowSpacing.xs),
          HollowIconButton(
            icon: LucideIcons.check,
            label: 'Create list',
            onPressed: commit,
          ),
          HollowIconButton(
            icon: LucideIcons.x,
            label: 'Cancel',
            onPressed: () => setState(() => _creatingList = false),
          ),
        ],
      ),
    );
  }

  /// The search over what is on the device; while there is a catalogue to
  /// search, these views only show with the field empty.
  bool _titleMatches(SavedGif g) => g.title.toLowerCase().contains(_search);

  Widget _recentView(HollowTheme hollow) {
    final all = ref.watch(gifLibraryProvider).visibleRecents;
    final recents = all.where(_titleMatches).toList();
    final base = ref.watch(gifProxyUrlProvider);
    if (recents.isEmpty && all.isNotEmpty) {
      return const HollowEmptyState(title: 'No matches');
    }
    if (recents.isEmpty) {
      return const HollowEmptyState(
        title: 'No recent GIFs',
        description: 'GIFs you send show up here.',
      );
    }
    return _grid(hollow, [
      for (final g in recents)
        g.isOwn
            ? _Entry.own(g.hash!, g.w, g.h, g.title)
            : _Entry.remote(g.toItem(base)),
    ], inRecents: true);
  }

  static const _gap = 4.0;

  Widget _grid(
    HollowTheme hollow,
    List<_Entry> entries, {
    bool inFavorites = false,
    bool inRecents = false,
    bool inMine = false,
  }) {
    return LayoutBuilder(builder: (context, constraints) {
      final colW =
          (constraints.maxWidth - HollowSpacing.sm * 2 - _gap) / 2;
      final viewport = constraints.maxHeight;

      // Masonry from known aspect ratios, so nothing reflows when bytes land.
      final colTops = [0.0, 0.0];
      final cols = [<Widget>[], <Widget>[]];
      for (final (n, entry) in entries.indexed) {
        final aspect = (entry.w / entry.h).clamp(0.6, 2.5);
        final cellH = colW / aspect;
        final c = colTops[0] <= colTops[1] ? 0 : 1;
        final top = colTops[c];
        // Visible viewport plus about a row: this is what autoplays.
        final visible = top < _scrollOffset + viewport + cellH &&
            top + cellH > _scrollOffset - cellH;
        // Stills load only within a screen of the viewport, or a tail of 150
        // cells opens that many downloads the moment the picker opens.
        final nearViewport = top < _scrollOffset + viewport * 2 &&
            top + cellH > _scrollOffset - viewport;
        final item = entry.item;
        final Widget cell;
        if (entry.converting) {
          cell = _ConvertingCell(
              key: ValueKey('converting-$n'), width: colW, height: cellH);
        } else if (item != null) {
          cell = _GifCell(
            key: ValueKey(item.id),
            item: item,
            width: colW,
            height: cellH,
            visible: visible,
            nearViewport: nearViewport,
            picking: _pickingId == item.id,
            enabled: _pickingId == null,
            onTap: () => _pick(item),
            actions: (_) => _cellActions(item,
                inFavorites: inFavorites, inRecents: inRecents),
          );
        } else {
          cell = _OwnGifCell(
            key: ValueKey('own-${entry.hash}'),
            hash: entry.hash!,
            name: entry.name,
            width: colW,
            height: cellH,
            enabled: _pickingId == null,
            onTap: () => _pickOwn(entry),
            actions: (_) => _ownActions(entry,
                inRecents: inRecents, inMine: inMine),
          );
        }
        cols[c].add(Padding(
          padding: const EdgeInsets.only(bottom: _gap),
          child: cell,
        ));
        colTops[c] = top + cellH + _gap;
      }

      return SingleChildScrollView(
        controller: _scrollController,
        padding: const EdgeInsets.all(HollowSpacing.sm),
        child: Column(
          children: [
            Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Expanded(child: Column(children: cols[0])),
                const SizedBox(width: _gap),
                Expanded(child: Column(children: cols[1])),
              ],
            ),
            if (_loadingMore)
              const Padding(
                padding: EdgeInsets.symmetric(vertical: HollowSpacing.sm),
                child: HollowSpinner(),
              ),
          ],
        ),
      );
    });
  }

  /// An own GIF is already a local blob: it sends as the same token a picked
  /// KLIPY GIF does.
  void _pickOwn(_Entry entry) {
    ref
        .read(gifLibraryProvider.notifier)
        .noteUsedOwn(entry.hash!, entry.w, entry.h);
    widget.onSelect('[a:g:${entry.hash}:${entry.w}:${entry.h}]');
  }

  List<GifMenuItem> _ownActions(_Entry entry,
      {required bool inRecents, required bool inMine}) {
    return [
      if (inRecents)
        GifMenuItem(
          icon: LucideIcons.x,
          label: 'Remove from recent',
          onTap: () =>
              ref.read(gifLibraryProvider.notifier).removeRecent(entry.hash!),
        ),
      if (inMine)
        GifMenuItem(
          icon: LucideIcons.trash2,
          label: 'Remove from my GIFs',
          danger: true,
          onTap: () async {
            try {
              await own_gifs_api.removePersonalGif(hash: entry.hash!);
              ref.invalidate(personalGifsProvider);
            } catch (e) {
              if (mounted) {
                HollowToast.show(
                    context,
                    friendlyError(e,
                        fallback: "Couldn't remove the GIF. Try again."),
                    type: HollowToastType.error);
              }
            }
          },
        ),
    ];
  }

  /// A cell's own actions, for its right-click menu and its kept preview.
  List<GifMenuItem> _cellActions(
    gifs_api.GifItem item, {
    required bool inFavorites,
    required bool inRecents,
  }) {
    final library = ref.read(gifLibraryProvider);
    final notifier = ref.read(gifLibraryProvider.notifier);
    final fav = library.isFavorite(item.id);
    return [
        GifMenuItem(
          icon: fav ? LucideIcons.starOff : LucideIcons.star,
          label: fav ? 'Remove from favourites' : 'Add to favourites',
          danger: fav,
          onTap: () => notifier.toggleFavorite(item),
        ),
        // Lists sort favourites, so they appear only once the GIF is one.
        if (fav)
          for (final c in library.collections)
            GifMenuItem(
              icon: c.gifIds.contains(item.id)
                  ? LucideIcons.check
                  : LucideIcons.listPlus,
              label: c.name,
              onTap: () => notifier.setInCollection(
                  c.id, item.id, !c.gifIds.contains(item.id)),
            ),
        if (fav && library.collections.isEmpty && inFavorites)
          GifMenuItem(
            icon: LucideIcons.plus,
            label: 'New list…',
            onTap: () {
              _listNameController.text = '';
              setState(() => _creatingList = true);
            },
          ),
        if (inRecents)
          GifMenuItem(
            icon: LucideIcons.trash2,
            label: 'Remove from recent',
            danger: true,
            onTap: () => notifier.removeRecent(item.id),
          ),
    ];
  }
}

/// One masonry cell's content: a KLIPY row, one of your own GIFs, or an upload
/// still converting.
@immutable
class _Entry {
  final gifs_api.GifItem? item;
  final String? hash;
  final int w;
  final int h;
  final String name;
  final bool converting;

  _Entry.remote(gifs_api.GifItem this.item)
      : hash = null,
        w = item.w,
        h = item.h,
        name = '',
        converting = false;

  const _Entry.own(String this.hash, this.w, this.h, this.name)
      : item = null,
        converting = false;

  /// A placeholder the size of a 4:3 GIF.
  const _Entry.converting()
      : item = null,
        hash = null,
        w = 4,
        h = 3,
        name = '',
        converting = true;
}

// An OverlayEntry on top of the root overlay: the picker is itself a raw
// OverlayEntry above the navigator's routes, so a dialog route renders BEHIND
// it.

/// One row of a [showGifMenu] menu, and of a kept expression preview.
class GifMenuRow extends StatelessWidget {
  final GifMenuItem item;
  final VoidCallback onTap;

  /// A phone row: tall enough for a finger.
  final bool touch;

  const GifMenuRow({
    super.key,
    required this.item,
    required this.onTap,
    this.touch = false,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return HollowPressable(
      onTap: onTap,
      semanticLabel: item.label,
      hoverColor: hollow.hover,
      borderRadius: BorderRadius.circular(hollow.radiusMd),
      padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.sm, vertical: HollowSpacing.sm),
      child: ConstrainedBox(
        // A finger's 44 px whatever the label's height.
        constraints: BoxConstraints(minHeight: touch ? 44 - 2 * HollowSpacing.sm : 0),
        child: Row(
        children: [
          Icon(item.icon,
              size: 14, color: item.danger ? hollow.error : hollow.textSecondary),
          const SizedBox(width: HollowSpacing.sm),
          Expanded(
            child: Text(
              item.label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: HollowTypography.label.copyWith(
                color: item.danger ? hollow.error : hollow.textPrimary,
              ),
            ),
          ),
          if (item.checked)
            Icon(LucideIcons.check, size: 14, color: hollow.accentText),
        ],
      ),
      ),
    );
  }
}

class GifMenuItem {
  final IconData icon;
  final String label;
  final bool danger;

  /// Marks the current choice in a menu that picks one of several.
  final bool checked;
  final VoidCallback onTap;

  const GifMenuItem({
    required this.icon,
    required this.label,
    required this.onTap,
    this.danger = false,
    this.checked = false,
  });
}

/// The one chip that stands for a picker's user-made lists (GIF lists,
/// sticker packs): a row of chips stops fitting the 360 px panel after two or
/// three, and a dropdown scales to any count.
class PickerListDropdown extends StatelessWidget {
  final String label;
  final String semanticLabel;

  /// Called with the chip's bottom-left corner in window coordinates.
  final ValueChanged<Offset> onOpen;

  /// Right-click or long-press: actions on the list currently shown.
  final ValueChanged<Offset>? onOptions;

  /// The name of the options button ("Pack options").
  final String optionsLabel;

  const PickerListDropdown({
    super.key,
    required this.label,
    required this.semanticLabel,
    required this.onOpen,
    this.onOptions,
    this.optionsLabel = 'List options',
  });

  @override
  Widget build(BuildContext context) {
    Offset anchor() {
      final box = context.findRenderObject() as RenderBox;
      return box.localToGlobal(box.size.bottomLeft(Offset.zero));
    }

    final options = onOptions;
    final chip = GestureDetector(
      onSecondaryTapDown:
          options == null ? null : (d) => options(d.globalPosition),
      onLongPressStart:
          options == null ? null : (d) => options(d.globalPosition),
      child: HollowChip(
        label: label,
        trailingIcon: LucideIcons.chevronDown,
        semanticLabel: semanticLabel,
        onTap: () => onOpen(anchor()),
        touchTarget: true,
      ),
    );
    final size = HollowChip.onTouchPlatform ? HollowChip.touchSize : 32.0;
    // One row height with or without the button, so picking a list never
    // moves the grid under it; the chip keeps its own one size inside it.
    if (options == null) {
      return SizedBox(
        height: size,
        child: Align(
            alignment: Alignment.centerLeft, widthFactor: 1, child: chip),
      );
    }
    // The hold and the right-click alone hid a pack's Save and Share from
    // everyone who never tried them (#192), so the options have a button.
    return SizedBox(
      height: size,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(child: chip),
          const SizedBox(width: HollowSpacing.xs),
          Builder(
            builder: (buttonContext) => HollowIconButton(
              icon: LucideIcons.ellipsis,
              label: optionsLabel,
              tooltip: 'More',
              size: size,
              onPressed: () {
                final box = buttonContext.findRenderObject() as RenderBox;
                options(box.localToGlobal(box.size.bottomLeft(Offset.zero)));
              },
            ),
          ),
        ],
      ),
    );
  }
}

void showGifMenu(
  BuildContext context,
  Offset globalPosition, {
  required String header,
  required List<GifMenuItem> items,
}) {
  if (items.isEmpty) return;
  final position = overlayPositionOf(context, globalPosition);
  final hollow = HollowTheme.of(context);
  const menuWidth = 200.0;
  final screen = MediaQuery.of(context).size;
  final left = position.dx.clamp(8.0, (screen.width - menuWidth - 8).clamp(8.0, double.infinity));
  final maxTop = (screen.height - 56 - items.length * 30.0).clamp(8.0, double.infinity);
  final top = position.dy.clamp(8.0, maxTop);

  final overlay = Overlay.of(context);
  late OverlayEntry entry;
  var removed = false;
  void dismiss() {
    if (removed) return;
    removed = true;
    OverlayHosts.unregister(entry);
    entry.remove();
    entry.dispose();
  }

  entry = OverlayEntry(
    builder: (ctx) => Stack(
      children: [
        Positioned.fill(
          child: GestureDetector(
            onTap: dismiss,
            onSecondaryTap: dismiss,
            behavior: HitTestBehavior.opaque,
            child: const SizedBox.expand(),
          ),
        ),
        Positioned(
          left: left,
          top: top,
          child: DefaultTextStyle(
            style: HollowTypography.body.copyWith(color: hollow.textPrimary),
            child: Container(
              width: menuWidth,
              decoration: BoxDecoration(
                color: hollow.overlay,
                borderRadius: BorderRadius.circular(hollow.radiusMd),
                border: Border.all(color: hollow.border),
                boxShadow: HollowShadows.float,
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Padding(
                    padding: const EdgeInsets.fromLTRB(HollowSpacing.md,
                        HollowSpacing.sm, HollowSpacing.md, HollowSpacing.xs),
                    child: Text(
                      header,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: HollowTypography.caption
                          .copyWith(color: hollow.textTertiary),
                    ),
                  ),
                  const HollowDivider(),
                  Padding(
                    padding: const EdgeInsets.all(HollowSpacing.xs),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        for (final item in items)
                          GifMenuRow(
                            item: item,
                            onTap: () {
                              dismiss();
                              item.onTap();
                            },
                          ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ],
    ),
  );

  overlay.insert(entry);
  OverlayHosts.register(entry, dismiss);
}

// Grid cell: a still thumbnail that swaps to the animated variant on hover or
// in the viewport. AnimatedGifImage handles reduce-motion.

class _GifCell extends ConsumerStatefulWidget {
  final gifs_api.GifItem item;
  final double width;
  final double height;
  final bool visible;
  final bool nearViewport;
  final bool picking;
  final bool enabled;
  final VoidCallback onTap;
  final List<GifMenuItem> Function(Offset globalPosition) actions;

  const _GifCell({
    super.key,
    required this.item,
    required this.width,
    required this.height,
    required this.visible,
    required this.nearViewport,
    required this.picking,
    required this.enabled,
    required this.onTap,
    required this.actions,
  });

  @override
  ConsumerState<_GifCell> createState() => _GifCellState();
}

class _GifCellState extends ConsumerState<_GifCell> {
  Uint8List? _still;
  Uint8List? _sm;
  bool _stillRequested = false;
  bool _smRequested = false;
  bool _hovering = false;

  static bool get _isMobile => Platform.isAndroid || Platform.isIOS;

  @override
  void initState() {
    super.initState();
    if (widget.nearViewport) _loadStill();
  }

  @override
  void didUpdateWidget(covariant _GifCell oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.item.id != widget.item.id) {
      _still = null;
      _sm = null;
      _stillRequested = false;
      _smRequested = false;
    }
    if (widget.nearViewport && !_stillRequested) _loadStill();
  }

  void _loadStill() {
    _stillRequested = true;
    final id = widget.item.id;
    GifThumbCache.instance.load(widget.item.stillUrl).then((bytes) {
      if (!mounted || widget.item.id != id || bytes == null) return;
      setState(() => _still = bytes);
    }).catchError((_) {});
  }

  void _loadSm() {
    if (_smRequested) return;
    _smRequested = true;
    final id = widget.item.id;
    GifThumbCache.instance.load(widget.item.smUrl).then((bytes) {
      if (!mounted || widget.item.id != id || bytes == null) return;
      setState(() => _sm = bytes);
    }).catchError((_) {});
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final focused = ref.watch(windowFocusedProvider);
    final isFavorite = ref.watch(
        gifLibraryProvider.select((l) => l.isFavorite(widget.item.id)));
    // Autoplay is bounded on three sides: only VISIBLE cells, not the preload
    // margin, only while the window is focused, and frozen under reduce-motion.
    // Off falls back to hover-to-play, which on mobile means stills only, since
    // the setting's real cost is data.
    final wantsAnim =
        focused && (ref.watch(gifAutoplayProvider) ? widget.visible : _hovering);
    if (wantsAnim) _loadSm();

    final image = _gif(hollow, widget.width, widget.height, animate: wantsAnim);

    final title = widget.item.title.trim();
    return MouseRegion(
      onEnter: (_) => setState(() => _hovering = true),
      onExit: (_) => setState(() => _hovering = false),
      child: ExpressionPreviewTarget(
        data: ExpressionPreviewData(
          label: title.isEmpty ? 'GIF' : title,
          media: (_) => _previewMedia(hollow),
        ),
        onSend: widget.enabled ? widget.onTap : null,
        actions: widget.actions,
        child: HollowPressable(
          onTap: widget.enabled ? widget.onTap : null,
          semanticLabel: title.isEmpty ? 'Insert GIF' : 'Insert GIF $title',
          borderRadius: BorderRadius.circular(hollow.radiusMd),
          padding: EdgeInsets.zero,
          child: ClipRRect(
            borderRadius: BorderRadius.circular(hollow.radiusMd),
            child: SizedBox(
              width: widget.width,
              height: widget.height,
              child: Stack(
                fit: StackFit.expand,
                children: [
                  image,
                  // Always visible once favourited, so the grid shows at a
                  // glance what is saved.
                  if (isFavorite || _hovering || _isMobile)
                    Positioned(
                      top: HollowSpacing.xxs,
                      right: HollowSpacing.xxs,
                      child: _star(hollow, isFavorite),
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
        ),
      ),
    );
  }

  /// The GIF at preview size: the animated variant, loading it if this cell
  /// had only its still, and the still meanwhile.
  Widget _previewMedia(HollowTheme hollow) {
    _loadSm();
    final aspect = (widget.item.w / widget.item.h).clamp(0.6, 2.5);
    final w = aspect >= 1
        ? kExpressionPreviewMedia
        : kExpressionPreviewMedia * aspect;
    return ClipRRect(
      borderRadius: BorderRadius.circular(hollow.radiusMd),
      child: _gif(hollow, w, w / aspect, animate: true),
    );
  }

  /// The animated variant when [animate] and it has loaded, else the still,
  /// else a placeholder of the same size.
  Widget _gif(HollowTheme hollow, double width, double height,
      {required bool animate}) {
    final sm = _sm;
    final still = _still;
    if (animate && sm != null) {
      return AnimatedGifImage(
        bytes: sm,
        width: width,
        height: height,
        fit: BoxFit.cover,
      );
    }
    if (still != null) {
      return Image.memory(
        still,
        width: width,
        height: height,
        fit: BoxFit.cover,
        gaplessPlayback: true,
        filterQuality: FilterQuality.medium,
        errorBuilder: (_, _, _) => Container(color: hollow.elevated),
      );
    }
    return Container(width: width, height: height, color: hollow.elevated);
  }

  Widget _star(HollowTheme hollow, bool isFavorite) {
    // Material's star pair, because neither Lucide nor Atlas ships a FILLED
    // star and filled-versus-outline is the whole signal here.
    return HollowPressable(
      onTap: () => ref
          .read(gifLibraryProvider.notifier)
          .toggleFavorite(widget.item),
      semanticLabel:
          isFavorite ? 'Remove GIF from favourites' : 'Add GIF to favourites',
      borderRadius: BorderRadius.circular(HollowRadius.pill),
      padding: EdgeInsets.zero,
      child: Container(
        width: 24,
        height: 24,
        decoration: BoxDecoration(
          color: HollowColors.mediaBlack.withValues(alpha: 0.45),
          shape: BoxShape.circle,
        ),
        child: Icon(
          isFavorite ? Icons.star_rounded : Icons.star_border_rounded,
          size: 16,
          color: isFavorite ? hollow.accent : HollowColors.onMedia,
        ),
      ),
    );
  }
}

/// An upload still converting: a quiet placeholder the size of a GIF.
class _ConvertingCell extends StatelessWidget {
  final double width;
  final double height;

  const _ConvertingCell({super.key, required this.width, required this.height});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      width: width,
      height: height,
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
      ),
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          const HollowSpinner(),
          const SizedBox(height: HollowSpacing.sm),
          Text('Converting',
              style:
                  HollowTypography.caption.copyWith(color: hollow.textSecondary)),
        ],
      ),
    );
  }
}

/// One of your own GIFs: a local blob drawn through the image gate
/// (`emoteBytesProvider`), never a URL.
class _OwnGifCell extends StatelessWidget {
  final String hash;
  final String name;
  final double width;
  final double height;
  final bool enabled;
  final VoidCallback onTap;
  final List<GifMenuItem> Function(Offset globalPosition) actions;

  const _OwnGifCell({
    super.key,
    required this.hash,
    required this.name,
    required this.width,
    required this.height,
    required this.enabled,
    required this.onTap,
    required this.actions,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final label = name.trim();
    Widget image(double w, double h) => ChatAssetImage(
          kind: 'g',
          hash: hash,
          aspect: w / h,
          width: w,
          height: h,
          borderRadius: BorderRadius.circular(hollow.radiusMd),
        );
    final previewW = width >= height
        ? kExpressionPreviewMedia
        : kExpressionPreviewMedia * width / height;
    return ExpressionPreviewTarget(
      data: ExpressionPreviewData(
        label: label.isEmpty ? 'GIF' : label,
        media: (_) => image(previewW, previewW * height / width),
      ),
      onSend: enabled ? onTap : null,
      actions: actions,
      child: HollowPressable(
        onTap: enabled ? onTap : null,
        semanticLabel: label.isEmpty ? 'Insert GIF' : 'Insert GIF $label',
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        padding: EdgeInsets.zero,
        child: image(width, height),
      ),
    );
  }
}
