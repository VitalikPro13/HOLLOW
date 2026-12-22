import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../../../core/friendly_error.dart';
import '../../../core/providers/gif_library_provider.dart';
import '../../../core/providers/own_gif_provider.dart';
import '../../../rust/api/own_gifs.dart' as own_gifs_api;
import '../../../theme/hollow_spacing.dart';
import '../../../theme/hollow_theme.dart';
import '../../../theme/hollow_typography.dart';
import '../../chat/emote_image.dart';
import '../../chat/own_gif_upload.dart';
import '../../components/hollow_button.dart';
import '../../components/hollow_dialog.dart';
import '../../components/hollow_empty_state.dart';
import '../../components/hollow_icon_button.dart';
import '../../components/hollow_list_row.dart';
import '../../components/hollow_menu.dart';
import '../../components/hollow_sheet.dart';
import '../../components/hollow_spinner.dart';
import '../../components/hollow_toast.dart';
import '../settings_kit.dart';
import 'reorder_grid.dart';

/// Your GIFs: uploads and GIFs kept from a chat, in your order, with their
/// private names. Upload GIFs takes several files at once.
class OwnGifsTab extends ConsumerWidget {
  const OwnGifsTab({super.key});

  Future<void> _rename(BuildContext context, WidgetRef ref,
      own_gifs_api.PersonalGif gif) async {
    await promptForName(
      context: context,
      title: 'Rename GIF',
      confirmLabel: 'Rename',
      initial: gif.name,
      allowEmpty: true,
      maxLength: ref.read(ownGifLimitsProvider).nameChars,
      description: 'Only you see this name.',
      onSubmit: (name) async {
        await own_gifs_api.renamePersonalGif(hash: gif.hash, name: name);
        ref.invalidate(personalGifsProvider);
      },
    );
  }

  Future<void> _remove(BuildContext context, WidgetRef ref, String hash) async {
    try {
      await own_gifs_api.removePersonalGif(hash: hash);
      ref.invalidate(personalGifsProvider);
    } catch (e) {
      if (context.mounted) {
        HollowToast.show(context,
            friendlyError(e, fallback: "Couldn't remove the GIF. Try again."),
            type: HollowToastType.error);
      }
    }
  }

  Future<void> _reorder(
      BuildContext context, WidgetRef ref, List<String> order) async {
    try {
      await own_gifs_api.reorderPersonalGifs(hashes: order);
      ref.invalidate(personalGifsProvider);
    } catch (e) {
      if (context.mounted) {
        HollowToast.show(context,
            friendlyError(e, fallback: "Couldn't change the order. Try again."),
            type: HollowToastType.error);
      }
    }
  }

  void _sheet(BuildContext context, WidgetRef ref,
      own_gifs_api.PersonalGif gif) {
    final hollow = HollowTheme.of(context);
    showHollowSheet<void>(
      context: context,
      builder: (sheet) {
        void run(VoidCallback action) {
          Navigator.of(sheet).pop();
          action();
        }

        return SafeArea(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              HollowListRow(
                touch: true,
                onTap: () => run(() => _rename(context, ref, gif)),
                leading: Icon(LucideIcons.pencil,
                    size: 20, color: hollow.textSecondary),
                title: 'Rename',
              ),
              HollowListRow(
                touch: true,
                onTap: () => run(() => _remove(context, ref, gif.hash)),
                leading:
                    Icon(LucideIcons.trash2, size: 20, color: hollow.error),
                title: 'Remove from my GIFs',
              ),
            ],
          ),
        );
      },
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final touch = SettingsDensity.touchOf(context);
    final async = ref.watch(personalGifsProvider);
    final limits = ref.watch(ownGifLimitsProvider);
    final converting = ref.watch(ownGifUploadsProvider);
    if (async.hasError && !async.hasValue) {
      return SettingsLoadFailed(
        title: "Your GIFs didn't load",
        onRetry: () => ref.invalidate(personalGifsProvider),
      );
    }
    final gifs = async.valueOrNull ?? const <own_gifs_api.PersonalGif>[];
    final full = gifs.length >= limits.maxGifs;

