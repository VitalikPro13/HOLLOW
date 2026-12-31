import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart'
    show defaultTargetPlatform, visibleForTesting;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/providers/app_shortcuts_provider.dart';
import 'package:hollow/src/core/services/hotkeys/hotkey_binding.dart';
import 'package:super_clipboard/super_clipboard.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/ui/chat/clipboard_paste.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/ime_keys.dart';
import 'package:hollow/src/ui/components/snapshot_paste.dart';
import 'package:hollow_apple_clipboard/hollow_apple_clipboard.dart';

export 'package:hollow/src/ui/chat/clipboard_paste.dart' show PastedFile;
export 'package:hollow/src/ui/components/ime_keys.dart';

/// Handles keyboard shortcuts for the chat input field.
///
/// Send, newline and paste are fixed; the formatting shortcuts are
/// rebindable and [formatBindings] carries the live map, null meaning the
/// defaults. [onEditLast] opens the edit of the newest message we can edit
/// and says whether there was one (#103).
KeyEventResult handleChatInputKey(
  KeyEvent event,
  TextEditingController controller,
  FocusNode focusNode,
  VoidCallback onSend, {
  void Function(List<PastedFile> files)? onPasteFiles,
  Map<AppShortcut, HotkeyBinding>? formatBindings,
  bool Function()? onEditLast,
}) {
  if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
    return KeyEventResult.ignored;
  }
  if (keyBelongsToIme(event, controller.value)) return KeyEventResult.ignored;

  if (onEditLast != null && _isEditLastKey(event, controller)) {
    return onEditLast() ? KeyEventResult.handled : KeyEventResult.ignored;
  }

  // AltGr registers as Ctrl+Alt on Windows, so a held Alt means a layout
  // character (AZERTY € is AltGr+E), not a shortcut.
  final isCtrl = HardwareKeyboard.instance.isControlPressed &&
      !HardwareKeyboard.instance.isAltPressed;
  final isShift = HardwareKeyboard.instance.isShiftPressed;

  if (isEnterKey(event.logicalKey) && !isCtrl) {
    return _handleEnterKey(controller, onSend, isShift);
  }

  if (isPasteChord(event)) return _handlePasteKey(focusNode, onPasteFiles);

  final formatted = _handleFormattingKey(
      event, controller, formatBindings ?? kAppShortcutDefaults);
  // Where the field's own Enter action sends (enterSubmitsAction), the line
  // break Ctrl+Enter used to get from the engine is made here.
  if (formatted == KeyEventResult.ignored &&
      isEnterKey(event.logicalKey) &&
      enterSubmitsAction != null) {
    return _handleEnterKey(controller, onSend, true);
  }
  return formatted;
}

/// A bare Up press in an empty composer, as in Discord and Slack. A draft,
/// even a space, keeps Up for the caret; a held key opens the edit once.
bool _isEditLastKey(KeyEvent event, TextEditingController controller) {
  if (event is! KeyDownEvent ||
      event.logicalKey != LogicalKeyboardKey.arrowUp ||
      controller.text.isNotEmpty) {
    return false;
  }
  final hk = HardwareKeyboard.instance;
  return !hk.isShiftPressed &&
      !hk.isControlPressed &&
      !hk.isAltPressed &&
      !hk.isMetaPressed;
}

/// The edit action of the newest row in [chronological] that [startFor]
/// offers one for, or null when none can be edited. [startFor] receives the
/// row's REVERSED index, the space the chat list scrolls in.
VoidCallback? editNewestAction<T>(
  List<T> chronological,
  VoidCallback? Function(T row, int revIndex) startFor,
) {
  for (var i = chronological.length - 1; i >= 0; i--) {
    final start = startFor(chronological[i], chronological.length - 1 - i);
    if (start != null) return start;
  }
  return null;
}

/// Paste: Cmd+V on a Mac or an iPad, Ctrl+V elsewhere. AltGr is Ctrl+Alt on
/// Windows, so a held Alt is a layout character, never a paste.
bool isPasteChord(KeyEvent event) {
  if (event.logicalKey != LogicalKeyboardKey.keyV) return false;
  final hk = HardwareKeyboard.instance;
  if (hk.isShiftPressed || hk.isAltPressed) return false;
  final apple = defaultTargetPlatform == TargetPlatform.macOS ||
      defaultTargetPlatform == TargetPlatform.iOS;
  return apple
      ? hk.isMetaPressed && !hk.isControlPressed
      : hk.isControlPressed && !hk.isMetaPressed;
}

