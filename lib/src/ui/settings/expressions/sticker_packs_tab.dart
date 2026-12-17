import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../../../core/friendly_error.dart';
import '../../../core/providers/sticker_provider.dart';
import '../../../rust/api/stickers.dart' as stickers_api;
import '../../../theme/hollow_shadows.dart';
import '../../../theme/hollow_spacing.dart';
import '../../../theme/hollow_theme.dart';
import '../../../theme/hollow_typography.dart';
import '../../chat/emote_image.dart';
import '../../chat/expression_preview.dart';
import '../../chat/sticker_pack_actions.dart';
import '../../chat/sticker_picker.dart' show uploadStickerTo;
import '../../components/hollow_button.dart';
import '../../components/hollow_dialog.dart';
import '../../components/hollow_empty_state.dart';
import '../../components/hollow_icon_button.dart';
import '../../components/hollow_list_row.dart';
import '../../components/hollow_menu.dart';
import '../../components/hollow_sheet.dart';
import '../../components/hollow_toast.dart';
import '../../mobile/mobile_page_route.dart';
import '../../mobile/tabs/mobile_settings_tab.dart';
import '../settings_kit.dart';
import 'reorder_grid.dart';

String _packLabel(String pack) => pack.isEmpty ? 'Ungrouped' : pack;

/// Which of [hashes] would leave your stickers if they left [pack]: only out of
/// Ungrouped, since a named pack hands a sticker no other pack holds to
/// Ungrouped instead (Rust `remove_from_personal_sticker_pack`).
Set<String> stickersLeavingWith(String pack, Iterable<String> hashes,
    List<stickers_api.PersonalSticker> rows) {
  if (pack.isNotEmpty) return const {};
  return {
    for (final h in hashes)
      if (!rows.any((r) => r.hash == h && r.pack != pack)) h,
  };
}

/// Stickers in [pack] that no other pack holds: what deleting the pack takes.
int stickersOnlyIn(String pack, List<stickers_api.PersonalSticker> rows) => rows
    .where((r) =>
        r.pack == pack && !rows.any((o) => o.hash == r.hash && o.pack != pack))
    .length;

String _leaveLine(int n) => n == 1
    ? 'This sticker leaves your stickers.'
    : '$n stickers leave your stickers.';

/// Every pack, its rows and the person's order, read the way the picker does.
({List<String> packs, List<stickers_api.PersonalSticker> rows}) _vault(
    WidgetRef ref) {
  final rows = ref.watch(personalStickersProvider).valueOrNull ?? const [];
  return (
    packs: orderedStickerPacks(
      rows: rows,
      declared: ref.watch(stickerPacksProvider),
      order: ref.watch(stickerPackOrderProvider),
    ),
    rows: rows,
  );
}

/// Asks for a new pack's name and declares it. Duplicate names (any case) are
/// refused inside the prompt.
Future<String?> _promptNewPack(
    BuildContext context, WidgetRef ref, List<String> packs) {
  return promptForName(
    context: context,
    title: 'New pack',
    confirmLabel: 'Create',
    hintText: 'Pack name',
    maxLength: ref.read(stickerLimitsProvider).labelChars,
    validator: (name) => packs
            .any((p) => p.toLowerCase() == name.trim().toLowerCase())
        ? 'You already have a pack with that name'
        : null,
    onSubmit: (name) {
      if (!createStickerPack(ref, name, existing: packs)) {
        throw const FriendlyException(
            'You already have a pack with that name');
      }
    },
  );
}

Future<void> _promptRename(BuildContext context, WidgetRef ref, String pack,
    {ValueChanged<String>? onRenamed}) async {
  final to = await promptForName(
    context: context,
    title: 'Rename pack',
    confirmLabel: 'Rename',
    initial: pack,
    maxLength: ref.read(stickerLimitsProvider).labelChars,
    description: 'Renaming onto a pack you already have puts the two '
        'together.',
    onSubmit: (name) => renameStickerPack(ref, pack, name),
  );
  if (to != null && to.trim().isNotEmpty) onRenamed?.call(to.trim());
}

