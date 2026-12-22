import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/core/providers/call_delay_provider.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/call/call_route.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_section_header.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/name_text.dart';

/// A call's delay estimate and whose voice it describes. In a voice room
/// [master] is set: the figure is the slowest leg's, titled with that name.
typedef CallDelay = ({DelayEstimate estimate, String whose, String? master});

/// The voice room's delay: the slowest leg's, since the one link running late is what
/// makes people talk over each other, and an average would hide it.
/// [peers] name the legs as the route badge does; our own other device is
/// "your other device".
CallDelay? roomCallDelay(
  Map<String, NetworkDelay> legs,
  List<RoomRoutePeer> peers, {
  String? selfMaster,
  required double? chainMs,
  required TargetPlatform platform,
}) {
  DelayEstimate? worst;
  RoomRoutePeer? who;
  for (final p in peers) {
    final e = estimateDelay(legs[p.id], chainMs: chainMs, platform: platform);
    if (e == null) continue;
    if (worst != null && e.totalMs <= worst.totalMs) continue;
    worst = e;
    who = p;
  }
  if (worst == null) return null;
  return (
    estimate: worst,
    whose: who!.master == selfMaster ? 'your other device' : who.name,
    master: who.master,
  );
}

/// The delay for [subject], null until a leg has measured its round trip.
CallDelay? callDelayOf(WidgetRef ref, CallRouteSubject subject) {
  switch (subject) {
    case DmCallRoute(:final peerName):
      final e = ref.watch(callDelayEstimateProvider);
      return e == null ? null : (estimate: e, whose: peerName, master: null);
    case RoomCallRoute(:final peers, :final selfMaster):
      return roomCallDelay(ref.watch(vcNetworkDelayProvider), peers,
          selfMaster: selfMaster,
          chainMs: ref.watch(captureChainDelayProvider),
          platform: ref.watch(delayPlatformProvider));
  }
}

/// A row's value while its term is not known: a mark, not a phrase.
const kDelayUnknown = '?';

String _measured(double v) {
  final ms = v.round();
  return ms == 0 ? '<1 ms' : '$ms ms';
}

String _fixed(double v) =>
    v == v.roundToDouble() ? '${v.round()} ms' : '$v ms';

/// The badge's word: the total, or a floor ("85+ ms") while a term is unknown.
String delayBadgeLabel(DelayEstimate e) =>
    e.complete ? '${e.shownMs} ms' : '${e.shownMs}+ ms';

/// One row of the breakdown; [value] is null while the term is unknown.
typedef DelayTerm = ({String label, String? value});

/// The breakdown, one row per term and the total last. The measured rows are
/// whole ms, so the rows add up to the total.
List<DelayTerm> delayTerms(DelayEstimate e) => [
      (label: 'Network', value: _measured(e.networkMs)),
      (
        label: 'Jitter buffer',
        value: e.jitterMs == null ? null : _measured(e.jitterMs!),
      ),
      (
        label: 'Voice processing',
        value: e.processingMs == null ? null : _measured(e.processingMs!),
      ),
      (label: 'Opus packets', value: _fixed(e.opusMs)),
      (label: 'Sound devices', value: _fixed(e.deviceMs)),
      (label: 'Total', value: delayBadgeLabel(e)),
    ];

String _spoken(String? value) => value == null
    ? 'unknown'
    : value
        .replaceAll('<1 ms', 'under 1 millisecond')
        .replaceAll('+ ms', ' or more milliseconds')
        .replaceAll(' ms', ' milliseconds');

/// The screen reader's whole readout in one sentence.
String delaySpoken(CallDelay d) {
  final rows = delayTerms(d.estimate);
  final total = rows.removeLast();
  return 'Delay ${_spoken(total.value)}'
      '${d.master == null ? '' : ', slowest ${d.whose}'}. '
      '${rows.map((t) => '${t.label} ${_spoken(t.value)}').join(', ')}.';
}

/// Both good bands are green, the calmer green for good but not best.
HollowBadgeKind delayBadgeKind(DelayLevel level) => switch (level) {
      DelayLevel.ideal => HollowBadgeKind.success,
      DelayLevel.acceptable => HollowBadgeKind.successSoft,
      DelayLevel.noticeable => HollowBadgeKind.warning,
      DelayLevel.awkward => HollowBadgeKind.error,
    };

/// The breakdown as two columns, label left, value right in tabular figures,
/// under the slowest person's name in a voice room. [dense] for the hover
/// card; otherwise phone sheet rows that take the full width.
class DelayRows extends ConsumerWidget {
  final CallDelay delay;
  final bool dense;

