import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/services/attachment_export.dart';

/// [name] as a file name: letters, digits, spaces and dashes kept, spaces
/// joined by underscores, lower case.
String exportFileStem(String name) {
  final stem = name
      .replaceAll(RegExp(r'[^\w\s\-]'), '')
      .trim()
      .replaceAll(RegExp(r'\s+'), '_')
      .toLowerCase();
  return stem.isEmpty ? 'hollow' : stem;
}

/// Saves a file that Rust writes: [write] gets a path and returns the bytes
/// written. A desktop asks where first and Rust writes there; a phone has no
/// writable path to offer, so Rust writes into a Save stage that then goes to
/// the system save sheet. Null when the person cancelled a picker, or when the
/// app lock covers the app: nothing is written or opened behind it
/// (HOL-SEC-297).
///
/// [onWriting] runs once the destination is chosen, when the slow part
/// starts, so a dialog shows loading only after the picker closes.
Future<int?> exportToFile({
  required ProviderContainer container,
  required String fileName,
  required String extension,
  required String pickerTitle,
  required Future<BigInt> Function(String outputPath) write,
  void Function()? onWriting,
}) async {
  final phone = defaultTargetPlatform == TargetPlatform.android ||
      defaultTargetPlatform == TargetPlatform.iOS;
  if (!phone) {
    final path = await pickSavePathFor(container, fileName,
        dialogTitle: pickerTitle, allowedExtensions: [extension]);
    if (path == null) return null;
    onWriting?.call();
    return (await write(path)).toInt();
  }

  int? size;
  final saved = await saveExportFromPhone(container, fileName, (path) async {
    onWriting?.call();
    size = (await write(path)).toInt();
  });
  return saved == null ? null : size;
}
