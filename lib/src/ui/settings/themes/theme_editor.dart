import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_color_picker.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:hollow/src/ui/settings/themes/theme_code_dialogs.dart';
import 'package:hollow/src/ui/settings/themes/theme_sample.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Opens the editor on [saved], or on a new theme that starts from the one in
/// use: a dialog on a computer, a page on a phone.
void openThemeEditor(BuildContext context, {SavedTheme? saved}) {
  if (SettingsDensity.touchOf(context)) {
    Navigator.of(context).push(
        hollowMobileRoute(builder: (_) => ThemeEditorPage(saved: saved)));
    return;
  }
  showHollowDialog<void>(
    context: context,
    builder: (_) => ThemeEditorDialog(saved: saved),
  );
}

extension on ThemeRole {
  String get label => switch (this) {
        ThemeRole.background => 'Background',
        ThemeRole.panels => 'Panels',
        ThemeRole.text => 'Text',
        ThemeRole.accent => 'Accent',
      };

  String get where => switch (this) {
        ThemeRole.background => 'Chats and pages',
        ThemeRole.panels => 'Sidebars, menus and dialogs',
        ThemeRole.text => 'Messages and names of things',
        ThemeRole.accent => 'Buttons, links and unread counts',
      };
}

/// An edit under way. It lives in the editor alone: the app keeps its theme
/// and nothing is written until Save.
class _Draft extends ChangeNotifier {
  final TextEditingController name;
  final String _startName;
  final ThemePicks _start;
  ThemePicks _picks;
  DerivedTheme _derived;

  _Draft(String startName, ThemePicks start)
      : name = TextEditingController(text: startName),
        _startName = startName,
        _start = start,
        _picks = start,
        _derived = deriveTheme(start) {
    name.addListener(notifyListeners);
  }

  ThemePicks get picks => _picks;
  DerivedTheme get derived => _derived;
  bool get dirty => _picks != _start || name.text != _startName;

  void set(ThemeRole role, Color color) {
    _picks = _picks.withRole(role, color);
    _derived = deriveTheme(_picks);
    notifyListeners();
  }

  @override
  void dispose() {
    name.dispose();
    super.dispose();
  }
}

/// What the dialog and the page share: the draft, saving it, and asking before
/// a changed one is thrown away.
mixin _ThemeEditing<T extends ConsumerStatefulWidget> on ConsumerState<T> {
  SavedTheme? get saved;

  late final _Draft draft = _Draft(
    saved?.name ?? kDefaultThemeName,
    saved?.picks ?? ThemePicks.drawnBy(ref.read(themeInUseProvider).hollow),
  );

  String get title => saved == null ? 'New theme' : 'Edit theme';

  /// Saved or discarded: the next pop goes through.
  bool _leaving = false;

  @override
  void dispose() {
    draft.dispose();
    super.dispose();
  }

  Future<void> save() {
    final notifier = ref.read(customThemesProvider.notifier);
    final theme = saved;
    return theme == null
        ? notifier.add(draft.name.text, draft.picks)
        : notifier.update(theme.id, draft.name.text, draft.picks);
  }

  void leave() {
    if (!mounted) return;
    setState(() => _leaving = true);
    Navigator.of(context).pop();
  }

  Future<void> _askToLeave() async {
    final discard = await showHollowConfirm(
      context: context,
      title: 'Discard your changes?',
      message: saved == null
          ? "The new theme won't be saved."
          : '${saved!.name} stays as it was.',
      confirmLabel: 'Discard',
      destructive: true,
    );
    if (discard) leave();
  }

  /// [child] behind the one question every way out asks: Cancel, back, a
  /// swipe, Escape and a press beside the dialog.
  Widget guarded({required bool saving, required Widget child}) =>
      ListenableBuilder(
        listenable: draft,
        builder: (context, child) => PopScope(
          canPop: _leaving || (!draft.dirty && !saving),
          onPopInvokedWithResult: (didPop, _) {
            if (!didPop && !saving) _askToLeave();
          },
          child: child!,
        ),
        child: child,
      );
}

