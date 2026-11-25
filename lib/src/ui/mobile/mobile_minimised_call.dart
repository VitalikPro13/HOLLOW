import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/link_health_provider.dart';
import 'package:hollow/src/core/providers/lost_call_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/speaking_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/link_resilience.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/call/call_actions.dart';
import 'package:hollow/src/ui/call/call_link_marks.dart';
import 'package:hollow/src/ui/call/call_route.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/call/call_theme.dart';
import 'package:hollow/src/ui/call/speaking_ring.dart';
import 'package:hollow/src/ui/components/call_duration_text.dart';
import 'package:hollow/src/ui/components/drop_when_tight.dart';
import 'package:hollow/src/ui/components/first_that_fits.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/peer_id_text.dart';
import 'package:hollow/src/ui/components/server_avatar.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/shell/conference_actions.dart'
    show inActiveConferenceCall;
import 'package:hollow/src/ui/shell/voice_quick_controls.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The call you are in, minimised: who it is with, the timer, Mute and a red
/// Leave. Tapping it opens the call. Docked in the page's own column (the
/// shell above its status strips, a server page at its foot, a chat under its
/// header), so it never covers a row or a strip.
class MobileMinimisedCall extends ConsumerWidget {
  const MobileMinimisedCall({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final dm = ref.watch(callProvider.select((c) =>
        c.status != CallStatus.idle &&
        !(c.status == CallStatus.ringing &&
            c.direction == CallDirection.incoming)));
    final inRoom =
        ref.watch(voiceChannelProvider.select((s) => s.isInVoiceChannel));
    final lost = dm || inRoom ? null : ref.watch(lostCallProvider);
    final idle =
        ref.watch(callProvider.select((c) => c.status == CallStatus.idle));
    if (!dm && !inRoom && (lost == null || !idle)) {
      return const SizedBox.shrink();
    }

    final Widget bar = dm
        ? const _DmCallBar()
        : inRoom
            ? const _RoomCallBar()
            : _LostCallBar(lost: lost!);
    final hollow = HollowTheme.of(context);
    // A toast never covers it: the lost call's countdown is the point of it.
    return ToastKeepClear(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(HollowSpacing.md, HollowSpacing.xs,
            HollowSpacing.md, HollowSpacing.xs),
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: hollow.overlay,
            borderRadius: BorderRadius.circular(hollow.radiusXl),
            border: Border.all(color: hollow.border),
          ),
          // A host outside any Scaffold would hand it the app's fallback text
          // style (a yellow double underline).
          child: DefaultTextStyle(
            style: HollowTypography.label.copyWith(color: hollow.textPrimary),
            child: SizedBox(
                height: MobileCallMetrics.bar, child: _clampedText(bar)),
          ),
        ),
      ),
    );
  }
}

/// Fixed-height chrome: its two lines cap the text scale, as the dock does.
Widget _clampedText(Widget child) =>
    MediaQuery.withClampedTextScaling(maxScaleFactor: 1.3, child: child);

/// The second line's one height, whatever it holds (the timer, a word, a
/// badge), so the title above never moves when it changes.
class _SecondLine extends StatelessWidget {
  final Widget child;
  const _SecondLine({required this.child});

  @override
  Widget build(BuildContext context) {
    final painter = TextPainter(
      text: TextSpan(text: '0', style: DefaultTextStyle.of(context).style),
      textScaler: MediaQuery.textScalerOf(context),
      textDirection: TextDirection.ltr,
      maxLines: 1,
    )..layout();
    final text = painter.height;
    painter.dispose();
    final badge = HollowBadge.heightOf(context);
    return SizedBox(
      height: text > badge ? text : badge,
      child: Align(alignment: Alignment.centerLeft, child: child),
    );
  }
}

/// The shared row: the body that opens the call, then Mute and Leave.
class _CallBarRow extends StatelessWidget {
  final Widget leading;
  final String title;