Future<bool> _confirmDelete(BuildContext context, WidgetRef ref, String pack) {
  final leaving = stickersOnlyIn(pack, _vault(ref).rows);
  return showHollowConfirm(
    context: context,
    title: 'Delete “$pack”?',
    message: '${leaving > 0 ? '${_leaveLine(leaving)} ' : ''}Stickers that '
        'are also in another pack stay there. Messages you already sent keep '
        'their stickers.',
    confirmLabel: 'Delete pack',
    destructive: true,
    onConfirm: () => deleteStickerPack(ref, pack),
  );
}

/// The Sticker packs tab: every pack in picker order, Ungrouped first and
/// fixed, each named pack with its options and a handle to drag it.
class StickerPacksTab extends ConsumerWidget {
  final ValueChanged<String> onOpen;

  const StickerPacksTab({super.key, required this.onOpen});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final touch = SettingsDensity.touchOf(context);
    final async = ref.watch(personalStickersProvider);
    final limits = ref.watch(stickerLimitsProvider);
    if (async.hasError && !async.hasValue) {
      return SettingsLoadFailed(
        title: "Your stickers didn't load",
        onRetry: () => ref.invalidate(personalStickersProvider),
      );
    }
    final (:packs, :rows) = _vault(ref);
    final named = packs.where((p) => p.isNotEmpty).toList();

    Widget cover(String pack) {
      // Ungrouped is no pack, so it never wears a sticker as its picture.
      final first =
          pack.isEmpty ? null : rows.where((s) => s.pack == pack).firstOrNull;
      final size = touch ? 48.0 : 40.0;
      return Container(
        width: size,
        height: size,
        padding: const EdgeInsets.all(HollowSpacing.xxs),
        decoration: BoxDecoration(
          color: hollow.elevated,
          borderRadius: BorderRadius.circular(hollow.radiusMd),
        ),
        child: first == null
            ? Icon(pack.isEmpty ? LucideIcons.inbox : LucideIcons.package,
                size: 16, color: hollow.textSecondary)
            : ChatAssetImage(
                kind: 's',
                hash: first.hash,
                aspect: first.w / first.h,
                width: size - HollowSpacing.xxs * 2,
                height: size - HollowSpacing.xxs * 2,
              ),
      );
    }

    String count(String pack) {
      final n = rows.where((s) => s.pack == pack).length;
      final stickers = n == 1 ? '1 sticker' : '$n stickers';
      return pack.isEmpty ? '$stickers in no pack' : stickers;
    }

    void options(String pack, Offset anchor) {
      showHollowMenu(
        context: context,
        anchor: anchor,
        alignEnd: true,
        builder: (_, _) => [
          HollowMenuItem(
            icon: LucideIcons.pencil,
            label: 'Rename',
            onTap: () => _promptRename(context, ref, pack),
          ),
          HollowMenuItem(
            icon: LucideIcons.fileDown,
            label: 'Save to file',
            onTap: () => saveStickerPackToFile(context, pack),
          ),
          const HollowMenuDivider(),
          HollowMenuItem(
            icon: LucideIcons.trash2,
            label: 'Delete pack',
            isDanger: true,
            onTap: () => _confirmDelete(context, ref, pack),
          ),
        ],
      );
    }

