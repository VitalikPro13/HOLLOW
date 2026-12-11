import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The widest the offer card grows in a wide chat, like a message card.
const double _kCardMaxWidth = 520;

/// A friend's storage node offer, in the DM above the composer until it is
/// answered (shown once: the answer, ours or a sibling's, takes it away).
/// Until Accept nothing of theirs is fetched from the node.
class NodeOfferCard extends ConsumerStatefulWidget {
  /// The DM's peer, device or master.
  final String peerId;
  final bool touch;

  const NodeOfferCard({super.key, required this.peerId, this.touch = false});

  @override
  ConsumerState<NodeOfferCard> createState() => _NodeOfferCardState();
}

class _NodeOfferCardState extends ConsumerState<NodeOfferCard> {
  /// The answer being sent: true = accept, false = not now.
  bool? _sending;

  Future<void> _answer(String owner, bool accept) async {
    setState(() => _sending = accept);
    try {
      await ref.read(nodeActionsProvider).answerOffer(owner, accept);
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
    if (!ref.watch(storageNodeUiProvider)) return const SizedBox.shrink();
    final master = ref.watch(deviceLinkProvider).identityOf(widget.peerId);
    final offer = ref.watch(nodeOfferViewProvider(master));
    if (offer == null) return const SizedBox.shrink();
    final hollow = HollowTheme.of(context);
    final name = displayNameForPeer(
        ref.watch(profileProvider.select((p) => p[master])), master);
    final touch = widget.touch;
    return Padding(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.lg, HollowSpacing.sm, HollowSpacing.lg, HollowSpacing.sm),
      child: Align(
        alignment: Alignment.centerLeft,
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: _kCardMaxWidth),
          child: Semantics(
            container: true,
            liveRegion: true,
            child: Container(
              key: const ValueKey('node-offer-card'),
              padding: const EdgeInsets.all(HollowSpacing.lg),
              decoration: BoxDecoration(
                color: hollow.elevated,
                borderRadius: BorderRadius.circular(hollow.radiusLg),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    nodeOfferTitle(name),
                    style: (touch
                            ? HollowTypography.subheading
                            : HollowTypography.label)
                        .copyWith(color: hollow.textPrimary),
                  ),
                  const SizedBox(height: HollowSpacing.xs),
                  Text(
                    nodeOfferBody(name),
                    style: (touch
                            ? HollowTypography.body
                            : HollowTypography.bodySmall)
                        .copyWith(color: hollow.textSecondary),
                  ),
                  const SizedBox(height: HollowSpacing.sm),
                  Text(
                    offer.host,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: HollowTypography.monoSmall
                        .copyWith(color: hollow.textTertiary),
                  ),
                  const SizedBox(height: HollowSpacing.md),
                  Row(
                    mainAxisAlignment: MainAxisAlignment.end,
                    children: [
                      HollowButton.ghost(
                        compact: !touch,
                        touch: touch,
                        loading: _sending == false,
                        onPressed: _sending != null
                            ? null
                            : () => _answer(offer.owner, false),
                        child: const Text(kNodeOfferNotNow),
                      ),
                      const SizedBox(width: HollowSpacing.sm),
                      HollowButton.filled(
                        compact: !touch,
                        touch: touch,
                        loading: _sending == true,
                        onPressed: _sending != null
                            ? null
                            : () => _answer(offer.owner, true),
                        child: const Text(kNodeOfferAccept),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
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
