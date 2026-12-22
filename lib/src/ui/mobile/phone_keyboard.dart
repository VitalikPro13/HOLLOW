import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';

/// The phone keyboard's one rule: it is up only while the person types in a
/// field of the page on top. Anything that covers the page (a sheet, menu,
/// dialog, picker or pushed page) puts it away first and the covered page
/// forgets the field, so coming back never raises it again; an action that
/// goes on typing (Reply, Edit) asks for it explicitly. Leaving a page needs
/// nothing here: Flutter moves focus to the page below, and a swipe back
/// makes the leaving page unfocusable as it starts. Desktops keep Flutter's
/// focus restore.
///
/// Wiki `rules_mobile_push` "Phone keyboard".
bool get phoneKeyboardRulesOn =>
    defaultTargetPlatform == TargetPlatform.iOS ||
    defaultTargetPlatform == TargetPlatform.android;

/// Whether [context] sits in the top route of every navigator above it. A
/// field in no route (a raw overlay host) counts as on top.
bool isOnTopRoute(BuildContext context) {
  BuildContext? at = context;
  while (at != null) {
    if (at is Element && !at.mounted) return false;
    final route = ModalRoute.of(at);
    if (route == null) return true;
    if (!route.isCurrent) return false;
    at = route.navigator?.context;
  }
  return true;
}

/// The focused text field's node, or null when focus is on anything else.
FocusNode? _focusedField() {
  final node = FocusManager.instance.primaryFocus;
  final context = node?.context;
  if (context == null || (context is Element && !context.mounted)) return null;
  return context.findAncestorStateOfType<EditableTextState>() == null
      ? null
      : node;
}

/// A focused field whose page is covered or gone lets go: on a push before
/// the new route takes focus, and after any late request (a timer, a
/// post-frame callback, a picker that answered after a sheet opened). The
/// scope disposition also clears the page's focus history, so the page does
/// not focus it again when the route above closes. Only text fields lose
/// focus: a button an external keyboard reached keeps its place.
void _settle() {
  if (!phoneKeyboardRulesOn) return;
  final field = _focusedField();
  if (field == null || isOnTopRoute(field.context!)) return;
  field.unfocus();
}

/// Applies the rule on every push to the navigator it observes, before the
/// new route takes focus, and guards focus changes app-wide from its first
/// push on.
class PhoneKeyboardObserver extends NavigatorObserver {
  FocusManager? _guarded;

  void _guard() {
    final manager = FocusManager.instance;
    if (identical(manager, _guarded)) return;
    _guarded?.removeListener(_settle);
    _guarded = manager..addListener(_settle);
  }

  @override
  void didPush(Route<dynamic> route, Route<dynamic>? previousRoute) {
    _guard();
    _settle();
  }
}

/// The app's one observer, on the root navigator (`app.dart`).
final phoneKeyboardObserver = PhoneKeyboardObserver();

/// A field's focus node that refuses a request while its page is covered or
/// gone, so a late refocus never raises the keyboard over a sheet or another
/// page. A restore by the navigator is not a request and is ruled by the
/// observer instead.
class OnTopFocusNode extends FocusNode {
  OnTopFocusNode({super.debugLabel});

  @override
  void requestFocus([FocusNode? node]) {
    final at = context;
    if (phoneKeyboardRulesOn && at != null && !isOnTopRoute(at)) return;
    super.requestFocus(node);
  }
}