  const DelayRows(this.delay, {super.key, this.dense = false});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final base = dense ? HollowTypography.caption : HollowTypography.bodyTouch;
    final label = base.copyWith(color: hollow.textSecondary);
    final value = base.copyWith(
      color: hollow.textPrimary,
      fontFeatures: const [FontFeature.tabularFigures()],
    );
    // Rows sit 12 apart on a phone (the dense list stop), tight on hover.
    final gap = dense ? HollowSpacing.xxs : HollowSpacing.md;
    final master = delay.master;
    final terms = delayTerms(delay.estimate);
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (master != null)
          Padding(
            padding: EdgeInsets.only(
                bottom: dense ? HollowSpacing.xs : HollowSpacing.sm),
            child: NameText(
              delay.whose,
              paint: ref.chosenNamePaintOf(master, hollow) ??
                  NamePaint([hollow.textPrimary]),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: base.copyWith(fontWeight: FontWeight.w600),
            ),
          ),
        if (dense)
          // Hover card: two columns sized to their content.
          Table(
            columnWidths: const {
              0: IntrinsicColumnWidth(),
              1: IntrinsicColumnWidth(),
            },
            children: [
              for (final (i, t) in terms.indexed)
                TableRow(children: [
                  Padding(
                    padding: i == terms.length - 1
                        ? EdgeInsets.zero
                        : EdgeInsets.only(bottom: gap),
                    child: Text(t.label, style: label),
                  ),
                  Padding(
                    padding: const EdgeInsets.only(left: HollowSpacing.lg),
                    child: Text(t.value ?? kDelayUnknown,
                        textAlign: TextAlign.right, style: value),
                  ),
                ]),
            ],
          )
        else
          LayoutBuilder(builder: (context, box) {
            final scaler = MediaQuery.textScalerOf(context);
            double widthOf(String text, TextStyle style) {
              final p = TextPainter(
                text: TextSpan(text: text, style: style),
                textScaler: scaler,
                textDirection: TextDirection.ltr,
                maxLines: 1,
              )..layout();
              final w = p.width;
              p.dispose();
              return w;
            }

            final badge = delayBadgeLabel(delay.estimate);
            var labels = 0.0;
            var values = HollowBadge.plainWidthOf(context, badge);
            for (final t in terms) {
              labels = math.max(labels, widthOf(t.label, label));
              values = math.max(values, widthOf(t.value ?? kDelayUnknown, value));
            }
            // One decision for every row, so the list reads as one: side by
            // side while the widest of each fits, else every value under its
            // label, never a label broken mid-word.
            final beside = labels + HollowSpacing.md + values <= box.maxWidth;
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                for (final (i, t) in terms.indexed)
                  Padding(
                    padding: i == terms.length - 1
                        ? EdgeInsets.zero
                        : EdgeInsets.only(bottom: gap),
                    child: _SheetRow(
                      beside: beside,
                      label: Text(t.label, style: label),
                      // The total is the badge itself: the figure shows once
                      // on the sheet, in its band colour.
                      value: i == terms.length - 1
                          ? HollowBadge(badge,
                              kind: delayBadgeKind(delay.estimate.level))
                          : Text(t.value ?? kDelayUnknown, style: value),
                    ),
                  ),
              ],
            );
          }),
      ],
    );
  }
}

class _SheetRow extends StatelessWidget {
  final bool beside;
  final Widget label;
  final Widget value;

  const _SheetRow(
      {required this.beside, required this.label, required this.value});

  @override
  Widget build(BuildContext context) => beside
      ? Row(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: [
            Expanded(child: label),
            const SizedBox(width: HollowSpacing.md),
            value,
          ],
        )
      : Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [label, Align(alignment: Alignment.centerRight, child: value)],
        );
}

/// The delay as a small badge, coloured by its band, with the breakdown on
/// hover. The number itself carries the verdict, so the colour is never alone.
class CallDelayReadout extends StatelessWidget {
  final CallDelay delay;

  const CallDelayReadout(this.delay, {super.key});

  @override
  Widget build(BuildContext context) {
    final spoken = delaySpoken(delay);
    return HollowTooltip(
      message: spoken,
      // Every watchdog sample moves the figure; the tooltip follows it.
      live: true,
      content: DelayRows(delay, dense: true),
      child: Semantics(
        container: true,
        label: spoken,
        excludeSemantics: true,
        child: HollowBadge(delayBadgeLabel(delay.estimate),
            kind: delayBadgeKind(delay.estimate.level)),
      ),
    );
  }
}

/// The phone's call details: the route and the delay breakdown, what the
/// desktop shows on hover (phones get no long-press tooltips).
Future<void> showCallDetailsSheet(
        BuildContext context, CallRouteSubject subject) =>
    showHollowSheet<void>(
      context: context,
      builder: (_) => SafeArea(child: CallDetailsSheet(subject)),
    );

class CallDetailsSheet extends ConsumerWidget {
  final CallRouteSubject subject;

  const CallDetailsSheet(this.subject, {super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final words = routeWordsOf(ref, subject);
    final delay = callDelayOf(ref, subject);
    final quiet = HollowTypography.bodySmall.copyWith(color: hollow.textSecondary);

    return SingleChildScrollView(
      padding: const EdgeInsets.only(bottom: HollowSpacing.lg),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const HollowSheetTitle('Call details'),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.lg),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (words == null && delay == null)
                  Text('Details show once the call has connected.', style: quiet),
                if (words != null) ...[
                  const HollowSectionHeader('Connection', dense: true),
                  Row(children: [HollowBadge(words.label)]),
                  const SizedBox(height: HollowSpacing.xs),
                  Text(words.tip, style: quiet),
                ],
                if (words != null && delay != null)
                  const SizedBox(height: HollowSpacing.lg),
                if (delay != null) ...[
                  const HollowSectionHeader('Delay', dense: true),
                  Semantics(
                    container: true,
                    label: delaySpoken(delay),
                    excludeSemantics: true,
                    child: DelayRows(delay),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}
