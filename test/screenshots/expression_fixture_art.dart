// Generated fixture art for the expression screenshots: cut-out sticker
// characters and small GIF-like scenes. Test-only; no lib code uses it.

import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';

// ── Fake art ─────────────────────────────────────────────────────────────

/// Sticker-like cut-out characters (transparent background, white outline).
Future<ui.Image> stickerArt(int seed, {int size = 192}) async {
  final rec = ui.PictureRecorder();
  final c = Canvas(rec);
  final s = size.toDouble();
  final hue = (seed * 53 + 20) % 360.0;
  final body = HSVColor.fromAHSV(1, hue, .50, .96).toColor();
  final shade = HSVColor.fromAHSV(1, hue, .65, .70).toColor();
  final ink = HSVColor.fromAHSV(1, hue, .55, .22).toColor();
  final outline = Paint()..color = const Color(0xFFFFFFFF);
  final fill = Paint()..color = body;
  final center = Offset(s / 2, s / 2 + s * .04);
  final r = s * .34;
  final kind = seed % 4;

  Path shape(double grow) {
    final p = Path();
    switch (kind) {
      case 0: // cat
        p.addOval(Rect.fromCircle(center: center, radius: r + grow));
        p.addPolygon([
          Offset(center.dx - r * .95 - grow, center.dy - r * .25),
          Offset(center.dx - r * .75, center.dy - r * 1.35 - grow * 1.6),
          Offset(center.dx - r * .15, center.dy - r * .85),
        ], true);
        p.addPolygon([
          Offset(center.dx + r * .95 + grow, center.dy - r * .25),
          Offset(center.dx + r * .75, center.dy - r * 1.35 - grow * 1.6),
          Offset(center.dx + r * .15, center.dy - r * .85),
        ], true);
      case 1: // ghost blob
        p.addRRect(RRect.fromRectAndCorners(
          Rect.fromCenter(
              center: center, width: r * 2 + grow * 2, height: r * 2.3 + grow * 2),
          topLeft: Radius.circular(r + grow),
          topRight: Radius.circular(r + grow),
          bottomLeft: Radius.circular(r * .35),
          bottomRight: Radius.circular(r * .35),
        ));
      case 2: // star
        const points = 5;
        for (var i = 0; i < points * 2; i++) {
          final rr = (i.isEven ? r * 1.25 : r * .62) + grow;
          final a = -math.pi / 2 + i * math.pi / points;
          final o = center + Offset(math.cos(a) * rr, math.sin(a) * rr);
          i == 0 ? p.moveTo(o.dx, o.dy) : p.lineTo(o.dx, o.dy);
        }
        p.close();
      default: // round bird
        p.addOval(Rect.fromCenter(
            center: center, width: r * 2.2 + grow * 2, height: r * 2 + grow * 2));
        p.addPolygon([
          Offset(center.dx + r * 1.05 + grow, center.dy - r * .05),
          Offset(center.dx + r * 1.55 + grow * 1.5, center.dy + r * .1),
          Offset(center.dx + r * 1.05 + grow, center.dy + r * .3),
        ], true);
    }
    return p;
  }

  c.drawPath(shape(s * .045), outline);
  c.drawPath(shape(0), fill);
  // belly
  c.drawOval(
      Rect.fromCenter(
          center: center + Offset(0, r * .45), width: r * 1.1, height: r * .7),
      Paint()..color = Color.lerp(body, const Color(0xFFFFFFFF), .45)!);
  // eyes
  final eye = Paint()..color = ink;
  final dy = kind == 2 ? -r * .05 : -r * .18;
  c.drawCircle(center + Offset(-r * .36, dy), r * .14, eye);
  c.drawCircle(center + Offset(r * .36, dy), r * .14, eye);
  c.drawCircle(center + Offset(-r * .32, dy - r * .05), r * .05,
      Paint()..color = const Color(0xFFFFFFFF));
  c.drawCircle(center + Offset(r * .40, dy - r * .05), r * .05,
      Paint()..color = const Color(0xFFFFFFFF));
  // cheeks
  final cheek = Paint()..color = const Color(0x66FF6B8B);
  c.drawCircle(center + Offset(-r * .62, dy + r * .28), r * .13, cheek);
  c.drawCircle(center + Offset(r * .62, dy + r * .28), r * .13, cheek);
  // mouth
  final mouth = Paint()
    ..color = shade
    ..style = PaintingStyle.stroke
    ..strokeWidth = r * .08
    ..strokeCap = StrokeCap.round;
  c.drawArc(
      Rect.fromCenter(
          center: center + Offset(0, dy + r * .22), width: r * .42, height: r * .3),
      .2,
      math.pi - .4,
      false,
      mouth);
  return rec.endRecording().toImage(size, size);
}

/// GIF-like scenes (full bleed, any aspect).
Future<ui.Image> gifArt(int seed, {int w = 240, int h = 180}) async {
  final rec = ui.PictureRecorder();
  final c = Canvas(rec);
  final W = w.toDouble(), H = h.toDouble();
  final hue = (seed * 67 + 190) % 360.0;
  final sky = HSVColor.fromAHSV(1, hue, .35, .85).toColor();
  final hill = HSVColor.fromAHSV(1, (hue + 120) % 360, .45, .55).toColor();
  final hill2 = HSVColor.fromAHSV(1, (hue + 140) % 360, .50, .42).toColor();
  c.drawRect(Rect.fromLTWH(0, 0, W, H), Paint()..color = sky);
  c.drawCircle(Offset(W * (.2 + (seed % 3) * .25), H * .28), H * .12,
      Paint()..color = const Color(0xFFFFE08A));
  c.drawOval(Rect.fromLTWH(-W * .2, H * .62, W * .9, H * .7),
      Paint()..color = hill);
  c.drawOval(Rect.fromLTWH(W * .35, H * .7, W * .9, H * .7),
      Paint()..color = hill2);
  final body = HSVColor.fromAHSV(1, (hue + 200) % 360, .55, .95).toColor();
  final cx = W * (.35 + (seed % 4) * .1), cy = H * .62;
  c.drawCircle(Offset(cx, cy), H * .13, Paint()..color = body);
  c.drawCircle(Offset(cx - H * .045, cy - H * .025), H * .022,
      Paint()..color = const Color(0xFF222222));
  c.drawCircle(Offset(cx + H * .045, cy - H * .025), H * .022,
      Paint()..color = const Color(0xFF222222));
  // motion lines
  final line = Paint()
    ..color = const Color(0xCCFFFFFF)
    ..strokeWidth = H * .02
    ..strokeCap = StrokeCap.round;
  for (var i = 0; i < 3; i++) {
    final y = cy - H * .08 + i * H * .08;
    c.drawLine(Offset(cx - H * .32, y), Offset(cx - H * .2, y), line);
  }
  return rec.endRecording().toImage(w, h);
}

/// Mockup data: one image per seed, generated once.
class MockArt {
  final List<ui.Image> stickers;
  final List<ui.Image> gifs;
  MockArt(this.stickers, this.gifs);

  static const gifSizes = [
    (240, 180), (240, 300), (240, 160), (240, 240), (240, 200), (240, 135),
    (240, 260), (240, 180), (240, 220), (240, 150), (240, 240), (240, 190),
  ];

  static Future<MockArt> make() async => MockArt(
        [for (var i = 0; i < 24; i++) await stickerArt(i)],
        [
          for (var i = 0; i < gifSizes.length; i++)
            await gifArt(i, w: gifSizes[i].$1, h: gifSizes[i].$2)
        ],
      );
}


