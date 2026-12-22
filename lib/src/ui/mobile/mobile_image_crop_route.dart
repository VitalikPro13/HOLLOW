import 'dart:io';
import 'dart:math';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Shows a full-screen mobile crop route, returning cropped PNG bytes or null.
///
/// The image is always clamped so the fixed crop frame never shows empty space.
Future<Uint8List?> showMobileImageCrop({
  required BuildContext context,
  required Uint8List imageBytes,
  required double aspectRatio,
  required String title,
}) {
  return Navigator.push<Uint8List?>(
    context,
    hollowMobileRoute<Uint8List?>(
      builder: (_) => MobileImageCropRoute(
        imageBytes: imageBytes,
        aspectRatio: aspectRatio,
        title: title,
      ),
    ),
  );
}

class MobileImageCropRoute extends StatefulWidget {
  final Uint8List imageBytes;
  final double aspectRatio;
  final String title;

  const MobileImageCropRoute({
    super.key,
    required this.imageBytes,
    required this.aspectRatio,
    required this.title,
  });

  @override
  State<MobileImageCropRoute> createState() => _MobileImageCropRouteState();
}

class _MobileImageCropRouteState extends State<MobileImageCropRoute> {
  ui.Image? _decodedImage;
  bool _imageLoaded = false;

  /// The bytes are not an image Flutter can decode (HEIC on some phones, a
  /// corrupt file): the route says so instead of loading forever.
  bool _decodeFailed = false;
  bool _cropping = false;
  bool _layoutDone = false;

  Rect _cropFrame = Rect.zero;

  // The size at scale 1.0, which fills the crop frame.
  double _baseW = 0;
  double _baseH = 0;

  double _scale = 1.0;
  double _offsetX = 0;
  double _offsetY = 0;

  double _startScale = 1.0;
  double _startOffsetX = 0;
  double _startOffsetY = 0;
  Offset _startFocal = Offset.zero;

  static bool get _isMobilePlatform => Platform.isAndroid || Platform.isIOS;

  @override
  void initState() {
    super.initState();
    // A rotation re-runs `_initLayout` and silently discards the user's crop
    // position. Redundant with the app-wide portrait lock, but kept so the crop
    // stays safe if that lock is ever relaxed.
    if (_isMobilePlatform) {
      SystemChrome.setPreferredOrientations([DeviceOrientation.portraitUp]);
    }
    _decodeImage();
  }

  Future<void> _decodeImage() async {
    // A full-res camera photo decoded as raw RGBA can exceed 100 MB and OOM a
    // budget phone; the Rust processor downsizes further anyway.
    final ui.FrameInfo frame;
    try {
      final codec = await ui.instantiateImageCodec(
        widget.imageBytes,
        targetWidth: 2048,
        allowUpscaling: false,
      );
      frame = await codec.getNextFrame();
    } catch (_) {
      if (mounted) setState(() => _decodeFailed = true);
      return;
    }
    if (!mounted) {
      frame.image.dispose();
      return;
    }

    setState(() {
      _decodedImage = frame.image;
      _imageLoaded = true;
    });
  }

  void _initLayout(BoxConstraints constraints) {
    if (_decodedImage == null || _layoutDone) return;
    _layoutDone = true;

    final availW = constraints.maxWidth;
    final availH = constraints.maxHeight;
    final ar = widget.aspectRatio;

    const padded = 32.0;
    final maxCropW = availW - padded * 2;
    final maxCropH = availH - padded * 2;

    double cropW, cropH;
    if (maxCropW / maxCropH > ar) {
      cropH = maxCropH;
      cropW = cropH * ar;
    } else {
      cropW = maxCropW;
      cropH = cropW / ar;
    }

    _cropFrame = Rect.fromLTWH(
      (availW - cropW) / 2,
      (availH - cropH) / 2,
      cropW,
      cropH,
    );

    final imgW = _decodedImage!.width.toDouble();
    final imgH = _decodedImage!.height.toDouble();
    final fillScale = max(cropW / imgW, cropH / imgH);

    _baseW = imgW * fillScale;
    _baseH = imgH * fillScale;

    _offsetX = _cropFrame.left - (_baseW - cropW) / 2;
    _offsetY = _cropFrame.top - (_baseH - cropH) / 2;
    _scale = 1.0;
  }

