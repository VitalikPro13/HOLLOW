// HOL-SEC-238 N1/N2: a cancelled update download never reaches the apply step,
// and the apply checks the archive on disk against the signed manifest's hash.
import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/updater_provider.dart';
import 'package:hollow/src/rust/api/updater.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  final streams = <StreamController<DownloadProgress>>[];
  final sizes = <BigInt>[];
  final applied = <String>[];
  final appliedSha = <String>[];
  Completer<String>? holdApply;

  @override
  String crateApiUpdaterGetCurrentVersion() => '0.14.2';

  @override
  int crateApiUpdaterGetCurrentBuild() => 0;

  // A Linux host reads the install kind before naming the download.
  @override
  String crateApiUpdaterLinuxInstallKind() => 'tarball';

  @override
  Stream<DownloadProgress> crateApiUpdaterDownloadUpdate(
      {required String url,
      required String destPath,
      required String expectedSha256,
      required BigInt expectedSize}) {
    final c = StreamController<DownloadProgress>();
    streams.add(c);
    sizes.add(expectedSize);
    return c.stream;
  }

  @override
  Future<String> crateApiUpdaterApplyUpdate(
      {required String zipPath,
      required String appDir,
      required String version,
      required int build,
      required String expectedSha256}) async {
    applied.add(zipPath);
    appliedSha.add(expectedSha256);
    return holdApply?.future ?? '/tmp/update.sh';
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

DownloadProgress _p(int n) =>
    DownloadProgress(bytesDownloaded: BigInt.from(n), totalBytes: BigInt.from(100));

VersionInfo _entry([Map<String, dynamic> extra = const {}]) =>
    VersionInfo.fromJson({
      'version': '0.14.3',
      'date': '2026-11-24',
      'url_windows': 'https://example.invalid/w.zip',
      'url_macos': 'https://example.invalid/m.zip',
      'url_linux': 'https://example.invalid/l.flatpak',
      'url_linux_targz': 'https://example.invalid/l.tar.gz',
      'sha256_windows': 'a' * 64,
      'sha256_macos': 'b' * 64,
      'sha256_linux': 'c' * 64,
      'sha256_linux_targz': 'd' * 64,
      'notes': '',
      ...extra,
    });

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.streams.clear();
    api.sizes.clear();
    api.applied.clear();
    api.appliedSha.clear();
    api.holdApply = null;
  });
  tearDown(() => updaterPlatformOverride = null);

  test('a cancelled download never finishes into the apply step', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(updaterProvider.notifier);
    final v = _entry();

    final first = n.downloadVersion(v);
    await pumpEventQueue();
    api.streams[0].add(_p(10));
    await pumpEventQueue();

    n.cancelDownload(); // the person presses Cancel ...
    final second = n.downloadVersion(v); // ... and Download again
    await pumpEventQueue();
    expect(api.streams.length, 2);
    api.streams[1].add(_p(5));
    await pumpEventQueue();

    // The cancelled stream still delivers and then completes.
    api.streams[0].add(_p(100));
    await api.streams[0].close();
    await pumpEventQueue();

    // The second download is still in flight: nothing may have been applied,
    // and the updater must still show the second download.
    expect(api.applied, isEmpty,
        reason: 'the cancelled download reached applyUpdate while the second '
            'one was still writing the same file');
    expect(c.read(updaterProvider).status, UpdateStatus.downloading);
    expect(c.read(updaterProvider).bytesDownloaded, 5,
        reason: 'the cancelled download still drove the progress');

    await api.streams[1].close();
    await Future.wait([first, second]);
    expect(api.applied, hasLength(1), reason: 'the second download did not apply');
  });

  test('cancel lets go of the Rust stream at once', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(updaterProvider.notifier);
    final first = n.downloadVersion(_entry());
    await pumpEventQueue();
    expect(api.streams[0].hasListener, isTrue);
    n.cancelDownload();
    await pumpEventQueue();
    expect(api.streams[0].hasListener, isFalse,
        reason: 'a cancelled download kept its stream, so Rust kept downloading');
    await first; // settles without its stream ever ending
    expect(c.read(updaterProvider).status, UpdateStatus.idle);
    expect(api.applied, isEmpty);

    // The settled first download must not drop the next one's handle.
    final second = n.downloadVersion(_entry());
    await pumpEventQueue();
    n.cancelDownload();
    await pumpEventQueue();
    expect(api.streams[1].hasListener, isFalse,
        reason: 'a second cancel no longer reached the running download');
    await second;
  });

  test('the replaced download settling late never drops the new handle', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(updaterProvider.notifier);
    final first = n.downloadVersion(_entry());
    await pumpEventQueue();
    n.cancelDownload();
    final second = n.downloadVersion(_entry()); // before the first has settled
    await pumpEventQueue();
    await first;
    n.cancelDownload();
    await pumpEventQueue();
    expect(api.streams[1].hasListener, isFalse,
        reason: 'the cancel did not reach the download that replaced the first');
    await second;
  });

  test('a cancel during the apply never shows the update as ready', () async {
    api.holdApply = Completer<String>();
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(updaterProvider.notifier);
    final done = n.downloadVersion(_entry());
    await pumpEventQueue();
    await api.streams[0].close();
    await pumpEventQueue();
    expect(api.applied, hasLength(1));
    n.cancelDownload();
    api.holdApply!.complete('/tmp/update.sh');
    await done;
    expect(c.read(updaterProvider).status, UpdateStatus.idle);
    expect(c.read(updaterProvider).batPath, isNull);
  });

  test('the signed size and checksum reach the download and the apply', () async {
    updaterPlatformOverride = 'windows';
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(updaterProvider.notifier);
    final done =
        n.downloadVersion(_entry({'size_windows': 98263651, 'size_macos': 7}));
    await pumpEventQueue();
    expect(api.sizes, [BigInt.from(98263651)]);
    await api.streams[0].close();
    await done;
    expect(api.appliedSha, ['a' * 64],
        reason: 'the apply must re-check the archive against the signed hash');
  });

  test('a missing or malformed size means none, never a wrong cap', () {
    updaterPlatformOverride = 'windows';
    expect(_entry().platformSize, 0);
    for (final bad in <Object>['98263651', -5, 0, 1.5, true]) {
      expect(_entry({'size_windows': bad}).platformSize, 0, reason: '$bad');
    }
    updaterPlatformOverride = 'macos';
    expect(_entry({'size_macos': 170722526}).platformSize, 170722526);
  });
}
