import 'dart:math' as math;
import 'dart:ui';

/// A colour in OKLab, where equal steps of [l] look equal whatever the hue: a
/// theme's surfaces are steps from one pick, and HSL steps drift in brightness
/// between a blue and a yellow.
class Oklab {
  final double l;
  final double a;
  final double b;

  const Oklab(this.l, this.a, this.b);

  factory Oklab.of(Color c) {
    final r = _linear(c.r), g = _linear(c.g), b = _linear(c.b);
    final l = _cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    final m = _cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    final s = _cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    return Oklab(
      0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
      1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
      0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    );
  }

  /// The nearest opaque 8-bit colour. A colour sRGB cannot show gives up
  /// chroma, never lightness: the contrast rules depend on lightness.
  Color toColor() {
    for (var k = 1.0; k >= 0; k -= 0.05) {
      final l3 = _cube(l + 0.3963377774 * a * k + 0.2158037573 * b * k);
      final m3 = _cube(l - 0.1055613458 * a * k - 0.0638541728 * b * k);
      final s3 = _cube(l - 0.0894841775 * a * k - 1.291485548 * b * k);
      final rgb = [
        4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3,
        -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3,
        -0.0041960863 * l3 - 0.7034186147 * m3 + 1.707614701 * s3,
      ];
      if (k < 0.05 || rgb.every((v) => v > -0.002 && v < 1.002)) {
        final c = [
          for (final v in rgb)
            (_gamma(v.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255).round(),
        ];
        return Color.fromARGB(255, c[0], c[1], c[2]);
      }
    }
    return l > 0.5
        ? const Color(0xFFFFFFFF)
        : const Color(0xFF000000);
  }

  static double _linear(double v) => v <= 0.04045
      ? v / 12.92
      : math.pow((v + 0.055) / 1.055, 2.4).toDouble();

  static double _gamma(double v) => v <= 0.0031308
      ? 12.92 * v
      : 1.055 * math.pow(v, 1 / 2.4).toDouble() - 0.055;

  static double _cbrt(double v) => math.pow(v, 1 / 3).toDouble();

  static double _cube(double v) => v * v * v;
}
