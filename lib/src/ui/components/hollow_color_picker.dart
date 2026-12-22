import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:hollow/src/theme/custom_theme.dart' show colorHex, colorOfHex;
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';

/// Picks any one colour: a square for saturation and brightness, a hue bar
/// under it, and a hex field. For a colour from a list use swatches; for a hue
/// alone, `AccentHueSliderRow`.
///
/// Both areas are operable by keyboard (arrows, ten steps with Shift) and read
/// to a screen reader as sliders. [onChanged] runs on every step of a drag, so
/// it must not write to the store.
class HollowColorPicker extends StatefulWidget {
  final Color color;
  final ValueChanged<Color> onChanged;

  /// What the colour is for ("Background"), read out with each control.
  final String label;

  /// Finger-sized controls.
  final bool touch;

  /// The square's height.
  final double height;

  const HollowColorPicker({
    super.key,
    required this.color,
    required this.onChanged,
    required this.label,
    this.touch = false,
    this.height = 132,
  });

  @override
  State<HollowColorPicker> createState() => _HollowColorPickerState();
}

class _HollowColorPickerState extends State<HollowColorPicker> {
  /// The position on screen. Kept beside the colour, which cannot hold it: a
  /// grey has no hue and black has no saturation, so both would jump to 0 the
  /// moment a drag crossed them.
  late HSVColor _hsv = HSVColor.fromColor(widget.color);
  late final _hex = TextEditingController(text: _hexOf(widget.color));
  final _hexFocus = FocusNode();
  final _squareFocus = FocusNode();
  final _hueFocus = FocusNode();

  static final _sixDigits = RegExp(r'^#?([0-9a-fA-F]{6})$');

  @override
  void initState() {
    super.initState();
    _hexFocus.addListener(_onHexFocus);
  }

  @override
  void didUpdateWidget(HollowColorPicker old) {
    super.didUpdateWidget(old);
    if (_sameColor(widget.color, _shown)) return;
    final next = HSVColor.fromColor(widget.color);
    _hsv = next.saturation == 0 || next.value == 0
        ? next.withHue(_hsv.hue)
        : next;
    if (!_hexFocus.hasFocus) _hex.text = _hexOf(widget.color);
  }

  @override
  void dispose() {
    _hex.dispose();
    _hexFocus.dispose();
    _squareFocus.dispose();
    _hueFocus.dispose();
    super.dispose();
  }

  /// A half-typed value goes back to the colour in use once the field is left.
  void _onHexFocus() {
    if (!_hexFocus.hasFocus) _hex.text = _hexOf(_shown);
  }

  Color get _shown => Color(_hsv.toColor().toARGB32());

  static bool _sameColor(Color a, Color b) => a.toARGB32() == b.toARGB32();

  static String _hexOf(Color c) => '#${colorHex(c)}';

  void _move(HSVColor to) {
    final before = _shown;
    setState(() => _hsv = to);
    if (!_hexFocus.hasFocus) _hex.text = _hexOf(_shown);
    if (!_sameColor(before, _shown)) widget.onChanged(_shown);
  }

  void _setSquare(double saturation, double value) => _move(_hsv
      .withSaturation(saturation.clamp(0.0, 1.0))
      .withValue(value.clamp(0.0, 1.0)));

  void _setHue(double hue) {
    // On a grey or a black the bar would move and nothing would change.
    final flat = _hsv.saturation < 0.05 || _hsv.value < 0.05;
    final from = flat
        ? _hsv
            .withSaturation(_hsv.saturation.clamp(0.05, 1.0))
            .withValue(_hsv.value.clamp(0.08, 1.0))
        : _hsv;
    _move(from.withHue(hue.clamp(0.0, _maxHue)));
  }

  static const _maxHue = 359.0;

  void _onHex(String text) {
    final digits = _sixDigits.firstMatch(text.trim())?[1];
    if (digits == null) return;
    final color = colorOfHex(digits);
    final next = HSVColor.fromColor(color);
    if (_sameColor(color, _shown)) return;
    setState(() => _hsv = next.saturation == 0 || next.value == 0
        ? next.withHue(_hsv.hue)
        : next);
    widget.onChanged(color);
  }

  KeyEventResult _onKey(KeyEvent event, void Function(int dx, int dy) move) {
    if (event is KeyUpEvent) return KeyEventResult.ignored;
    final step = HardwareKeyboard.instance.isShiftPressed ? 10 : 1;
    final (dx, dy) = switch (event.logicalKey) {
      LogicalKeyboardKey.arrowLeft => (-step, 0),
      LogicalKeyboardKey.arrowRight => (step, 0),
      LogicalKeyboardKey.arrowUp => (0, step),
      LogicalKeyboardKey.arrowDown => (0, -step),
      _ => (0, 0),
    };
    if (dx == 0 && dy == 0) return KeyEventResult.ignored;
    move(dx, dy);
    return KeyEventResult.handled;
  }