    Widget row(String pack, {int? reorderIndex}) => HollowListRow(
          key: ValueKey('pack-$pack'),
          touch: touch,
          onTap: () => onOpen(pack),
          semanticLabel: 'Open ${_packLabel(pack)}',
          leading: cover(pack),
          title: _packLabel(pack),
          subtitle: count(pack),
          trailing: reorderIndex == null
              ? null
              : Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Builder(
                      builder: (b) => HollowIconButton(
                        icon: LucideIcons.ellipsis,
                        label: 'Options for $pack',
                        size: touch ? 44 : 32,
                        onPressed: () {
                          final box = b.findRenderObject() as RenderBox;
                          options(pack,
                              box.localToGlobal(box.size.bottomRight(Offset.zero)));
                        },
                      ),
                    ),
                    const SizedBox(width: HollowSpacing.xs),
                    ReorderableDragStartListener(
                      index: reorderIndex,
                      child: Semantics(
                        container: true,
                        label: 'Drag to reorder $pack',
                        child: MouseRegion(
                          cursor: SystemMouseCursors.grab,
                          child: SizedBox.square(
                            dimension: touch ? 44 : 32,
                            child: Icon(LucideIcons.gripVertical,
                                size: 16, color: hollow.textTertiary),
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
        );

    return SettingsSection(
      title: 'Sticker packs',
      count: '${named.length} of ${limits.packs}',
      // A phone's header has no room for it beside the title and count.
      action: touch
          ? null
          : HollowButton.ghost(
              icon: const Icon(LucideIcons.packagePlus, size: 14),
              onPressed: () => addStickerPackFromFile(context, ref),
              child: const Text('Add pack from file'),
            ),
      children: [
        if (packs.isEmpty)
          const HollowEmptyState(
            dense: true,
            title: 'No sticker packs yet',
            description: 'Make one here, or add a pack someone sent you.',
          ),
        if (packs.contains('')) row(''),
        ReorderableListView.builder(
          shrinkWrap: true,
          physics: const NeverScrollableScrollPhysics(),
          // It never scrolls, and a clip would cut the rows' hover.
          clipBehavior: Clip.none,
          padding: EdgeInsets.zero,
          buildDefaultDragHandles: false,
          itemCount: named.length,
          proxyDecorator: (child, _, _) => _DragLift(touch: touch, child: child),
          onReorderItem: (from, to) {
            final next = [...named];
            final moved = next.removeAt(from);
            next.insert(to, moved);
            ref.read(stickerPackOrderProvider.notifier).setOrder(next);
          },
          itemBuilder: (_, i) => row(named[i], reorderIndex: i),
        ),
        HollowListRow(
          touch: touch,
          onTap: named.length >= limits.packs
              ? null
              : () => _promptNewPack(context, ref, packs),
          leading: SizedBox(
            width: touch ? 48 : 40,
            child: Icon(LucideIcons.plus, size: 16, color: hollow.textSecondary),
          ),
          title: 'New pack',
        ),
        if (touch)
          HollowListRow(
            touch: true,
            onTap: () => addStickerPackFromFile(context, ref),
            leading: SizedBox(
              width: 48,
              child: Icon(LucideIcons.packagePlus,
                  size: 16, color: hollow.textSecondary),
            ),
            title: 'Add pack from file',
          ),
        SettingsNote(touch
            ? 'Drag a pack by its handle to change its place in the picker. '
                'The picker shows each pack by its first sticker.'
            : 'Drag a pack to change its place in the picker. The picker '
                'shows each pack by its first sticker.'),
      ],
    );
  }
}

/// A row lifted while it is dragged: the hover surface and a floating shadow,
/// across the row's hover bleed.
class _DragLift extends StatelessWidget {
  final bool touch;
  final Widget child;
  const _DragLift({required this.touch, required this.child});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final bleed = HollowListRow.insetOf(touch: touch);
    return DefaultTextStyle(
      style: HollowTypography.body.copyWith(color: hollow.textPrimary),
      child: HollowBleed(
        horizontal: bleed,
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: hollow.hover,
            borderRadius: BorderRadius.circular(hollow.radiusMd),
            boxShadow: HollowShadows.float,
          ),
          child: Padding(
            padding: EdgeInsets.symmetric(horizontal: bleed),
            child: child,
          ),
        ),
      ),
    );
  }
}

/// A phone opens a pack as a page of its own, with Arrange in its bar: a hold
/// already opens a sticker's sheet, so dragging needs a mode.
void openPhoneStickerPack(BuildContext context, String pack) {
  Navigator.of(context).push(
    hollowMobileRoute(builder: (_) => _PhonePackPage(pack: pack)),
  );
}

class _PhonePackPage extends StatefulWidget {
  final String pack;
  const _PhonePackPage({required this.pack});

  @override
  State<_PhonePackPage> createState() => _PhonePackPageState();
}

class _PhonePackPageState extends State<_PhonePackPage> {
  late String _pack = widget.pack;
  bool _arranging = false;