/// Text, files and image come from ONE clipboard read (#101, #142). On
/// Windows the read happens during the key event (a dictation app restores
/// the clipboard right after its Ctrl+V). Elsewhere the key is taken and one
/// read decides: copied files are the whole paste (Finder puts the file name
/// and Nautilus the path in the text beside them), else an image and the
/// text, else the text alone.
KeyEventResult _handlePasteKey(
  FocusNode focusNode,
  void Function(List<PastedFile> files)? onPasteFiles,
) {
  final state =
      focusNode.context?.findAncestorStateOfType<EditableTextState>();
  if (onPasteFiles == null) {
    return state != null &&
            pasteFromClipboard(state, SelectionChangedCause.keyboard)
        ? KeyEventResult.handled
        : KeyEventResult.ignored;
  }
  void notice(String text) {
    final context = focusNode.context;
    if (context != null && context.mounted) {
      HollowToast.show(context, text, type: HollowToastType.info);
    }
  }

  void readFiles() => unawaited(
      pasteFromSystemClipboard(onFiles: onPasteFiles, onNotice: notice));
  if (state == null) {
    readFiles();
    return KeyEventResult.ignored;
  }
  if (pasteFromClipboard(state, SelectionChangedCause.keyboard,
      onImage: readFiles, onFiles: readFiles)) {
    return KeyEventResult.handled;
  }
  unawaited(pasteFromSystemClipboard(
    onFiles: onPasteFiles,
    onNotice: notice,
    onText: (text) {
      if (state.mounted) {
        pasteIntoEditable(state, text, SelectionChangedCause.keyboard);
      }
    },
  ));
  return KeyEventResult.handled;
}

KeyEventResult _handleEnterKey(
  TextEditingController controller,
  VoidCallback onSend,
  bool isShift,
) {
  if (isShift) {
    final sel = controller.selection;
    final text = controller.text;
    final newText =
        text.replaceRange(sel.start, sel.end, '\n');
    controller.value = TextEditingValue(
      text: newText,
      selection: TextSelection.collapsed(offset: sel.start + 1),
    );
    return KeyEventResult.handled;
  }
  onSend();
  return KeyEventResult.handled;
}

/// Markdown formatting shortcuts against the live rebindable bindings;
/// `matchesEvent` enforces the full modifier state, AltGr guard included.
KeyEventResult _handleFormattingKey(
  KeyEvent event,
  TextEditingController controller,
  Map<AppShortcut, HotkeyBinding> binds,
) {
  const wrappers = {
    AppShortcut.formatBold: '**',
    AppShortcut.formatItalic: '*',
    AppShortcut.formatCode: '`',
    AppShortcut.formatStrikethrough: '~~',
    AppShortcut.formatSpoiler: '||',
  };
  final hk = HardwareKeyboard.instance;
  for (final entry in wrappers.entries) {
    if (binds[entry.key]!.matchesEvent(event, hk)) {
      _wrapSelection(controller, entry.value, entry.value);
      return KeyEventResult.handled;
    }
  }
  return KeyEventResult.ignored;
}

/// What the pasteboard holds before anyone pastes; tests swap it.
@visibleForTesting
Future<({List<String> imageTypes, bool hasFiles})> Function() pasteboardProbe =
    AppleClipboard.probe;

/// The composer's touch text menu: Flutter's own items, and on iOS a Paste
/// that takes an image or copied files too. Flutter offers Paste only for
/// text, so an image alone on the pasteboard left no Paste at all.
Widget composerContextMenu(
  BuildContext context,
  EditableTextState state, {
  required void Function(List<PastedFile> files) onPasteFiles,
}) =>
    _ComposerContextMenu(state: state, onPasteFiles: onPasteFiles);

class _ComposerContextMenu extends StatefulWidget {
  final EditableTextState state;
  final void Function(List<PastedFile> files) onPasteFiles;

  const _ComposerContextMenu({required this.state, required this.onPasteFiles});

  @override
  State<_ComposerContextMenu> createState() => _ComposerContextMenuState();
}

class _ComposerContextMenuState extends State<_ComposerContextMenu> {
  static const _kept = {
    ContextMenuButtonType.cut,
    ContextMenuButtonType.copy,
    ContextMenuButtonType.paste,
    ContextMenuButtonType.selectAll,
  };

  bool _filesOnBoard = false;

  @override
  void initState() {
    super.initState();
    if (defaultTargetPlatform == TargetPlatform.iOS) unawaited(_probe());
  }