  static String _degrees(double v) => '${v.round()}°';

  static String _percent(double v) => '${(v.clamp(0.0, 1.0) * 100).round()}%';

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final s = _hsv.saturation, v = _hsv.value;
    final pureHue = HSVColor.fromAHSV(1, _hsv.hue, 1, 1).toColor();

    final square = _DragArea(
      focusNode: _squareFocus,
      height: widget.height,
      radius: hollow.radiusMd,
      onKey: (e) =>
          _onKey(e, (dx, dy) => _setSquare(s + dx / 100, v + dy / 100)),
      onDrag: (at) => _setSquare(at.dx, 1 - at.dy),
      label: '${widget.label}, saturation and brightness',
      value: '${_percent(s)}, ${_percent(v)}',
      semantics: [
        _slider(
          label: '${widget.label}, saturation',
          read: _percent,
          value: s,
          step: 0.05,
          onSet: (next) => _setSquare(next, v),
        ),
        _slider(
          label: '${widget.label}, brightness',
          read: _percent,
          value: v,
          step: 0.05,
          onSet: (next) => _setSquare(s, next),
        ),
      ],
      painter: _SquarePainter(pureHue: pureHue, radius: hollow.radiusMd),
      thumb: Offset(s, 1 - v),
      thumbColor: _shown,
    );

    final hue = _DragArea(
      focusNode: _hueFocus,
      height: _hueBarHeight,
      hitHeight: widget.touch ? 44 : 28,
      radius: HollowRadius.pill,
      onKey: (e) => _onKey(e, (dx, dy) => _setHue(_hsv.hue + dx + dy)),
      onDrag: (at) => _setHue(at.dx * _maxHue),
      label: '${widget.label}, hue bar',
      value: _degrees(_hsv.hue),
      semantics: [
        _slider(
          label: '${widget.label}, hue',
          read: _degrees,
          value: _hsv.hue,
          step: 5,
          max: _maxHue,
          onSet: _setHue,
        ),
      ],
      painter: const _HuePainter(),
      thumb: Offset(_hsv.hue / _maxHue, 0.5),
      thumbColor: pureHue,
    );

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        square,
        const SizedBox(height: HollowSpacing.xs),
        hue,
        const SizedBox(height: HollowSpacing.xs),
        Semantics(
          label: '${widget.label}, hex code',
          child: HollowTextField(
            controller: _hex,
            focusNode: _hexFocus,
            hintText: '#RRGGBB',
            style: HollowTypography.mono.copyWith(color: hollow.textPrimary),
            maxLength: 7,
            showCounter: false,
            keyboardType: TextInputType.visiblePassword,
            inputFormatters: [
              FilteringTextInputFormatter.allow(RegExp('[#0-9a-fA-F]')),
            ],
            onChanged: _onHex,
            onSubmitted: (_) => _hexFocus.unfocus(),
          ),
        ),
      ],
    );
  }

  Widget _slider({
    required String label,
    required String Function(double) read,
    required double value,
    required double step,
    required ValueChanged<double> onSet,
    double max = 1,
  }) {
    final up = (value + step).clamp(0.0, max);
    final down = (value - step).clamp(0.0, max);
    return Semantics(
      container: true,
      slider: true,
      label: label,
      value: read(value),
      increasedValue: read(up),
      decreasedValue: read(down),
      onIncrease: () => onSet(up),
      onDecrease: () => onSet(down),
      child: const SizedBox.expand(),
    );
  }
}

const double _hueBarHeight = 12;
const double _thumbSize = 16;

/// A painted area with a round thumb that follows the pointer, reporting where
/// it is as a fraction of the area.
class _DragArea extends StatelessWidget {
  final FocusNode focusNode;
  final double height;

  /// The height that takes the pointer, when the painted one is too thin.
  final double? hitHeight;
  final double radius;
  final KeyEventResult Function(KeyEvent) onKey;
  final ValueChanged<Offset> onDrag;

  /// What the keyboard's stop here is and where it stands: focus lands on the
  /// area, not on the sliders inside it.
  final String label;
  final String value;

  /// One slider for a screen reader per axis, side by side.
  final List<Widget> semantics;
  final CustomPainter painter;
  final Offset thumb;
  final Color thumbColor;

  const _DragArea({
    required this.focusNode,
    required this.height,
    this.hitHeight,
    required this.radius,
    required this.onKey,
    required this.onDrag,
    required this.label,
    required this.value,
    required this.semantics,
    required this.painter,
    required this.thumb,
    required this.thumbColor,
  });

