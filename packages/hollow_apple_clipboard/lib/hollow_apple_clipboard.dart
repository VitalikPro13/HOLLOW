import 'package:flutter/services.dart';

/// What the pasteboard offers: per item, the readable types it holds (of
/// [AppleClipboard.readTypes]); the files it lists that this app can open,
/// and how many more it lists that this app cannot (the iOS Files app's File
/// Provider paths).
typedef AppleClipboardOffer = ({
  List<List<String>> items,
  List<String> filePaths,
  int unopenedFiles,
});

/// One image read.
sealed class AppleClipboardRead {
  const AppleClipboardRead();
}

/// The bytes, never more than the read's cap, in [type] (one of
/// [AppleClipboard.imageTypes]: a converted read names what it became).
final class AppleClipboardBytes extends AppleClipboardRead {
  final Uint8List bytes;
  final String type;
  const AppleClipboardBytes(this.bytes, this.type);
}

/// The item is over the read's byte or pixel cap; its bytes stayed native.
/// [size] is 0 when only the pixel count was known.
final class AppleClipboardTooLarge extends AppleClipboardRead {
  final int size;
  const AppleClipboardTooLarge(this.size);
}

/// The system pasteboard on iOS and macOS (Swift Package only; Windows, Linux
/// and Android use super_clipboard).
abstract final class AppleClipboard {
  static const MethodChannel channel = MethodChannel('hollow/apple_clipboard');

  /// The types read as they are and written, and the only types a read may
  /// answer in.
  static const List<String> imageTypes = [
    'public.png',
    'public.jpeg',
    'com.compuserve.gif',
    'org.webmproject.webp',
    'com.microsoft.bmp',
    'public.tiff',
  ];

  /// An image UIKit holds as an object; iOS encodes it natively (JPEG, or
  /// PNG when it has alpha).
  static const String uiImageType = 'com.apple.uikit.image';

  /// Photos iOS converts natively to JPEG.
  static const List<String> heicTypes = ['public.heic', 'public.heif'];

  /// Every type a read may ask for, as the native side allows them.
  static const List<String> readTypes = [
    ...imageTypes,
    ...heicTypes,
    uiImageType,
  ];

  static List<String> _known(Object? types) => [
        if (types is List)
          for (final t in types)
            if (t is String && readTypes.contains(t)) t,
      ];

  static Future<AppleClipboardOffer> offer() async {
    final raw = await channel.invokeMapMethod<String, Object?>('offer');
    final items = raw?['items'];
    final files = raw?['files'];
    final unopened = raw?['unopened'];
    return (
      items: [
        if (items is List)
          for (final item in items) _known(item),
      ],
      filePaths: [
        if (files is List)
          for (final f in files)
            if (f is String && f.isNotEmpty) f,
      ],
      unopenedFiles: unopened is int && unopened > 0 ? unopened : 0,
    );
  }

  /// What a menu may offer, read without the pasteboard's content (iOS
  /// raises no paste prompt for it): the readable types held by any item and
  /// whether files are listed.
  static Future<({List<String> imageTypes, bool hasFiles})> probe() async {
    final raw = await channel.invokeMapMethod<String, Object?>('probe');
    return (imageTypes: _known(raw?['types']), hasFiles: raw?['files'] == true);
  }

  /// Reads pasteboard item [item] as [type]; null when it holds none. An item
  /// over [maxBytes] (or, for a native encode, over [maxPixels]) is refused
  /// natively and comes back as its size.
  static Future<AppleClipboardRead?> read(String type,
      {required int item, required int maxBytes, int? maxPixels}) async {
    if (!readTypes.contains(type) || item < 0 || maxBytes <= 0) return null;
    if (maxPixels != null && maxPixels <= 0) return null;
    final raw = await channel.invokeMapMethod<String, Object?>('read', {
      'item': item,
      'type': type,
      'maxBytes': maxBytes,
      if (maxPixels != null) 'maxPixels': maxPixels,
    });
    if (raw == null) return null;
    final bytes = raw['bytes'];
    final kind = raw['type'];
    if (bytes is Uint8List) {
      if (kind is! String || !imageTypes.contains(kind)) return null;
      return bytes.length > maxBytes
          ? AppleClipboardTooLarge(bytes.length)
          : AppleClipboardBytes(bytes, kind);
    }
    if (raw['tooLarge'] == true) {
      final size = raw['size'];
      return AppleClipboardTooLarge(size is int ? size : 0);
    }
    return null;
  }

  /// Replaces the pasteboard with [bytes] as [type].
  static Future<bool> write(String type, Uint8List bytes) async {
    if (!imageTypes.contains(type)) return false;
    return await channel
            .invokeMethod<bool>('write', {'type': type, 'bytes': bytes}) ??
        false;
  }
}