  Future<void> _probe() async {
    try {
      final board = await pasteboardProbe();
      if (!mounted || (board.imageTypes.isEmpty && !board.hasFiles)) return;
      setState(() => _filesOnBoard = true);
    } catch (_) {
      // No probe: Flutter's own menu stays as it is.
    }
  }

  void _paste() {
    final state = widget.state;
    state.hideToolbar();
    unawaited(pasteFromSystemClipboard(
      onFiles: widget.onPasteFiles,
      onNotice: (text) {
        if (state.mounted) {
          HollowToast.show(state.context, text, type: HollowToastType.info);
        }
      },
      onText: (text) {
        if (state.mounted) {
          pasteIntoEditable(state, text, SelectionChangedCause.toolbar);
        }
      },
    ));
  }

  @override
  Widget build(BuildContext context) {
    // The four the Material controls offered before (no Look Up, Share or
    // Live Text, which this toolbar cannot draw).
    final items = [
      for (final item in widget.state.contextMenuButtonItems)
        if (_kept.contains(item.type)) item,
    ];
    if (_filesOnBoard) {
      final at = items.indexWhere((i) => i.type == ContextMenuButtonType.paste);
      final paste = ContextMenuButtonItem(
          type: ContextMenuButtonType.paste, onPressed: _paste);
      if (at >= 0) {
        items[at] = paste;
      } else {
        final selectAll =
            items.indexWhere((i) => i.type == ContextMenuButtonType.selectAll);
        items.insert(selectAll >= 0 ? selectAll : items.length, paste);
      }
    }
    if (items.isEmpty) return const SizedBox.shrink();
    // The Material toolbar every other field shows (HollowTextField).
    final anchors = widget.state.contextMenuAnchors;
    return TextSelectionToolbar(
      anchorAbove: anchors.primaryAnchor,
      anchorBelow: anchors.secondaryAnchor ?? anchors.primaryAnchor,
      children: [
        for (var i = 0; i < items.length; i++)
          TextSelectionToolbarTextButton(
            padding: TextSelectionToolbarTextButton.getPadding(i, items.length),
            onPressed: items[i].onPressed,
            child: Text(
                AdaptiveTextSelectionToolbar.getButtonLabel(context, items[i])),
          ),
      ],
    );
  }
}

/// Whether this platform has a clipboard that takes image bytes at all, so a
/// surface can hide the control rather than offer one that always fails.
bool get canCopyImageToClipboard =>
    usesAppleClipboard || SystemClipboard.instance != null;

/// Copies image bytes to the system clipboard; false when it cannot, a file
/// too big for Hollow to show included.
Future<bool> copyImageToClipboard(String filePath) async {
  final apple = usesAppleClipboard;
  final clipboard = apple ? null : SystemClipboard.instance;
  if (!apple && clipboard == null) return false;

  if (!File(filePath).existsSync()) return false;

  if (!AtRest.fitsRead(filePath, maxBytes: kMaxShownImageBytes)) return false;
  final bytes = await AtRest.read(filePath, maxBytes: kMaxShownImageBytes);
  final ext = filePath.split('.').last.toLowerCase();

  final SimpleFileFormat format;
  switch (ext) {
    case 'jpg':
    case 'jpeg':
      format = Formats.jpeg;
      break;
    case 'gif':
      format = Formats.gif;
      break;
    case 'bmp':
      format = Formats.bmp;
      break;
    case 'webp':
      format = Formats.webp;
      break;
    default:
      format = Formats.png;
  }

  if (apple) return AppleClipboard.write(appleTypeForPasteFormat(format), bytes);
  final item = DataWriterItem();
  item.add(format(bytes));
  await clipboard!.write([item]);
  return true;
}

/// Wraps the current selection with [before] and [after], or inserts both and
/// places the cursor between them when nothing is selected.
void _wrapSelection(
  TextEditingController controller,
  String before,
  String after,
) {
  final sel = controller.selection;
  final text = controller.text;

  if (sel.start == sel.end) {
    final newText = text.replaceRange(sel.start, sel.end, '$before$after');
    controller.value = TextEditingValue(
      text: newText,
      selection:
          TextSelection.collapsed(offset: sel.start + before.length),
    );
  } else {
    final selected = text.substring(sel.start, sel.end);
    final newText =
        text.replaceRange(sel.start, sel.end, '$before$selected$after');
    controller.value = TextEditingValue(
      text: newText,
      selection: TextSelection(
        baseOffset: sel.start + before.length,
        extentOffset: sel.start + before.length + selected.length,
      ),
    );
  }
}