  @override
  Widget build(BuildContext context) {
    return MobileSettingsSubPage(
      title: _packLabel(_pack),
      actions: HollowButton.ghost(
        onPressed: () => setState(() => _arranging = !_arranging),
        touch: true,
        child: Text(_arranging ? 'Done' : 'Arrange'),
      ),
      child: SettingsDensity(
        touch: true,
        child: SingleChildScrollView(
          padding: const EdgeInsets.fromLTRB(HollowSpacing.lg, HollowSpacing.sm,
              HollowSpacing.lg, HollowSpacing.xl),
          child: StickerPackDetail(
            pack: _pack,
            arranging: _arranging,
            onBack: () => Navigator.of(context).maybePop(),
            onRenamed: (to) => setState(() => _pack = to),
          ),
        ),
      ),
    );
  }
}

/// One pack: its stickers in order (the first is the pack's picture), Upload,
/// Select to move or remove many, Rename and Save to file, and Delete kept
/// apart at the foot.
class StickerPackDetail extends ConsumerStatefulWidget {
  final String pack;

  /// Phone only: the grid is in drag mode.
  final bool arranging;
  final VoidCallback onBack;
  final ValueChanged<String> onRenamed;

  const StickerPackDetail({
    super.key,
    required this.pack,
    required this.onBack,
    required this.onRenamed,
    this.arranging = false,
  });

  @override
  ConsumerState<StickerPackDetail> createState() => _StickerPackDetailState();
}

class _StickerPackDetailState extends ConsumerState<StickerPackDetail> {
  final Set<String> _selected = {};
  bool _selecting = false;
  bool _uploading = false;

  String get _pack => widget.pack;
  bool get _named => _pack.isNotEmpty;

  @override
  void didUpdateWidget(covariant StickerPackDetail old) {
    super.didUpdateWidget(old);
    if (old.pack != widget.pack || widget.arranging) {
      _selected.clear();
      _selecting = false;
    }
  }

  void _toast(Object e, String fallback) {
    if (!mounted) return;
    HollowToast.show(context, friendlyError(e, fallback: fallback),
        type: HollowToastType.error);
  }

  Future<void> _upload() async {
    if (_uploading) return;
    setState(() => _uploading = true);
    try {
      await uploadStickerTo(context, _pack);
    } finally {
      if (mounted) setState(() => _uploading = false);
    }
  }

  Future<void> _reorder(List<String> hashes) async {
    try {
      await stickers_api.reorderPersonalStickerPack(pack: _pack, hashes: hashes);
      ref.invalidate(personalStickersProvider);
    } catch (e) {
      _toast(e, "Couldn't change the order. Try again.");
    }
  }

  Future<void> _addTo(List<stickers_api.PersonalSticker> stickers, String pack,
      {bool move = false}) async {
    try {
      for (final s in stickers) {
        await stickers_api.addPersonalSticker(
          pack: pack,
          hash: s.hash,
          name: s.name,
          animated: s.animated,
          w: s.w,
          h: s.h,
          source: s.source,
        );
        if (move) {
          await stickers_api.removePersonalSticker(pack: _pack, hash: s.hash);
        }
      }
      ref.invalidate(personalStickersProvider);
      if (!mounted) return;
      setState(() {
        _selected.clear();
        _selecting = false;
      });
      final n = stickers.length;
      HollowToast.show(
          context,
          move
              ? (n == 1 ? 'Moved to “$pack”' : 'Moved $n to “$pack”')
              : 'Added to “$pack”',
          type: HollowToastType.success);
    } catch (e) {
      ref.invalidate(personalStickersProvider);
      _toast(e, "Couldn't add them to the pack. Try again.");
    }
  }

  /// Out of a named pack a sticker no other pack holds moves to Ungrouped;
  /// out of Ungrouped it leaves your stickers, so that asks first, with a count.
  Future<void> _removeFromPack(List<String> hashes,
      List<stickers_api.PersonalSticker> rows) async {
    final leaving = stickersLeavingWith(_pack, hashes, rows);
    if (leaving.isEmpty) {
      await _runRemove(hashes);
      return;
    }
    await showHollowConfirm(
      context: context,
      title: 'Remove from Ungrouped?',
      message: '${_leaveLine(leaving.length)} Messages you already sent keep '
          '${leaving.length == 1 ? 'it' : 'them'}.',
      confirmLabel: 'Remove',
      destructive: true,
      onConfirm: () => _runRemove(hashes, inDialog: true),
    );
  }