  void _clampOffset() {
    final w = _baseW * _scale;
    final h = _baseH * _scale;

    // The image must cover the frame on both edges.
    final maxOffX = _cropFrame.left;
    final minOffX = _cropFrame.right - w;
    _offsetX = _offsetX.clamp(minOffX, maxOffX);

    final maxOffY = _cropFrame.top;
    final minOffY = _cropFrame.bottom - h;
    _offsetY = _offsetY.clamp(minOffY, maxOffY);
  }

  void _onScaleStart(ScaleStartDetails d) {
    _startScale = _scale;
    _startOffsetX = _offsetX;
    _startOffsetY = _offsetY;
    _startFocal = d.focalPoint;
  }

  void _onScaleUpdate(ScaleUpdateDetails d) {
    setState(() {
      // Clamped so the image always covers the crop frame.
      final newScale = (_startScale * d.scale).clamp(1.0, 8.0);

      final focalDx = d.focalPoint.dx - _startFocal.dx;
      final focalDy = d.focalPoint.dy - _startFocal.dy;

      if (newScale != _scale) {
        // Keeps the focal point on the same image pixel.
        final scaleRatio = newScale / _scale;
        final focalOnImage = Offset(
          d.focalPoint.dx - _offsetX,
          d.focalPoint.dy - _offsetY,
        );
        _offsetX = d.focalPoint.dx - focalOnImage.dx * scaleRatio;
        _offsetY = d.focalPoint.dy - focalOnImage.dy * scaleRatio;
        _scale = newScale;
      }

      _offsetX = _startOffsetX + focalDx + (_offsetX - _startOffsetX);
      _offsetY = _startOffsetY + focalDy + (_offsetY - _startOffsetY);

      _scale = newScale;
      final scaleChange = _scale / _startScale;
      final focalRelX = _startFocal.dx - _startOffsetX;
      final focalRelY = _startFocal.dy - _startOffsetY;
      _offsetX = _startFocal.dx - focalRelX * scaleChange + focalDx;
      _offsetY = _startFocal.dy - focalRelY * scaleChange + focalDy;

      _clampOffset();
    });
  }

  void _onScaleEnd(ScaleEndDetails d) {
    setState(() => _clampOffset());
  }

  Future<void> _onConfirm() async {
    if (_decodedImage == null || _cropping) return;
    setState(() => _cropping = true);

    try {
      final imgW = _decodedImage!.width.toDouble();
      final imgH = _decodedImage!.height.toDouble();

      // The crop frame, converted from display to image-pixel coordinates.
      final toBaseX = 1.0 / _scale;
      final toBaseY = 1.0 / _scale;
      final baseToImgX = imgW / _baseW;
      final baseToImgY = imgH / _baseH;

      final srcLeft = (_cropFrame.left - _offsetX) * toBaseX * baseToImgX;
      final srcTop = (_cropFrame.top - _offsetY) * toBaseY * baseToImgY;
      final srcW = _cropFrame.width * toBaseX * baseToImgX;
      final srcH = _cropFrame.height * toBaseY * baseToImgY;

      var srcRect = Rect.fromLTWH(srcLeft, srcTop, srcW, srcH);

      srcRect = Rect.fromLTRB(
        srcRect.left.clamp(0, imgW),
        srcRect.top.clamp(0, imgH),
        srcRect.right.clamp(0, imgW),
        srcRect.bottom.clamp(0, imgH),
      );

      final outW = srcRect.width.round().clamp(1, imgW.round());
      final outH = srcRect.height.round().clamp(1, imgH.round());

      final recorder = ui.PictureRecorder();
      final canvas = Canvas(recorder);
      final paint = Paint()..filterQuality = FilterQuality.high;
      canvas.drawImageRect(
        _decodedImage!,
        srcRect,
        Rect.fromLTWH(0, 0, outW.toDouble(), outH.toDouble()),
        paint,
      );

      final picture = recorder.endRecording();
      final img = await picture.toImage(outW, outH);
      final byteData = await img.toByteData(format: ui.ImageByteFormat.png);

      if (byteData != null && mounted) {
        Navigator.of(context).pop(byteData.buffer.asUint8List());
      }
    } catch (_) {
      // The picture stays, so the person can try again or cancel.
      if (!mounted) return;
      setState(() => _cropping = false);
      HollowToast.show(context, "Couldn't crop that image. Try again.",
          type: HollowToastType.error);
    }
  }