  /// The person a DM call's [title] names, so an id fallback keeps its ending.
  final String? titlePeerId;

  /// Their chosen name colour, null = the neutral title.
  final NamePaint? titlePaint;
  final Widget subtitle;
  final String openLabel;
  final VoidCallback onOpen;
  final Widget mute;
  final Widget leave;

  const _CallBarRow({
    required this.leading,
    required this.title,
    this.titlePeerId,
    this.titlePaint,
    required this.subtitle,
    required this.openLabel,
    required this.onOpen,
    required this.mute,
    required this.leave,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Row(
      children: [
        Expanded(
          child: HollowPressable(
            onTap: onOpen,
            semanticLabel: openLabel,
            borderRadius: BorderRadius.circular(hollow.radiusXl),
            padding: const EdgeInsets.only(
                left: HollowSpacing.md, right: HollowSpacing.sm),
            child: SizedBox(
              height: MobileCallMetrics.bar,
              child: Row(
                children: [
                  leading,
                  const SizedBox(width: HollowSpacing.md),
                  Expanded(
                    child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        if (titlePeerId case final peerId?)
                          PeerNameText(
                            name: title,
                            peerId: peerId,
                            paint: titlePaint,
                            style: HollowTypography.label
                                .copyWith(color: hollow.textPrimary),
                          )
                        else
                          Text(
                            title,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: HollowTypography.label
                                .copyWith(color: hollow.textPrimary),
                          ),
                        DefaultTextStyle.merge(
                          style: HollowTypography.monoSmall.copyWith(
                            color: hollow.success,
                            fontFeatures: const [FontFeature.tabularFigures()],
                          ),
                          maxLines: 1,
                          child: _SecondLine(child: subtitle),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
        mute,
        const SizedBox(width: HollowSpacing.xs),
        leave,
        const SizedBox(width: HollowSpacing.sm),
      ],
    );
  }
}

/// A live call's second line: the timer, then what the link is doing (its
/// trouble, else its route). Short of room the trouble sheds its icon first,
/// then the timer, then ends in an ellipsis; it is never scaled. The route
/// goes whole before the timer does (the one place to drop it from the bar).
class _LiveLine extends StatelessWidget {
  final DateTime startedAt;
  final LinkHealth? trouble;
  final CallRouteSubject route;

  const _LiveLine({
    required this.startedAt,
    required this.trouble,
    required this.route,
  });

  @override
  Widget build(BuildContext context) {
    final timer = CallDurationText(startedAt: startedAt);
    return switch (trouble) {
      null => DropWhenTight(
          gap: HollowSpacing.sm,
          lead: timer,
          extra: CallRouteIndicator(route),
        ),
      final health => DropWhenTight(
          gap: HollowSpacing.sm,
          dropLead: true,
          lead: timer,
          // The timer stays or goes by the longest trouble word, so a link
          // flapping between two kinds of trouble never blinks it.
          extra: _AtLeast(
            width: _longestTrouble(context),
            child: FirstThatFits(children: [
              linkTroubleMark(health),
              linkTroubleMark(health, plain: true),
            ]),
          ),
        ),
    };
  }

  static double _longestTrouble(BuildContext context) => [
        for (final h in LinkHealth.values)
          if (h != LinkHealth.healthy)
            HollowBadge.plainWidthOf(
                context, LinkHealthSnapshot(health: h).label!),
      ].reduce((a, b) => a > b ? a : b);
}

/// Reports at least [width] as its minimum intrinsic width and lays [child]
/// out untouched: a parent deciding what fits beside it plans for [width].
class _AtLeast extends SingleChildRenderObjectWidget {
  final double width;
  const _AtLeast({required this.width, required super.child});

  @override
  _RenderAtLeast createRenderObject(BuildContext context) =>
      _RenderAtLeast(width);

  @override
  void updateRenderObject(BuildContext context, _RenderAtLeast renderObject) {
    renderObject.width = width;
  }
}

class _RenderAtLeast extends RenderProxyBox {
  _RenderAtLeast(this._width);

  double _width;
  set width(double value) {
    if (value == _width) return;
    _width = value;
    markNeedsLayout();
  }

  @override
  double computeMinIntrinsicWidth(double height) {
    final child = super.computeMinIntrinsicWidth(height);
    return child > _width ? child : _width;
  }
}

class _DmCallBar extends ConsumerWidget {
  const _DmCallBar();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final call = ref.watch(callProvider);
    final master = ref.watch(deviceLinkProvider).identityOf(call.peerId ?? '');
    final name = dmCallPeerName(ref, master);
    final ringingOut = call.status == CallStatus.ringing;
    final startedAt = call.startedAt;
    final health = ref.watch(callLinkHealthProvider.select((s) => s.health));
    final Widget subtitle = call.status == CallStatus.active && startedAt != null
        ? _LiveLine(
            startedAt: startedAt,
            trouble: health == LinkHealth.healthy ? null : health,
            route: DmCallRoute(name),
          )
        : Text(ringingOut ? 'Calling' : 'Connecting',
            style: TextStyle(color: hollow.textTertiary));
    final speaking = ref.watch(callSpeakingProvider.select((s) => s.remote)) &&
        !call.remoteMuted;
    return _CallBarRow(
      leading: SpeakingRing(
        speaking: speaking,
        color: callRingColor(hollow,
            isSelf: false,
            master: master,
            field: ref.watch(shownNameColorProvider(master))),
        radius: hollow.radiusMd,
        child: HollowAvatar(
            peerId: master, size: MobileCallMetrics.barAvatar, frameId: ''),
      ),
      title: name,
      titlePeerId: master,
      titlePaint: ref.chosenNamePaintOf(master, hollow),
      subtitle: subtitle,
      openLabel: 'Open the call with $name',
      onOpen: () =>
          openMobileDmCall(Navigator.of(context, rootNavigator: true), master),
      mute: CallMuteButton(
        muted: call.isMuted,
        size: MobileCallMetrics.touch,
        onPressed: ringingOut
            ? null
            : () => ref.read(callProvider.notifier).toggleMute(),
      ),
      leave: CallLeaveButton(
        label: ringingOut ? 'Cancel' : 'Leave the call',
        width: MobileCallMetrics.touch,
        height: MobileCallMetrics.touch,
        onPressed: () => leaveDmCall(context, ref),
      ),
    );
  }
}

/// A DM call the link ended, for a few seconds: who, "Connection lost" and
/// the seconds left. Nothing to press: the call is over.
class _LostCallBar extends ConsumerWidget {
  final LostCall lost;
  const _LostCallBar({required this.lost});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final master = lost.peerMaster;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.md),
      child: Row(
        children: [
          HollowAvatar(
              peerId: master, size: MobileCallMetrics.barAvatar, frameId: ''),
          const SizedBox(width: HollowSpacing.md),
          Expanded(
            child: PeerNameText(
              name: dmCallPeerName(ref, master),
              peerId: master,
              paint: ref.chosenNamePaintOf(master, hollow),
              style: HollowTypography.label.copyWith(color: hollow.textPrimary),
            ),
          ),
          const SizedBox(width: HollowSpacing.sm),
          lostCallMark(),
          const SizedBox(width: HollowSpacing.sm),
          LostCallCountdown(lost: lost),
        ],
      ),
    );
  }
}

class _RoomCallBar extends ConsumerWidget {
  const _RoomCallBar();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final vc = ref.watch(voiceChannelProvider);
    final serverId = vc.currentServerId ?? '';
    final channelId = vc.currentChannelId ?? '';
    final name = vc.currentChannelName ?? 'Voice';
    final conference = inActiveConferenceCall(ref);
    final server = conference
        ? null
        : ref.watch(keptServersProvider.select((s) => s[serverId]));
    final joinedAt = vc.joinedAt;
    final remote = vcRemoteParticipants(ref, vc, serverId, channelId);
    final trouble = ref.watch(
        vcLinkHealthProvider.select((legs) => roomLinkTrouble(remote, legs)));
    final links = ref.watch(deviceLinkProvider);
    final profiles = ref.watch(profileProvider);
    final me = ref.watch(identityProvider).peerId;
    final route = RoomCallRoute([
      for (final device in remote)
        (
          id: device,
          master: links.identityOf(device),
          name: displayNameFor(profiles, links.identityOf(device)),
        ),
    ], selfMaster: me);
    return _CallBarRow(
      leading: server == null
          ? const SizedBox.shrink()
          : ServerAvatar(
              serverId: serverId,
              name: server.name,
              size: MobileCallMetrics.barAvatar,
            ),
      title: name,
      subtitle: joinedAt == null
          ? const SizedBox.shrink()
          : _LiveLine(startedAt: joinedAt, trouble: trouble, route: route),
      openLabel: conference ? 'Open the meeting' : 'Open the room $name',
      onOpen: () => openMobileVoiceRoom(
        Navigator.of(context, rootNavigator: true),
        serverId: serverId,
        channelId: channelId,
        channelName: name,
      ),
      mute: CallMuteButton(
        muted: vc.isMuted,
        size: MobileCallMetrics.touch,
        onPressed: () => ref.read(voiceChannelProvider.notifier).toggleMute(),
      ),
      leave: CallLeaveButton(
        label: conference ? 'Leave the meeting' : 'Leave the room',
        width: MobileCallMetrics.touch,
        height: MobileCallMetrics.touch,
        // Through the conference-aware path, never a bare leaveChannel (B6).
        onPressed: () => leaveVoiceRoom(context, ref),
      ),
    );
  }
}

/// A DM docks this under its header while another of our devices is in the
/// call with this person: who, the timer, and nothing to press.
class MobileCallElsewhereBar extends ConsumerWidget {
  final String peerMaster;

  const MobileCallElsewhereBar({super.key, required this.peerMaster});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final elsewhere = ref.watch(callElsewhereProvider);
    if (elsewhere == null ||
        !elsewhere.isDmCall ||
        elsewhere.peer != peerMaster) {
      return const SizedBox.shrink();
    }
    final hollow = HollowTheme.of(context);
    final startedAt = elsewhere.startedAt;
    return Padding(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.md, HollowSpacing.xs, HollowSpacing.md, HollowSpacing.xs),
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: hollow.overlay,
          borderRadius: BorderRadius.circular(hollow.radiusXl),
          border: Border.all(color: hollow.border),
        ),
        child: SizedBox(
          height: MobileCallMetrics.bar,
          child: _clampedText(Semantics(
            container: true,
            label: 'In a call on another device',
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.md),
              child: Row(
                children: [
                  HollowAvatar(
                      peerId: peerMaster,
                      size: MobileCallMetrics.barAvatar,
                      frameId: ''),
                  const SizedBox(width: HollowSpacing.md),
                  Expanded(
                    child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text('In a call on another device',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: HollowTypography.label
                                .copyWith(color: hollow.textPrimary)),
                        DefaultTextStyle.merge(
                          style: HollowTypography.monoSmall.copyWith(
                            color: startedAt != null
                                ? hollow.success
                                : hollow.textTertiary,
                            fontFeatures: const [FontFeature.tabularFigures()],
                          ),
                          maxLines: 1,
                          child: startedAt != null
                              ? CallDurationText(startedAt: startedAt)
                              : const Text('Connecting'),
                        ),
                      ],
                    ),
                  ),
                  Icon(LucideIcons.lock,
                      size: 16,
                      color: hollow.textTertiary,
                      semanticLabel: 'Controls are on the other device'),
                ],
              ),
            ),
          )),
        ),
      ),
    );
  }
}
