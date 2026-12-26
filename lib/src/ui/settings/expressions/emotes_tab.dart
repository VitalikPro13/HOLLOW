import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'package:hollow/src/core/build_variant.dart';
import '../../../core/friendly_error.dart';
import '../../../core/providers/emote_provider.dart';
import '../../../core/providers/identity_provider.dart';
import '../../../rust/api/emotes.dart' as emotes_api;
import '../../chat/emoji_picker.dart' show pickAndNameEmote, promptEmoteName;
import '../../chat/emote_image.dart';
import '../../components/hollow_button.dart';
import '../../components/hollow_empty_state.dart';
import '../../components/hollow_icon_button.dart';
import '../../components/hollow_list_row.dart';
import '../../components/hollow_menu.dart';
import '../../components/hollow_toast.dart';
import '../settings_kit.dart';

/// Your emotes: typed by `:name:`, so they keep no order. A rename is a new
/// name for future messages; old messages keep the token they carry, which
/// draws by its hash.
class PersonalEmotesTab extends ConsumerStatefulWidget {
  const PersonalEmotesTab({super.key});

  @override
  ConsumerState<PersonalEmotesTab> createState() => _PersonalEmotesTabState();
}

class _PersonalEmotesTabState extends ConsumerState<PersonalEmotesTab> {
  bool _uploading = false;

  void _fail(Object e, String fallback) {
    if (!mounted) return;
    HollowToast.show(context, friendlyError(e, fallback: fallback),
        type: HollowToastType.error);
  }

  Future<void> _upload() async {
    if (_uploading) return;
    setState(() => _uploading = true);
    try {
      final named = await pickAndNameEmote(context);
      if (named == null) return;
      await emotes_api.addPersonalEmote(
        name: named.name,
        hash: named.processed.hash,
        animated: named.processed.animated,
        source: 'upload',
      );
      ref.invalidate(personalEmotesProvider);
    } catch (e) {
      _fail(e, "Couldn't add the emote. Try again.");
    } finally {
      if (mounted) setState(() => _uploading = false);
    }
  }

  Future<void> _rename(emotes_api.PersonalEmote emote) async {
    final name =
        await promptEmoteName(context, hash: emote.hash, initial: emote.name);
    if (name == null || name.isEmpty || name == emote.name) return;
    try {
      await emotes_api.addPersonalEmote(
        name: name,
        hash: emote.hash,
        animated: emote.animated,
        source: emote.source,
      );
      await emotes_api.removePersonalEmote(name: emote.name);
      ref.invalidate(personalEmotesProvider);
    } catch (e) {
      ref.invalidate(personalEmotesProvider);
      _fail(e, "Couldn't rename the emote. Try again.");
    }
  }

  Future<void> _remove(emotes_api.PersonalEmote emote) async {
    try {
      await emotes_api.removePersonalEmote(name: emote.name);
      ref.invalidate(personalEmotesProvider);
    } catch (e) {
      _fail(e, "Couldn't remove the emote. Try again.");
    }
  }

  @override
  Widget build(BuildContext context) {
    final touch = SettingsDensity.touchOf(context);
    final async = ref.watch(personalEmotesProvider);
    if (async.hasError && !async.hasValue) {
      return SettingsLoadFailed(
        title: "Your emotes didn't load",
        onRetry: () => ref.invalidate(personalEmotesProvider),
      );
    }
    final emotes = async.valueOrNull ?? const <emotes_api.PersonalEmote>[];
    // An emote added on another of your devices may still be on its way, and
    // only your own devices hold it.
    final me = ref.watch(identityProvider.select((s) => s.peerId));

    final section = SettingsSection(
      title: 'Your emotes',
      count: '${emotes.length}',
      action: HollowButton.ghost(
        icon: const Icon(LucideIcons.imagePlus, size: 14),
        onPressed: _upload,
        loading: _uploading,
        touch: touch,
        child: const Text('Upload emote'),
      ),
      children: [
        if (emotes.isEmpty)
          HollowEmptyState(
            dense: true,
            title: 'No emotes of your own yet',
            description: ref.watch(onlineCatalogsProvider)
                ? 'Upload one, or add some from the FFZ tab in the '
                    'emoji picker.'
                : 'Upload one and it shows up in the emoji picker.',
          ),
        for (final e in emotes)
          HollowListRow(
            key: ValueKey('emote-${e.name}'),
            touch: touch,
            leading: EmoteImage(name: e.name, hash: e.hash, size: touch ? 32 : 28),
            title: ':${e.name}:',
            trailing: Builder(
              builder: (b) => HollowIconButton(
                icon: LucideIcons.ellipsis,
                label: 'Options for ${e.name}',
                size: touch ? 44 : 32,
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
                        onTap: () => _rename(e),
                      ),
                      const HollowMenuDivider(),
                      HollowMenuItem(
                        icon: LucideIcons.trash2,
                        label: 'Remove from my emotes',
                        isDanger: true,
                        onTap: () => _remove(e),
                      ),
                    ],
                  );
                },
              ),
            ),
          ),
        const SettingsNote('Renaming changes what you type. Messages you '
            'already sent keep the old name.'),
      ],
    );
    if (me == null || me.isEmpty) return section;
    return EmoteScope(peerHint: me, child: section);
  }
}
