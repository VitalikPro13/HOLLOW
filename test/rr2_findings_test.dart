import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:path/path.dart' as p;

/// Round-2 hostile review probes (x1/ios-media). Each test states what R-AR-17
/// or R-AR-18 promises and fails where the code does not keep it.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late Directory docs;
  late Directory cache;
  late Directory iosTemp;

  setUp(() {
    final base = Directory.systemTemp.createTempSync('rr2');
    docs = Directory('${base.path}/Documents')..createSync();
    cache = Directory('${base.path}/Library/Caches')..createSync(recursive: true);
    iosTemp = Directory('${base.path}/tmp')..createSync();
    PickedCopies.debugIosTemp = iosTemp;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (call) async => switch (call.method) {
                  'getApplicationDocumentsDirectory' => docs.path,
                  'getTemporaryDirectory' => cache.path,
                  _ => null,
                });
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    PickedCopies.debugIosTemp = null;
  });

  File write(String path) =>
      File(path)..createSync(recursive: true)..writeAsStringSync('plain');

  // R-AR-18: "a file picked on a phone ... does not outlive its use ... Every
  // launch sweeps". An iOS Files pick lands in tmp; pickers that never call
  // forget (archive import, backup restore, shards/template/hollowpack import,
  // iPad chat panes) leave it there, and the launch runs only these sweeps.
  test('RR2 iOS: the launch sweeps take a Files pick left in tmp', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final archive = write('${iosTemp.path}/club.hollow-archive');
    await PickedCopies.sweep();
    await sweepStaleSaveStages();
    expect(archive.existsSync(), isFalse,
        reason: 'an imported archive (message history) outlived the launch');
  });

  // R-AR-17: exports "write nothing before asking the lock" and leave no
  // plaintext. exportToFile and the sticker pack write `<temp>/<name>` beside
  // the `.save_<n>` stage, not in it; a kill while the sheet is open leaves
  // it, and the launch sweep matches only `.save_<n>` folders.
  test('RR2 iOS: the launch sweep takes an export a killed app left in temp',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final stage = write('${cache.path}/.save_1766/club.hollow-archive');
    final export = write('${cache.path}/club.hollow-archive');
    await sweepStaleSaveStages();
    expect(stage.existsSync(), isFalse);
    expect(export.existsSync(), isFalse,
        reason: 'the plaintext archive Rust wrote for the sheet survived');
  });

  // Two live chat routes (one pushed over the other) each judge `kept` only
  // against their own staged list; iOS Files picks of one name landed on one
  // tmp path (the plugin replaces the old copy), so a send in route B deleted
  // the file route A still stages. Each pick now gets a folder of its own
  // (round 3; the review's version built both items on one path by hand).
  test('RR2 iOS: a send in one chat never deletes what another chat stages',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final picker = _FilesPicker(iosTemp, 'report.pdf');
    FilePicker.platform = picker;
    Future<StagedAttachment> pickInto() async {
      final f = (await PickedCopies.pickFiles(allowMultiple: true))!.files.single;
      return StagedAttachment(
          path: f.path!, name: f.name, sizeBytes: f.size, picked: true);
    }

    final stagedInA = await pickInto();
    final sentInB = await pickInto();
    expect(sentInB.path, isNot(stagedInA.path));
    await forgetPickedCopies([sentInB]);
    expect(File(stagedInA.path).readAsStringSync(), 'copy 1',
        reason: 'chat A now sends a file that is gone, or another one');
    expect(File(sentInB.path).existsSync(), isFalse);
    expect(Directory(p.dirname(sentInB.path)).existsSync(), isFalse,
        reason: 'the pick\'s own folder goes with it');
  });
}

/// file_picker's iOS Files import: every pick of [name] lands at
/// `tmp/<name>`, replacing an earlier copy.
class _FilesPicker extends FilePicker {
  _FilesPicker(this.temp, this.name);
  final Directory temp;
  final String name;
  var picks = 0;

  @override
  Future<FilePickerResult?> pickFiles({
    String? dialogTitle,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Function(FilePickerStatus)? onFileLoading,
    bool allowCompression = false,
    int compressionQuality = 0,
    bool allowMultiple = false,
    bool withData = false,
    bool withReadStream = false,
    bool lockParentWindow = false,
    bool readSequential = false,
  }) async {
    final f = File('${temp.path}/$name')..writeAsStringSync('copy ${++picks}');
    return FilePickerResult([PlatformFile(path: f.path, name: name, size: 6)]);
  }
}
