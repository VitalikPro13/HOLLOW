import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/ui/components/animated_gif_image.dart';
import 'package:image/image.dart' as img;

void main() {
  testWidgets('closing early stops the decode and frees its frames', (t) async {
    final clip = img.Image(width: 8, height: 8);
    for (var i = 1; i < 30; i++) {
      clip.addFrame(img.Image(width: 8, height: 8)
        ..clear(img.ColorRgb8(i * 8, 0, 0)));
    }
    final live = <ui.Image>{};
    var made = 0;
    final (onCreate, onDispose) = (ui.Image.onCreate, ui.Image.onDispose);
    ui.Image.onCreate = (i) {
      made++;
      live.add(i);
    };
    ui.Image.onDispose = live.remove;
    addTearDown(() {
      ui.Image.onCreate = onCreate;
      ui.Image.onDispose = onDispose;
    });
    await t.pumpWidget(Center(child: AnimatedGifImage(bytes: img.encodeGif(clip))));
    await t.pumpWidget(const SizedBox.shrink());
    for (var i = 0; i < 60; i++) {
      await t.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 2)));
      await t.pump();
    }
    expect(made, 1, reason: 'of 30 frames');
    expect(live, isEmpty);
  });
}