class ThemeEditorDialog extends ConsumerStatefulWidget {
  final SavedTheme? saved;

  const ThemeEditorDialog({super.key, this.saved});

  @override
  ConsumerState<ThemeEditorDialog> createState() => _ThemeEditorDialogState();
}

class _ThemeEditorDialogState extends ConsumerState<ThemeEditorDialog>
    with _ThemeEditing, HollowDialogAction {
  ThemeRole _role = ThemeRole.background;

  @override
  SavedTheme? get saved => widget.saved;

  Future<void> _save() async {
    final done = await runDialogAction(save,
        fallback: "Couldn't save the theme. Try again.");
    if (done) leave();
  }

  @override
  Widget build(BuildContext context) {
    return guarded(
      saving: actionRunning,
      child: HollowDialog(
        title: title,
        width: 880,
        scrollable: false,
        error: actionError,
        content: ConstrainedBox(
          // One height whatever the notes say: a dialog that grew under a
          // drag would move the colour field away from the pointer.
          constraints: const BoxConstraints(maxHeight: 560),
          child: LayoutBuilder(builder: (context, constraints) {
            final height = constraints.maxHeight;
            final controls = _controls(context);
            Widget sample(double height) => ListenableBuilder(
                  listenable: draft,
                  builder: (_, _) =>
                      ThemeSample(theme: draft.derived, height: height),
                );
            if (constraints.maxWidth < _sideBySide) {
              return SizedBox(
                height: height,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    sample(math.min(200, height * 0.4)),
                    const SizedBox(height: HollowSpacing.lg),
                    Expanded(child: controls),
                  ],
                ),
              );
            }
            return SizedBox(
              height: height,
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  SizedBox(width: _controlsWidth, child: controls),
                  const SizedBox(width: HollowSpacing.xl),
                  Expanded(child: sample(height)),
                ],
              ),
            );
          }),
        ),
        leadingActions: [
          HollowButton.ghost(
            onPressed: actionRunning
                ? null
                : () => showShareTheme(context, _nameOr(draft), draft.picks),
            child: const Text('Share'),
          ),
        ],
        actions: [
          HollowButton.ghost(
            onPressed: actionRunning
                ? null
                : () => Navigator.of(context).maybePop(),
            child: const Text('Cancel'),
          ),
          HollowButton.filled(
            onPressed: _save,
            loading: actionRunning,
            child: const Text('Save'),
          ),
        ],
      ),
    );
  }

  /// The name, then the four colours; the open one carries the picker.
  Widget _controls(BuildContext context) {
    const bleed = HollowSpacing.md;
    return HollowBleed(
      horizontal: bleed,
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(horizontal: bleed),
        child: ListenableBuilder(
          listenable: draft,
          builder: (context, _) => Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              _NameField(draft: draft),
              const SizedBox(height: HollowSpacing.md),
              for (final role in ThemeRole.values) ...[
                _RoleRow(
                  role: role,
                  draft: draft,
                  selected: role == _role,
                  onTap: () => setState(() => _role = role),
                ),
                if (role == _role)
                  Padding(
                    padding: const EdgeInsets.symmetric(
                        vertical: HollowSpacing.sm),
                    child: HollowColorPicker(
                      key: ValueKey(role),
                      color: draft.picks[role],
                      label: role.label,
                      onChanged: (c) => draft.set(role, c),
                    ),
                  ),
                _RoleNote(role: role, draft: draft),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

const double _controlsWidth = 320;

/// Under this the sample would be a sliver beside the controls.
const double _sideBySide = _controlsWidth + HollowSpacing.xl + 280;

class ThemeEditorPage extends ConsumerStatefulWidget {
  final SavedTheme? saved;

  const ThemeEditorPage({super.key, this.saved});

  @override
  ConsumerState<ThemeEditorPage> createState() => _ThemeEditorPageState();
}

class _ThemeEditorPageState extends ConsumerState<ThemeEditorPage>
    with _ThemeEditing {
  final _scroll = ScrollController();
  final _sampleKey = GlobalKey();
  bool _saving = false;

  @override
  SavedTheme? get saved => widget.saved;

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    if (_saving) return;
    setState(() => _saving = true);
    try {
      await save();
      leave();
    } catch (e) {
      if (!mounted) return;
      setState(() => _saving = false);
      HollowToast.show(
        context,
        friendlyError(e, fallback: "Couldn't save the theme. Try again."),
        type: HollowToastType.error,
      );
    }
  }

  Future<void> _pick(ThemeRole role) async {
    // The sheet covers the page's lower part, so the sample goes up first.
    if (_scroll.hasClients && _scroll.offset > 0) {
      if (HollowDurations.animationsDisabled) {
        _scroll.jumpTo(0);
      } else {
        await _scroll.animateTo(0,
            duration: HollowDurations.fast, curve: HollowCurves.enter);
      }
    }
    if (!mounted) return;
    final sample = _sampleKey.currentContext?.findRenderObject() as RenderBox?;
    final sampleEnd = sample == null
        ? 0.0
        : sample.localToGlobal(Offset(0, sample.size.height)).dy;
    await showHollowSheet<void>(
      context: context,
      scrollControlled: true,
      maxHeightFactor: kSheetTallHeightFactor,
      dimBehind: false,
      builder: (_) =>
          _PickerSheet(role: role, draft: draft, sampleEnd: sampleEnd),
    );
  }

  @override
  Widget build(BuildContext context) {
    final sampleHeight =
        (MediaQuery.sizeOf(context).height * 0.32).clamp(168.0, 236.0);
    return guarded(
      saving: _saving,
      child: MobileSettingsSubPage(
        title: title,
        actions: Padding(
          // The bar's own edge is a ghost button's: a filled one ends where
          // the page's content does.
          padding: const EdgeInsets.only(right: HollowSpacing.sm),
          child: HollowButton.filled(
            compact: true,
            touch: true,
            onPressed: _save,
            loading: _saving,
            child: const Text('Save'),
          ),
        ),
        child: SettingsDensity(
          touch: true,
          child: SingleChildScrollView(
            controller: _scroll,
            padding: const EdgeInsets.fromLTRB(HollowSpacing.lg,
                HollowSpacing.lg, HollowSpacing.lg, HollowSpacing.xl),
            child: ListenableBuilder(
              listenable: draft,
              builder: (context, _) => Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  ThemeSample(
                    key: _sampleKey,
                    theme: draft.derived,
                    height: sampleHeight,
                    full: false,
                  ),
                  const SizedBox(height: HollowSpacing.lg),
                  _NameField(draft: draft),
                  const SizedBox(height: HollowSpacing.sm),
                  for (final role in ThemeRole.values) ...[
                    _RoleRow(
                      role: role,
                      draft: draft,
                      touch: true,
                      onTap: () => _pick(role),
                    ),
                    _RoleNote(role: role, draft: draft),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// One colour's picker on a phone, under the sample it changes.
class _PickerSheet extends StatelessWidget {
  final ThemeRole role;
  final _Draft draft;

  /// Where the sample ends on screen: the sheet stays below it when it can.
  final double sampleEnd;

  const _PickerSheet({
    required this.role,
    required this.draft,
    required this.sampleEnd,
  });

  /// Everything in the sheet but the colour square, at normal text size.
  static const _rest = 236.0;

  @override
  Widget build(BuildContext context) {
    final media = MediaQuery.of(context);
    final room = media.size.height - sampleEnd - media.padding.bottom - _rest;
    final keyboard = media.viewInsets.bottom;
    final scroll = SingleChildScrollView(
      padding: EdgeInsets.fromLTRB(
          HollowSpacing.lg,
          0,
          HollowSpacing.lg,
          HollowSpacing.lg + (keyboard > 0 ? 0 : media.padding.bottom)),
      child: ListenableBuilder(
        listenable: draft,
        builder: (context, _) => Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            // The title brings its own side padding; it starts on the picker's.
            HollowBleed(
              horizontal: HollowSpacing.lg,
              child: HollowSheetTitle(role.label, subtitle: role.where),
            ),
            HollowColorPicker(
              color: draft.picks[role],
              label: role.label,
              touch: true,
              height: room.clamp(96.0, 220.0),
              onChanged: (c) => draft.set(role, c),
            ),
            _RoleNote(role: role, draft: draft, above: HollowSpacing.sm),
          ],
        ),
      ),
    );
    // Outside the scroll view: inside it the hex field behind the keyboard
    // counts as on screen, and nothing scrolls it up.
    return Padding(
        padding: EdgeInsets.only(bottom: keyboard), child: scroll);
  }
}

String _nameOr(_Draft draft) {
  final name = cleanThemeName(draft.name.text);
  return name.isEmpty ? kDefaultThemeName : name;
}

class _NameField extends StatelessWidget {
  final _Draft draft;

  const _NameField({required this.draft});

  @override
  Widget build(BuildContext context) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          const SettingsFieldLabel(label: 'Name'),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            controller: draft.name,
            hintText: kDefaultThemeName,
            maxLength: kMaxThemeNameLength,
            showCounter: false,
            textInputAction: TextInputAction.done,
          ),
        ],
      );
}

class _RoleRow extends StatelessWidget {
  final ThemeRole role;
  final _Draft draft;
  final bool selected;
  final bool touch;
  final VoidCallback onTap;

  const _RoleRow({
    required this.role,
    required this.draft,
    required this.onTap,
    this.selected = false,
    this.touch = false,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final color = draft.picks[role];
    final size = touch ? 36.0 : 28.0;
    // Beside large text on a small phone the code leaves the name a sliver;
    // the picker shows it anyway.
    final roomy = MediaQuery.sizeOf(context).width >=
        MediaQuery.textScalerOf(context).scale(1) * 240;
    return Semantics(
      selected: selected,
      child: HollowListRow(
        touch: touch,
        flush: true,
        wrap: true,
        selected: selected,
        title: role.label,
        subtitle: role.where,
        leading: Container(
          width: size,
          height: size,
          decoration: BoxDecoration(
            color: color,
            borderRadius: BorderRadius.circular(hollow.radiusXs),
            border: Border.all(color: hollow.border),
          ),
        ),
        trailing: !roomy
            ? null
            : Text(
                '#${colorHex(color)}',
                style: HollowTypography.monoSmall
                    .copyWith(color: hollow.textSecondary),
              ),
        onTap: onTap,
      ),
    );
  }
}

/// Says when a colour is not drawn as picked.
class _RoleNote extends StatelessWidget {
  final ThemeRole role;
  final _Draft draft;

  /// Space over it, taken only when there is a note.
  final double above;

  const _RoleNote({required this.role, required this.draft, this.above = 0});

  @override
  Widget build(BuildContext context) {
    final note = draft.derived.notes[role];
    if (note == null) return const SizedBox.shrink();
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: EdgeInsets.only(top: above, bottom: HollowSpacing.sm),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            // Level with the first line's x-height.
            padding: const EdgeInsets.only(top: HollowSpacing.xxs),
            child: Icon(LucideIcons.triangleAlert,
                size: 14, color: hollow.warning),
          ),
          const SizedBox(width: HollowSpacing.xs),
          Expanded(
            child: Text(
              note,
              style: HollowTypography.bodySmall
                  .copyWith(color: hollow.textSecondary),
            ),
          ),
        ],
      ),
    );
  }
}