    return SettingsSection(
      title: 'Your GIFs',
      count: '${gifs.length} of ${limits.maxGifs}',
      action: HollowButton.ghost(
        icon: const Icon(LucideIcons.imagePlus, size: 14),
        onPressed: full ? null : () => uploadOwnGifs(context, several: true),
        loading: converting > 0,
        touch: touch,
        child: const Text('Upload GIFs'),
      ),
      children: [
        if (gifs.isEmpty && converting == 0)
          const HollowEmptyState(
            dense: true,
            title: 'No GIFs of your own yet',
            description: 'Upload one from your files, or save a GIF someone '
                'sent you.',
          )
        else ...[
          if (converting > 0) ...[
            const _ConvertingRow(),
            const SizedBox(height: HollowSpacing.sm),
          ],
          ReorderGrid(
            keys: [for (final g in gifs) g.hash],
            cellSize: touch ? null : 132,
            minCellsPerRow: touch ? 3 : 2,
            gap: HollowSpacing.sm,
            runGap: HollowSpacing.md,
            dragEnabled: !touch,
            onReorder: (order) => _reorder(context, ref, order),
            cellBuilder: (context, i, width) => _GifTile(
              gif: gifs[i],
              width: width,
              onMenu: touch
                  ? (_) => _sheet(context, ref, gifs[i])
                  : (anchor) => showHollowMenu(
                        context: context,
                        anchor: anchor,
                        builder: (_, _) => [
                          HollowMenuItem(
                            icon: LucideIcons.pencil,
                            label: 'Rename',
                            onTap: () => _rename(context, ref, gifs[i]),
                          ),
                          const HollowMenuDivider(),
                          HollowMenuItem(
                            icon: LucideIcons.trash2,
                            label: 'Remove from my GIFs',
                            isDanger: true,
                            onTap: () => _remove(context, ref, gifs[i].hash),
                          ),
                        ],
                      ),
            ),
          ),
        ],
        const SizedBox(height: HollowSpacing.sm),
        SettingsNote(touch
            ? 'Hold a GIF to rename or remove it. Only you see these names.'
            : 'Drag to change the order, or right-click a GIF to rename or '
                'remove it. Only you see these names.'),
      ],
    );
  }
}

class _ConvertingRow extends StatelessWidget {
  const _ConvertingRow();

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Row(
      children: [
        const HollowSpinner(),
        const SizedBox(width: HollowSpacing.sm),
        Text('Converting',
            style:
                HollowTypography.bodySmall.copyWith(color: hollow.textSecondary)),
      ],
    );
  }
}

/// One of your GIFs, cropped to a 4:3 tile, its private name below.
class _GifTile extends StatelessWidget {
  final own_gifs_api.PersonalGif gif;
  final double width;
  final void Function(Offset anchor) onMenu;

  const _GifTile(
      {required this.gif, required this.width, required this.onMenu});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final name = gif.name.trim();
    return ContextMenuTarget(
      onOpen: onMenu,
      longPressOnTouch: true,
      semanticLabel: name.isEmpty ? 'Actions for this GIF' : 'Actions for $name',
      child: SizedBox(
        width: width,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            ChatAssetImage(
              kind: 'g',
              hash: gif.hash,
              aspect: gif.w / gif.h,
              width: width,
              height: width * 0.75,
            ),
            const SizedBox(height: HollowSpacing.xs),
            Text(
              name.isEmpty ? 'No name' : name,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: HollowTypography.bodySmall.copyWith(
                  color: name.isEmpty ? hollow.textTertiary : hollow.textSecondary),
            ),
          ],
        ),
      ),
    );
  }
}

/// The favourite lists, moved out of the picker: the picker chooses a list
/// and makes a new one; renaming and deleting happen here.
class FavouriteListsSection extends ConsumerWidget {
  const FavouriteListsSection({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final touch = SettingsDensity.touchOf(context);
    final library = ref.watch(gifLibraryProvider);
    final notifier = ref.read(gifLibraryProvider.notifier);

    void options(GifCollection c, Offset anchor) {
      showHollowMenu(
        context: context,
        anchor: anchor,
        alignEnd: true,
        builder: (_, _) => [
          HollowMenuItem(
            icon: LucideIcons.pencil,
            label: 'Rename',
            onTap: () => promptForName(
              context: context,
              title: 'Rename list',
              confirmLabel: 'Rename',
              initial: c.name,
              maxLength: kMaxGifListNameLength,
              onSubmit: (name) => notifier.renameCollection(c.id, name),
            ),
          ),
          const HollowMenuDivider(),
          HollowMenuItem(
            icon: LucideIcons.trash2,
            label: 'Delete list',
            isDanger: true,
            onTap: () => showHollowConfirm(
              context: context,
              title: 'Delete “${c.name}”?',
              message: 'The GIFs stay in your favourites.',
              confirmLabel: 'Delete list',
              destructive: true,
              onConfirm: () async => notifier.deleteCollection(c.id),
            ),
          ),
        ],
      );
    }

    return SettingsSection(
      title: 'Favourite lists',
      subtitle: 'Lists sort the KLIPY GIFs you starred.',
      children: [
        if (library.collections.isEmpty)
          const HollowEmptyState(
            dense: true,
            title: 'No lists yet',
            description: 'Make one from Favourites in the GIF picker.',
          ),
        for (final c in library.collections)
          HollowListRow(
            key: ValueKey('list-${c.id}'),
            touch: touch,
            title: c.name,
            subtitle: c.gifIds.length == 1 ? '1 GIF' : '${c.gifIds.length} GIFs',
            trailing: Builder(
              builder: (b) => HollowIconButton(
                icon: LucideIcons.ellipsis,
                label: 'Options for ${c.name}',
                size: touch ? 44 : 32,
                onPressed: () {
                  final box = b.findRenderObject() as RenderBox;
                  options(c, box.localToGlobal(box.size.bottomRight(Offset.zero)));
                },
              ),
            ),
          ),
      ],
    );
  }
}
