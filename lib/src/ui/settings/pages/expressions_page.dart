import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../../core/build_variant.dart';
import '../../../core/providers/emote_provider.dart';
import '../../../core/providers/gif_library_provider.dart';
import '../../../core/providers/own_gif_provider.dart';
import '../../../core/providers/settings_place_provider.dart';
import '../../../core/providers/sticker_provider.dart';
import '../../../theme/hollow_spacing.dart';
import '../../components/hollow_chip_tabs.dart';
import '../settings_kit.dart';
import '../expressions/emotes_tab.dart';
import '../expressions/gifs_tab.dart';
import '../expressions/sticker_packs_tab.dart';

/// The page title, also the rail and search label.
const kExpressionsTitle = 'Stickers, GIFs & emotes';

/// Below this width the tab row drops its count hints.
const double kExpressionsTabCountsMinWidth = 360;

/// Settings > Stickers, GIFs & emotes: everything you collect to send, kept
/// on this device. The pickers pick and send; this page orders, renames,
/// deletes, imports and saves. Desktop and phone share it; a phone opens a
/// pack as a page of its own.
class ExpressionsSettingsPage extends ConsumerStatefulWidget {
  const ExpressionsSettingsPage({super.key});

  @override
  ConsumerState<ExpressionsSettingsPage> createState() =>
      _ExpressionsSettingsPageState();
}

class _ExpressionsSettingsPageState
    extends ConsumerState<ExpressionsSettingsPage> {
  /// The pack open on desktop; null = the pack list.
  String? _openPack;

  @override
  Widget build(BuildContext context) {
    // The rail opening this page again goes back to its first screen.
    ref.listen(settingsPageOpenedProvider, (_, _) {
      if (_openPack != null) setState(() => _openPack = null);
    });
    final touch = SettingsDensity.touchOf(context);
    final open = _openPack;
    if (open != null && !touch) {
      return StickerPackDetail(
        pack: open,
        onBack: () => setState(() => _openPack = null),
        onRenamed: (to) => setState(() => _openPack = to),
      );
    }

    final tab = ref.watch(expressionsTabProvider);
    final packCount = orderedStickerPacks(
      rows: ref.watch(personalStickersProvider).valueOrNull ?? const [],
      declared: ref.watch(stickerPacksProvider),
      order: ref.watch(stickerPackOrderProvider),
    ).where((p) => p.isNotEmpty).length;
    final gifCount = ref.watch(personalGifsProvider).valueOrNull?.length;
    final emoteCount = ref.watch(personalEmotesProvider).valueOrNull?.length;

    // A small phone keeps the three tabs on one line: each section repeats
    // its own count, so the hints are the first thing to go.
    final counts = MediaQuery.sizeOf(context).width >= kExpressionsTabCountsMinWidth;

    final Widget body = switch (tab) {
      ExpressionsTab.stickers => StickerPacksTab(
          onOpen: (pack) => touch
              ? openPhoneStickerPack(context, pack)
              : setState(() => _openPack = pack),
        ),
      ExpressionsTab.gifs => const OwnGifsTab(),
      ExpressionsTab.emotes => const PersonalEmotesTab(),
    };

    return SettingsPage(
      title: kExpressionsTitle,
      intro: 'Everything here works in every chat and stays on this device. '
          'Save a pack to a file to keep a copy.',
      children: [
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            HollowChipTabs<ExpressionsTab>(
              selected: tab,
              expand: touch,
              onSelected: (t) =>
                  ref.read(expressionsTabProvider.notifier).state = t,
              tabs: [
                HollowChipTab(
                    value: ExpressionsTab.stickers,
                    label: 'Stickers',
                    hint: counts ? '$packCount' : null),
                HollowChipTab(
                    value: ExpressionsTab.gifs,
                    label: 'GIFs',
                    hint: counts && gifCount != null ? '$gifCount' : null),
                HollowChipTab(
                    value: ExpressionsTab.emotes,
                    label: 'Emotes',
                    hint: counts && emoteCount != null ? '$emoteCount' : null),
              ],
            ),
            const SizedBox(height: HollowSpacing.xl),
            body,
          ],
        ),
        // The GIF tab's second big section sits below a hairline of its own.
        // Lists sort KLIPY favourites, which only the online search can add.
        if (tab == ExpressionsTab.gifs &&
            (ref.watch(onlineCatalogsProvider) ||
                ref.watch(gifLibraryProvider.select((l) =>
                    l.favorites.isNotEmpty || l.collections.isNotEmpty))))
          const FavouriteListsSection(),
      ],
    );
  }
}