  /// [inDialog]: a failure is rethrown for the confirm to show, not toasted.
  Future<void> _runRemove(List<String> hashes, {bool inDialog = false}) async {
    final container = ProviderScope.containerOf(context, listen: false);
    try {
      final moved = await stickers_api.removeFromPersonalStickerPack(
          pack: _pack, hashes: hashes);
      container.invalidate(personalStickersProvider);
      if (!mounted) return;
      setState(() {
        _selected.clear();
        _selecting = false;
      });
      if (moved > 0) {
        HollowToast.show(
            context,
            moved == 1
                ? 'Moved to Ungrouped, since no other pack has it'
                : 'Moved $moved to Ungrouped, since no other pack has them',
            type: HollowToastType.success);
      }
    } catch (e) {
      container.invalidate(personalStickersProvider);
      if (inDialog) rethrow;
      _toast(e, "Couldn't remove them from the pack. Try again.");
    }
  }

  /// Out of EVERY pack, after a confirm: losing artwork in bulk is the mistake
  /// to avoid, so this is one sticker at a time.
  Future<void> _deleteEverywhere(stickers_api.PersonalSticker s,
      List<stickers_api.PersonalSticker> rows) {
    final packs = [
      for (final r in rows)
        if (r.hash == s.hash) r.pack,
    ];
    return showHollowConfirm(
      context: context,
      title: 'Delete this sticker everywhere?',
      message: packs.length > 1
          ? 'It leaves all ${packs.length} packs it is in. Messages you '
              'already sent keep it.'
          : 'Messages you already sent keep it.',
      confirmLabel: 'Delete',
      destructive: true,
      onConfirm: () async {
        for (final p in packs) {
          await stickers_api.removePersonalSticker(pack: p, hash: s.hash);
        }
        ref.invalidate(personalStickersProvider);
      },
    );
  }

  /// Packs a move or an add may go to: every named pack but this one.
  List<String> _targets(List<String> packs) =>
      packs.where((p) => p.isNotEmpty && p != _pack).toList();

  List<HollowMenuEntry> _stickerMenu(stickers_api.PersonalSticker s,
      List<stickers_api.PersonalSticker> inPack, List<String> packs,
      List<stickers_api.PersonalSticker> rows) {
    final targets = _targets(packs)
        .where((p) => !rows.any((r) => r.pack == p && r.hash == s.hash))
        .toList();
    return [
      if (_named && inPack.first.hash != s.hash)
        HollowMenuItem(
          icon: LucideIcons.star,
          label: 'Make it the pack picture',
          onTap: () => _reorder([s.hash]),
        ),
      if (targets.isNotEmpty)
        HollowMenuItem(
          icon: LucideIcons.folderPlus,
          label: 'Add to another pack',
          submenu: [
            for (final p in targets)
              HollowMenuItem(label: p, onTap: () => _addTo([s], p)),
          ],
        ),
      HollowMenuItem(
        icon: LucideIcons.folderMinus,
        label: 'Remove from “${_packLabel(_pack)}”',
        onTap: () => _removeFromPack([s.hash], rows),
      ),
      const HollowMenuDivider(),
      HollowMenuItem(
        icon: LucideIcons.trash2,
        label: 'Delete everywhere',
        isDanger: true,
        onTap: () => _deleteEverywhere(s, rows),
      ),
    ];
  }