  @override
  Widget build(BuildContext context) {
    final hit = hitHeight ?? height;
    return Focus(
      canRequestFocus: false,
      skipTraversal: true,
      onKeyEvent: (_, event) => onKey(event),
      child: SizedBox(
        height: hit,
        child: LayoutBuilder(
          builder: (context, constraints) {
            final width = constraints.maxWidth;
            void at(Offset p) => onDrag(Offset(
                  (p.dx / width).clamp(0.0, 1.0),
                  ((p.dy - (hit - height) / 2) / height).clamp(0.0, 1.0),
                ));
            return RawGestureDetector(
              behavior: HitTestBehavior.opaque,
              gestures: {
                _EagerPan: GestureRecognizerFactoryWithHandlers<_EagerPan>(
                  _EagerPan.new,
                  (pan) => pan
                    ..onDown = ((d) {
                      focusNode.requestFocus();
                      at(d.localPosition);
                    })
                    ..onUpdate = ((d) => at(d.localPosition)),
                ),
              },
              child: MouseRegion(
                cursor: SystemMouseCursors.precise,
                child: Stack(
                  clipBehavior: Clip.none,
                  children: [
                    Positioned(
                      left: 0,
                      right: 0,
                      top: (hit - height) / 2,
                      height: height,
                      child: HollowFocusRing(
                        focusNode: focusNode,
                        onActivate: () {},
                        borderRadius: BorderRadius.circular(radius),
                        child: Semantics(
                          label: label,
                          value: value,
                          child: CustomPaint(
                            painter: painter,
                            child: Row(
                              children: [
                                for (final s in semantics) Expanded(child: s),
                              ],
                            ),
                          ),
                        ),
                      ),
                    ),
                    Positioned(
                      left: thumb.dx * width - _thumbSize / 2,
                      top: (hit - height) / 2 +
                          thumb.dy * height -
                          _thumbSize / 2,
                      child: IgnorePointer(
                        child: _Thumb(color: thumbColor),
                      ),
                    ),
                  ],
                ),
              ),
            );
          },
        ),
      ),
    );
  }
}

/// A drag that is the picker's from the first touch: inside a sheet or a page
/// a downward move would otherwise scroll it or pull the sheet shut.
///
/// Not a two-finger scroll on a trackpad: `onDown` runs as that starts, before
/// any scroll view can win it. A press and drag on one arrives as a mouse.
class _EagerPan extends PanGestureRecognizer {
  _EagerPan()
      : super(supportedDevices: {
          for (final kind in PointerDeviceKind.values)
            if (kind != PointerDeviceKind.trackpad) kind,
        });

  @override
  void addAllowedPointer(PointerDownEvent event) {
    super.addAllowedPointer(event);
    resolve(GestureDisposition.accepted);
  }
}

/// White ring, so it reads on any colour: the shadow carries it on white.
class _Thumb extends StatelessWidget {
  final Color color;

  const _Thumb({required this.color});

  @override
  Widget build(BuildContext context) => Container(
        width: _thumbSize,
        height: _thumbSize,
        decoration: BoxDecoration(
          color: color,
          shape: BoxShape.circle,
          border: Border.all(color: Colors.white, width: 2), // design-ignore: a picker's thumb over its own colours
          boxShadow: HollowShadows.float,
        ),
      );
}

class _SquarePainter extends CustomPainter {
  final Color pureHue;
  final double radius;

  const _SquarePainter({required this.pureHue, required this.radius});

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    final shape = RRect.fromRectAndRadius(rect, Radius.circular(radius));
    void layer(Alignment from, Alignment to, List<Color> colors) =>
        canvas.drawRRect(
            shape,
            Paint()
              ..shader = LinearGradient( // design-ignore: a colour picker's own field
                begin: from,
                end: to,
                colors: colors,
              ).createShader(rect));
    layer(Alignment.centerLeft, Alignment.centerRight,
        [Colors.white, pureHue]); // design-ignore: a colour picker's own field
    layer(Alignment.bottomCenter, Alignment.topCenter,
        [Colors.black, Colors.black.withValues(alpha: 0)]); // design-ignore: a colour picker's own field
  }

  @override
  bool shouldRepaint(_SquarePainter old) =>
      old.pureHue != pureHue || old.radius != radius;
}

class _HuePainter extends CustomPainter {
  const _HuePainter();

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    canvas.drawRRect(
      RRect.fromRectAndRadius(rect, Radius.circular(size.height / 2)),
      Paint()
        ..shader = LinearGradient( // design-ignore: a hue picker's colour track
          colors: [
            for (var i = 0; i <= 6; i++)
              HSVColor.fromAHSV(1, i * 60.0 % 360, 1, 1).toColor(),
          ],
        ).createShader(rect),
    );
  }

  @override
  bool shouldRepaint(_HuePainter old) => false;
}