  @override
  void dispose() {
    if (_isMobilePlatform) {
      // Re-asserts the app-wide portrait lock: restoring
      // `DeviceOrientation.values` here would unlock rotation for the session.
      SystemChrome.setPreferredOrientations([DeviceOrientation.portraitUp]);
    }
    _decodedImage?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // The crop canvas is a picture, black in both themes, so its controls
    // take the dark theme whatever the app's (the accent kept).
    final media = ProviderScope.containerOf(context, listen: false)
        .read(mediaThemeProvider);
    return Theme(
      data: HollowThemeData.of(media, Brightness.dark, inkFromRoles: true),
      child: Builder(builder: _buildCanvas),
    );
  }

  Widget _buildCanvas(BuildContext context) {
    final hollow = HollowTheme.of(context);

    return Scaffold(
      backgroundColor: HollowColors.mediaBlack,
      body: SafeArea(
        child: Column(
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(
                HollowSpacing.xs, HollowSpacing.sm,
                HollowSpacing.lg, HollowSpacing.sm,
              ),
              child: Row(
                children: [
                  HollowIconButton(
                    icon: LucideIcons.arrowLeft,
                    label: 'Back',
                    size: 44,
                    color: HollowColors.onMedia,
                    onPressed: () => Navigator.of(context).pop(null),
                  ),
                  const SizedBox(width: HollowSpacing.xs),
                  Expanded(
                    child: Text(
                      widget.title,
                      style: HollowTypography.subheading
                          .copyWith(color: HollowColors.onMedia),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  if (!_decodeFailed)
                    Text(
                      'Pinch to zoom',
                      style: HollowTypography.caption
                          .copyWith(color: hollow.textSecondary),
                    ),
                ],
              ),
            ),

            Expanded(
              child: _imageLoaded && _decodedImage != null
                  ? LayoutBuilder(
                      builder: (context, constraints) {
                        _initLayout(constraints);

                        final displayW = _baseW * _scale;
                        final displayH = _baseH * _scale;

                        return GestureDetector(
                          onScaleStart: _onScaleStart,
                          onScaleUpdate: _onScaleUpdate,
                          onScaleEnd: _onScaleEnd,
                          child: Stack(
                            children: [
                              Positioned(
                                left: _offsetX,
                                top: _offsetY,
                                width: displayW,
                                height: displayH,
                                child: Image.memory(
                                  widget.imageBytes,
                                  fit: BoxFit.fill,
                                  width: displayW,
                                  height: displayH,
                                ),
                              ),

                              Positioned.fill(
                                child: IgnorePointer(
                                  child: CustomPaint(
                                    painter: _CropOverlayPainter(
                                      cropRect: _cropFrame,
                                      overlayColor: HollowColors.mediaScrim,
                                      borderColor: hollow.accent,
                                    ),
                                  ),
                                ),
                              ),
                            ],
                          ),
                        );
                      },
                    )
                  : _decodeFailed
                      ? const Center(
                          child: HollowEmptyState(
                            title: "This image can't be opened",
                            description: 'Try a JPEG or PNG.',
                          ),
                        )
                      : const Center(child: HollowSpinner.medium(delayed: true)),
            ),

            Padding(
              padding: const EdgeInsets.all(HollowSpacing.lg),
              child: HollowButtonTouchScope(
                touch: true,
                child: Row(
                  mainAxisAlignment: MainAxisAlignment.end,
                  children: [
                    HollowButton.ghost(
                      onPressed: _cropping
                          ? null
                          : () => Navigator.of(context).pop(null),
                      child: Text(_decodeFailed ? 'Close' : 'Cancel'),
                    ),
                    if (!_decodeFailed) ...[
                      const SizedBox(width: HollowSpacing.sm),
                      HollowButton.filled(
                        onPressed: _onConfirm,
                        loading: _cropping,
                        child: const Text('Apply'),
                      ),
                    ],
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _CropOverlayPainter extends CustomPainter {
  final Rect cropRect;
  final Color overlayColor;
  final Color borderColor;

  _CropOverlayPainter({
    required this.cropRect,
    required this.overlayColor,
    required this.borderColor,
  });

  @override
  void paint(Canvas canvas, Size size) {
    final fullRect = Rect.fromLTWH(0, 0, size.width, size.height);

    final overlayPaint = Paint()..color = overlayColor;
    canvas.save();
    canvas.clipRect(cropRect, clipOp: ui.ClipOp.difference);
    canvas.drawRect(fullRect, overlayPaint);
    canvas.restore();

    final borderPaint = Paint()
      ..color = borderColor
      ..style = PaintingStyle.stroke
      ..strokeWidth = 2;
    canvas.drawRect(cropRect, borderPaint);

    final gridPaint = Paint()
      ..color = borderColor.withValues(alpha: 0.3)
      ..style = PaintingStyle.stroke
      ..strokeWidth = 0.5;
    final thirdW = cropRect.width / 3;
    final thirdH = cropRect.height / 3;
    for (int i = 1; i <= 2; i++) {
      canvas.drawLine(
        Offset(cropRect.left + thirdW * i, cropRect.top),
        Offset(cropRect.left + thirdW * i, cropRect.bottom),
        gridPaint,
      );
      canvas.drawLine(
        Offset(cropRect.left, cropRect.top + thirdH * i),
        Offset(cropRect.right, cropRect.top + thirdH * i),
        gridPaint,
      );
    }

    final bracketPaint = Paint()
      ..color = borderColor
      ..style = PaintingStyle.stroke
      ..strokeWidth = 3
      ..strokeCap = StrokeCap.round;
    const bl = 20.0;

    canvas.drawLine(cropRect.topLeft, Offset(cropRect.left + bl, cropRect.top), bracketPaint);
    canvas.drawLine(cropRect.topLeft, Offset(cropRect.left, cropRect.top + bl), bracketPaint);
    canvas.drawLine(cropRect.topRight, Offset(cropRect.right - bl, cropRect.top), bracketPaint);
    canvas.drawLine(cropRect.topRight, Offset(cropRect.right, cropRect.top + bl), bracketPaint);
    canvas.drawLine(cropRect.bottomLeft, Offset(cropRect.left + bl, cropRect.bottom), bracketPaint);
    canvas.drawLine(cropRect.bottomLeft, Offset(cropRect.left, cropRect.bottom - bl), bracketPaint);
    canvas.drawLine(cropRect.bottomRight, Offset(cropRect.right - bl, cropRect.bottom), bracketPaint);
    canvas.drawLine(cropRect.bottomRight, Offset(cropRect.right, cropRect.bottom - bl), bracketPaint);
  }

  @override
  bool shouldRepaint(_CropOverlayPainter old) =>
      cropRect != old.cropRect;
}