  /// A phone's hold: the same actions as a sheet, the sticker at its top.
  void _stickerSheet(stickers_api.PersonalSticker s,
      List<stickers_api.PersonalSticker> inPack, List<String> packs,
      List<stickers_api.PersonalSticker> rows) {
    final hollow = HollowTheme.of(context);
    final targets = _targets(packs)
        .where((p) => !rows.any((r) => r.pack == p && r.hash == s.hash))
        .toList();
    showHollowSheet<void>(
      context: context,
      builder: (sheet) {
        void run(VoidCallback action) {
          Navigator.of(sheet).pop();
          action();
        }

        Widget item(IconData icon, String label, VoidCallback onTap,
                {bool danger = false}) =>
            HollowListRow(
              touch: true,
              onTap: () => run(onTap),
              leading: Icon(icon,
                  size: 20, color: danger ? hollow.error : hollow.textSecondary),
              title: label,
            );

        return SafeArea(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Padding(
                padding: const EdgeInsets.only(
                    left: HollowSpacing.lg,
                    right: HollowSpacing.lg,
                    bottom: HollowSpacing.sm),
                child: Row(
                  children: [
                    ChatAssetImage(
                        kind: 's',
                        hash: s.hash,
                        aspect: s.w / s.h,
                        width: 48,
                        height: 48),
                    const SizedBox(width: HollowSpacing.md),
                    Expanded(
                      child: Text(s.name.isEmpty ? 'Sticker' : s.name,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: HollowTypography.subheading
                              .copyWith(color: hollow.textPrimary)),
                    ),
                  ],
                ),
              ),
              if (_named && inPack.first.hash != s.hash)
                item(LucideIcons.star, 'Make it the pack picture',
                    () => _reorder([s.hash])),
              if (targets.isNotEmpty)
                item(LucideIcons.folderPlus, 'Add to another pack',
                    () => _pickPack(targets, (p) => _addTo([s], p))),
              item(LucideIcons.folderMinus,
                  'Remove from “${_packLabel(_pack)}”',
                  () => _removeFromPack([s.hash], rows)),
              item(LucideIcons.trash2, 'Delete everywhere',
                  () => _deleteEverywhere(s, rows),
                  danger: true),
            ],
          ),
        );
      },
    );
  }

  /// A phone's pack choice, as a sheet of its own.
  void _pickPack(List<String> targets, ValueChanged<String> onPick) {
    final hollow = HollowTheme.of(context);
    showHollowSheet<void>(
      context: context,
      builder: (sheet) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            for (final p in targets)
              HollowListRow(
                touch: true,
                onTap: () {
                  Navigator.of(sheet).pop();
                  onPick(p);
                },
                leading: Icon(LucideIcons.folder,
                    size: 20, color: hollow.textSecondary),
                title: p,
              ),
          ],
        ),
      ),
    );
  }

  void _moveSelected(Offset anchor, List<String> packs,
      List<stickers_api.PersonalSticker> inPack) {
    final chosen = inPack.where((s) => _selected.contains(s.hash)).toList();
    final targets = _targets(packs);
    if (targets.isEmpty) {
      HollowToast.show(context, 'Make another pack first');
      return;
    }
    if (SettingsDensity.touchOf(context)) {
      _pickPack(targets, (p) => _addTo(chosen, p, move: true));
      return;
    }
    showHollowMenu(
      context: context,
      anchor: anchor,
      builder: (_, _) => [
        const HollowMenuSection('Move to pack'),
        for (final p in targets)
          HollowMenuItem(
              icon: LucideIcons.folder,
              label: p,
              onTap: () => _addTo(chosen, p, move: true)),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final touch = SettingsDensity.touchOf(context);
    final limits = ref.watch(stickerLimitsProvider);
    final (:packs, :rows) = _vault(ref);
    final inPack = stickersInPack(rows, _pack);
    final selecting = _selecting && !widget.arranging;

    Widget bar() {
      Widget ghost(IconData icon, String label, VoidCallback? onPressed,
              {bool loading = false}) =>
          Builder(
            builder: (b) => HollowButton.ghost(
              icon: Icon(icon, size: 14),
              onPressed: onPressed,
              loading: loading,
              touch: touch,
              child: Text(label),
            ),
          );
      if (selecting) {
        return Wrap(
          spacing: HollowSpacing.sm,
          runSpacing: HollowSpacing.sm,
          children: [
            Builder(
              builder: (b) => HollowButton.ghost(
                icon: const Icon(LucideIcons.folderInput, size: 14),
                touch: touch,
                onPressed: _selected.isEmpty
                    ? null
                    : () {
                        final box = b.findRenderObject() as RenderBox;
                        _moveSelected(
                            box.localToGlobal(box.size.bottomLeft(Offset.zero)),
                            packs,
                            inPack);
                      },
                child: const Text('Move to pack'),
              ),
            ),
            ghost(LucideIcons.folderMinus, 'Remove from “${_packLabel(_pack)}”',
                _selected.isEmpty
                    ? null
                    : () => _removeFromPack([..._selected], rows)),
            ghost(LucideIcons.x, 'Cancel', () => setState(() {
                  _selected.clear();
                  _selecting = false;
                })),
          ],
        );
      }
      return Wrap(
        spacing: HollowSpacing.sm,
        runSpacing: HollowSpacing.sm,
        children: [
          ghost(LucideIcons.imagePlus, 'Upload',
              inPack.length >= limits.perPack ? null : _upload,
              loading: _uploading),
          if (inPack.isNotEmpty)
            ghost(LucideIcons.squareCheck, 'Select',
                () => setState(() => _selecting = true)),
          if (_named && touch)
            Builder(
              builder: (b) => HollowIconButton(
                icon: LucideIcons.ellipsis,
                label: 'More pack actions',
                size: 44,
                onPressed: () {
                  final box = b.findRenderObject() as RenderBox;
                  showHollowMenu(
                    context: context,
                    anchor: box.localToGlobal(box.size.bottomRight(Offset.zero)),
                    alignEnd: true,
                    builder: (_, _) => [
                      HollowMenuItem(
                        icon: LucideIcons.pencil,
                        label: 'Rename',
                        onTap: () => _promptRename(context, ref, _pack,
                            onRenamed: widget.onRenamed),
                      ),
                      HollowMenuItem(
                        icon: LucideIcons.fileDown,
                        label: 'Save to file',
                        onTap: () => saveStickerPackToFile(context, _pack),
                      ),
                    ],
                  );
                },
              ),
            )
          else if (_named) ...[
            ghost(LucideIcons.pencil, 'Rename', () => _promptRename(
                context, ref, _pack,
                onRenamed: widget.onRenamed)),
            ghost(LucideIcons.fileDown, 'Save to file',
                inPack.isEmpty ? null : () => saveStickerPackToFile(context, _pack)),
          ],
        ],
      );
    }

    final grid = inPack.isEmpty
        ? const HollowEmptyState(
            dense: true,
            title: 'This pack is empty',
            description: 'Upload a sticker into it, or add one from another '
                'pack.',
          )
        : ReorderGrid(
            keys: [for (final s in inPack) s.hash],
            cellSize: touch ? null : 88,
            minCellsPerRow: touch ? 4 : 3,
            dragEnabled: !touch || widget.arranging,
            onReorder: _reorder,
            cellBuilder: (context, i, side) {
              final s = inPack[i];
              final picked = _selected.contains(s.hash);
              return _StickerTile(
                sticker: s,
                side: side,
                cover: _named && i == 0 && !selecting,
                selected: picked,
                arranging: widget.arranging,
                onTap: selecting
                    ? () => setState(() =>
                        picked ? _selected.remove(s.hash) : _selected.add(s.hash))
                    : null,
                onMenu: selecting || widget.arranging
                    ? null
                    : touch
                        ? (_) => _stickerSheet(s, inPack, packs, rows)
                        : (anchor) => showHollowMenu(
                              context: context,
                              anchor: anchor,
                              builder: (_, _) =>
                                  _stickerMenu(s, inPack, packs, rows),
                            ),
              );
            },
          );

    // Ungrouped is no pack, so it has no picture to explain.
    final picture =
        _named ? ' The picker shows the pack by its first sticker.' : '';
    final note = touch
        ? (widget.arranging
            ? 'Drag to change the order. Tap Done when it looks right.'
            : 'Tap a sticker to see it larger, or hold it to move or remove '
                'it.$picture')
        : 'Click a sticker to see it larger, or drag it to change the order. '
            'Right-click to move or remove it.$picture';

    return SettingsPage(
      children: [
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (!touch) ...[
              Align(
                alignment: Alignment.centerLeft,
                // The button's own padding would push its arrow off the
                // title's edge.
                child: Transform.translate(
                  offset: const Offset(-HollowSpacing.md - HollowSpacing.xs, 0),
                  child: HollowButton.ghost(
                    icon: const Icon(LucideIcons.arrowLeft, size: 14),
                    onPressed: widget.onBack,
                    compact: true,
                    child: const Text('Sticker packs'),
                  ),
                ),
              ),
              const SizedBox(height: HollowSpacing.sm),
              Text(_packLabel(_pack),
                  style: HollowTypography.heading
                      .copyWith(color: hollow.textPrimary)),
              const SizedBox(height: HollowSpacing.xl),
            ],
            SettingsSection(
              title: selecting ? '${_selected.length} selected' : 'Stickers',
              count: selecting ? null : '${inPack.length} of ${limits.perPack}',
              children: [
                if (!widget.arranging) ...[
                  bar(),
                  const SizedBox(height: HollowSpacing.md),
                ],
                grid,
                const SizedBox(height: HollowSpacing.sm),
                SettingsNote(note),
              ],
            ),
          ],
        ),
        if (_named && !selecting && !widget.arranging)
          SettingsSection(
            title: 'Delete this pack',
            children: [
              SettingsRow(
                title: 'Delete “$_pack”',
                subtitle: 'Stickers that are also in another pack stay there.',
                trailing: HollowButton.outline(
                  danger: true,
                  touch: touch,
                  onPressed: () async {
                    final gone = await _confirmDelete(context, ref, _pack);
                    if (gone) widget.onBack();
                  },
                  child: const Text('Delete pack'),
                ),
              ),
            ],
          ),
      ],
    );
  }
}

