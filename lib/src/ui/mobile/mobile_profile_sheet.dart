import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/showcase_board.dart';
import 'package:hollow/src/core/providers/banner_provider.dart';
import 'package:hollow/src/core/providers/profile_anim_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/ui/components/hollow_section_header.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/profile_backdrop.dart';
import 'package:hollow/src/ui/components/profile_identity_column.dart';
import 'package:hollow/src/ui/components/showcase_blocks.dart';
import 'package:hollow/src/ui/dialogs/showcase_editor.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';

/// The profile on a phone: the same identity column as the desktop dialog at
/// touch density, Message right under who this is, then About, then the
/// showcase's boards stacked, left first.
void showMobileProfileSheet(
  BuildContext context, {
  required String peerId,
  String? role,
  List<crdt_api.LabelFfi>? labels,
  String? serverId,
}) {
  showHollowSheet(
    context: context,
    scrollControlled: true,
    // The handle rides over the banner, so the art meets the sheet's top.
    handle: false,
    maxHeightFactor: kSheetTallHeightFactor,
    builder: (_) => MobileProfileSheet(
      peerId: peerId,
      role: role,
      labels: labels,
      serverId: serverId,
    ),
  );
}

class MobileProfileSheet extends StatelessWidget {
  final String peerId;
  final String? role;
  final List<crdt_api.LabelFfi>? labels;
  final String? serverId;

  const MobileProfileSheet({
    super.key,
    required this.peerId,
    this.role,
    this.labels,
    this.serverId,
  });

  Widget _bar(Color color) => Container(
    width: 32,
    height: 4,
    decoration: BoxDecoration(
      color: color,
      borderRadius: BorderRadius.circular(HollowRadius.pill),
    ),
  );

  void _openChat(BuildContext context, WidgetRef ref) {
    final nav = Navigator.of(context, rootNavigator: true);
    final container = ProviderScope.containerOf(context, listen: false);
    Navigator.of(context).pop();
    ref.read(selectedPeerProvider.notifier).state = peerId;
    nav
        .push(
          hollowMobileRoute(
            settings: const RouteSettings(name: MobileChatRoute.routeName),
            builder: (_) => MobileChatRoute(peerId: peerId),
          ),
        )
        .then((_) {
          // The sheet is gone by now, so this uses the captured container rather
          // than `ref`.
          if (container.read(selectedPeerProvider) == peerId) {
            container.read(selectedPeerProvider.notifier).state = null;
          }
        });
  }

  void _editProfile(BuildContext context) {
    final nav = Navigator.of(context, rootNavigator: true).context;
    Navigator.of(context).pop();
    openMobileProfileSettings(nav);
  }

  @override
  Widget build(BuildContext context) => ProfileBackdropScope(
    peerId: peerId,
    serverId: serverId,
    child: Consumer(builder: (context, ref, _) => _body(context, ref)),
  );

  Widget _body(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final board = ShowcaseBoard.decode(
      ref.watch(profileProvider.select((p) => p[peerId]?.showcaseBoard)),
    );
    final showNode = ref.watch(nodeLinkShownProvider(
        ref.watch(deviceLinkProvider).identityOf(peerId)));
    final hasBanner =
        (watchAnimatedBanner(ref, peerId) ??
                ref.watch(bannerProvider(peerId)).valueOrNull)
            ?.isNotEmpty ??
        false;

    final framed = ProfileBackdrop.on(context);
    return ProfileBackdropFill(child: SafeArea(
      top: false,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final width = constraints.maxWidth.isFinite
              ? constraints.maxWidth
              : MediaQuery.sizeOf(context).width;
          return Stack(
            children: [
              SingleChildScrollView(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    ProfileIdentityColumn(
                      peerId: peerId,
                      role: role,
                      labels: labels,
                      serverId: serverId,
                      density: ProfileCardDensity.touch,
                      width: width,
                      dismissHost: () => Navigator.of(context).pop(),
                      onMessage: () => _openChat(context, ref),
                      onEditProfile: () => _editProfile(context),
                      onEditShowcase: () =>
                          showShowcaseEditorDialog(context),
                      aboveAbout: showNode
                          ? Column(
                              crossAxisAlignment: CrossAxisAlignment.stretch,
                              children: [
                                const HollowSectionHeader(kNodeLinkSection,
                                    dense: true),
                                NodeLinkSummary(peerId: peerId, touch: true),
                              ],
                            )
                          : null,
                    ),
                    if (!board.isEmpty)
                      Padding(
                        padding: framed
                            ? const EdgeInsets.only(
                                left: HollowSpacing.md,
                                right: HollowSpacing.md,
                                bottom: HollowSpacing.md,
                              )
                            : const EdgeInsets.fromLTRB(
                                HollowSpacing.lg,
                                HollowSpacing.sm,
                                HollowSpacing.lg,
                                HollowSpacing.xxl,
                              ),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            if (!framed) ...[
                              const HollowDivider(),
                              const SizedBox(height: HollowSpacing.xl),
                            ],
                            ShowcaseBoardView(
                              peerId: peerId,
                              board: board,
                              columns: 1,
                            ),
                          ],
                        ),
                      ),
                  ],
                ),
              ),
              // Opaque to hits, so a drag that starts on the handle moves the
              // sheet instead of scrolling the profile under it.
              Positioned(
                top: 0,
                left: 0,
                right: 0,
                height: HollowSpacing.xl,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  child: Center(
                    child: framed
                        // Solid: a picture can be anything, so a bare bar could
                        // vanish in it.
                        ? Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: HollowSpacing.sm,
                              vertical: HollowSpacing.xs,
                            ),
                            decoration: BoxDecoration(
                              color: hollow.overlay,
                              border: Border.all(color: hollow.border),
                              borderRadius: BorderRadius.circular(
                                HollowRadius.pill,
                              ),
                            ),
                            child: _bar(hollow.textTertiary),
                          )
                        : _bar(
                            hasBanner
                                // Over the banner art, a picture, not a surface.
                                ? HollowColors.onMedia.withValues(alpha: 0.7)
                                : hollow.border,
                          ),
                  ),
                ),
              ),
            ],
          );
        },
      ),
    ));
  }
}
