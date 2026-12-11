import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/chat/message_row.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart' show isTouchForm;
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The widest the note's text runs in a wide chat, like a message.
const double _kNoteMaxWidth = 520;

/// A friend's storage node offer as Hollow's note in the DM timeline, placed
/// at the offer's time. Until Accept nothing of theirs is fetched from the
/// node; once answered, it says so and the profile is where it changes.
class NodeOfferNote extends ConsumerStatefulWidget {
  final NodeOfferView note;

  const NodeOfferNote({super.key, required this.note});

  @override
  ConsumerState<NodeOfferNote> createState() => _NodeOfferNoteState();
}

class _NodeOfferNoteState extends ConsumerState<NodeOfferNote> {
  /// The answer being sent: true = accept, false = not now.
  bool? _sending;

  Future<void> _answer(bool accept) async {
    setState(() => _sending = accept);
    try {
      await ref.read(nodeActionsProvider).answerOffer(widget.note.owner, accept);
    } catch (e) {
      if (mounted) {
        HollowToast.show(context, friendlyError(e),
            type: HollowToastType.error);
      }
    } finally {
      if (mounted) setState(() => _sending = null);
    }
  }

  @override
  Widget build(BuildContext context) {
    final note = widget.note;
    final hollow = HollowTheme.of(context);
    final name = displayNameForPeer(
        ref.watch(profileProvider.select((p) => p[note.owner])), note.owner);
    final touch = isTouchForm;
    final text = (touch ? HollowTypography.bodyTouch : HollowTypography.body)
        .copyWith(color: hollow.textPrimary);
    final quiet = (touch ? HollowTypography.body : HollowTypography.bodySmall)
        .copyWith(color: hollow.textSecondary);
    final answer = switch (note.state) {
      'accepted' => kNodeOfferAccepted,
      'declined' => kNodeOfferDeclined,
      _ => null,
    };
    return HollowNoteRow(
      timestamp: note.at,
      semanticLabel: [
        nodeOfferTitle(name),
        nodeOfferBody(name),
        ?answer,
      ].join(' '),
      body: ConstrainedBox(
        key: const ValueKey('node-offer-note'),
        constraints: const BoxConstraints(maxWidth: _kNoteMaxWidth),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            ExcludeSemantics(
              child: Text('${nodeOfferTitle(name)}. ${nodeOfferBody(name)}',
                  style: text),
            ),
            const SizedBox(height: HollowSpacing.xs),
            ExcludeSemantics(
              child: Text(
                note.host,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: HollowTypography.monoSmall
                    .copyWith(color: hollow.textTertiary),
              ),
            ),
            const SizedBox(height: HollowSpacing.sm),
            if (answer != null)
              ExcludeSemantics(child: Text(answer, style: quiet))
            else
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  HollowButton.ghost(
                    compact: !touch,
                    touch: touch,
                    loading: _sending == false,
                    onPressed: _sending != null ? null : () => _answer(false),
                    child: const Text(kNodeOfferNotNow),
                  ),
                  const SizedBox(width: HollowSpacing.sm),
                  HollowButton.outline(
                    compact: !touch,
                    touch: touch,
                    loading: _sending == true,
                    onPressed: _sending != null ? null : () => _answer(true),
                    child: const Text(kNodeOfferAccept),
                  ),
                ],
              ),
          ],
        ),
      ),
    );
  }
}

/// F10: the friend says it answered an offer our identity never made. Their
/// word only, so the copy says they reported it; pinned above the messages
/// until dismissed, like the other alerts about a contact.
class NodeForeignOfferNotice extends ConsumerWidget {
  final String peerId;
  final bool touch;

  const NodeForeignOfferNotice(
      {super.key, required this.peerId, this.touch = false});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (!ref.watch(storageNodeUiProvider)) return const SizedBox.shrink();
    final master = ref.watch(deviceLinkProvider).identityOf(peerId);
    if (!ref.watch(nodeForeignOfferProvider(master))) {
      return const SizedBox.shrink();
    }
    final hollow = HollowTheme.of(context);
    final name = displayNameForPeer(
        ref.watch(profileProvider.select((p) => p[master])), master);
    final style = (touch ? HollowTypography.body : HollowTypography.bodySmall)
        .copyWith(color: hollow.textPrimary);
    final scaler = MediaQuery.textScalerOf(context);
    return Semantics(
      container: true,
      liveRegion: true,
      child: Container(
        key: const ValueKey('node-foreign-offer-notice'),
        width: double.infinity,
        padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.lg, vertical: HollowSpacing.sm),
        decoration: BoxDecoration(
          color: hollow.noticeSurface(hollow.warning),
          border: Border(bottom: BorderSide(color: hollow.border)),
        ),
        child: Row(
          children: [
            SizedBox(
              height: scaler.scale(style.fontSize!) * style.height!,
              child: Center(
                widthFactor: 1,
                child: Icon(LucideIcons.triangleAlert,
                    size: scaler.scale(16), color: hollow.warning),
              ),
            ),
            const SizedBox(width: HollowSpacing.sm),
            Expanded(child: Text(nodeForeignOfferText(name), style: style)),
            const SizedBox(width: HollowSpacing.md),
            HollowButton.ghost(
              compact: !touch,
              touch: touch,
              onPressed: () => ref
                  .read(nodeActionsProvider)
                  .dismissForeignOffer(master)
                  .catchError((_) {}),
              child: const Text(kNodeForeignDismiss),
            ),
          ],
        ),
      ),
    );
  }
}