/// One sticker in a pack's grid: the pack's picture marked with a star, a
/// check while selected, a grip while arranging. A tap shows it larger, or
/// does [onTap] while there is one.
class _StickerTile extends StatelessWidget {
  final stickers_api.PersonalSticker sticker;
  final double side;
  final bool cover;
  final bool selected;
  final bool arranging;
  final VoidCallback? onTap;
  final void Function(Offset anchor)? onMenu;

  const _StickerTile({
    required this.sticker,
    required this.side,
    required this.cover,
    required this.selected,
    required this.arranging,
    required this.onTap,
    required this.onMenu,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final inner = side - HollowSpacing.xs * 2;
    final aspect = sticker.w / sticker.h;
    final (w, h) = aspect >= 1 ? (inner, inner / aspect) : (inner * aspect, inner);
    final label = sticker.name.isEmpty ? 'Sticker' : sticker.name;
    Widget tile = Container(
      width: side,
      height: side,
      padding: const EdgeInsets.all(HollowSpacing.xs),
      decoration: BoxDecoration(
        color: selected ? hollow.accentMuted : hollow.elevated,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
      ),
      child: Stack(
        children: [
          Center(
            child: ChatAssetImage(
                kind: 's', hash: sticker.hash, aspect: aspect, width: w, height: h),
          ),
          if (selected)
            Positioned(
              right: 0,
              top: 0,
              child: Container(
                decoration:
                    BoxDecoration(color: hollow.accent, shape: BoxShape.circle),
                padding: const EdgeInsets.all(HollowSpacing.xxs),
                child: Icon(LucideIcons.check, size: 14, color: hollow.textOnAccent),
              ),
            ),
          if (arranging)
            Positioned(
              right: 0,
              bottom: 0,
              child: Icon(LucideIcons.gripVertical,
                  size: 16, color: hollow.textTertiary),
            ),
          if (cover)
            Positioned(
              left: 0,
              top: 0,
              child: Icon(LucideIcons.star, size: 14, color: hollow.textSecondary),
            ),
        ],
      ),
    );
    final tap = onTap;
    if (tap != null) {
      tile = GestureDetector(
        onTap: tap,
        behavior: HitTestBehavior.opaque,
        child: tile,
      );
    } else {
      final pixels = Size(sticker.w.toDouble(), sticker.h.toDouble());
      tile = ExpressionPreviewTarget.onTap(
        data: ExpressionPreviewData(
          label: label,
          pixels: pixels,
          media: (ctx) {
            final box = expressionPreviewBox(ctx, pixels);
            return ChatAssetImage(
                kind: 's',
                hash: sticker.hash,
                aspect: aspect,
                width: box.width,
                height: box.height);
          },
        ),
        child: tile,
      );
    }
    final menu = onMenu;
    if (menu != null) {
      tile = ContextMenuTarget(
        onOpen: menu,
        longPressOnTouch: true,
        semanticLabel: 'Actions for $label',
        child: tile,
      );
    }
    return Semantics(
      container: true,
      label: cover ? '$label, the pack picture' : label,
      selected: selected,
      button: true,
      onTapHint: tap == null ? 'show it larger' : null,
      child: tile,
    );
  }
}
