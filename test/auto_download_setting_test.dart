import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// The node as the auto-download setting sees it: the settings table and
/// every config pushed to Rust.
class _Api implements RustLibApi {
  final settings = <String, String>{};
  final pushes = <(int, String)>[];

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
  }

  @override
  Future<void> crateApiNetworkSetAutoDownloadConfig(
      {required int thresholdMb, required String overridesJson}) async {
    pushes.add((thresholdMb, overridesJson));
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _key = 'auto_download_threshold_mb';

/// Nothing over the send limit leaves, so "on" means everything sendable.
void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    api.pushes.clear();
  });

  ProviderContainer container() {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    return c;
  }

  Future<List<int>> launchPushes() async {
    final c = container();
    await c.read(autoDownloadOnProvider.notifier).pushToNode();
    return [for (final p in api.pushes) p.$1];
  }

  test('on pushes the send limit in MB', () {
    expect(kAutoDownloadOnMb * 1024 * 1024, kMaxFileSendBytes);
  });

  group('a stored threshold from the old slider', () {
    test('169 reads as on and pushes the send limit', () async {
      api.settings[_key] = '169';
      expect(await container().read(autoDownloadOnProvider.future), isTrue);
      expect(await launchPushes(), [kAutoDownloadOnMb]);
    });

    test('2048 reads as on and pushes the send limit', () async {
      api.settings[_key] = '2048';
      expect(await launchPushes(), [kAutoDownloadOnMb]);
    });

    test('a value above the limit is saved back as the limit', () async {
      api.settings[_key] = '169';
      await container().read(autoDownloadOnProvider.future);
      await pumpEventQueue();
      expect(api.settings[_key], '$kAutoDownloadOnMb');
    });

    test('0 reads as off and pushes 0', () async {
      api.settings[_key] = '0';
      expect(await container().read(autoDownloadOnProvider.future), isFalse);
      expect(await launchPushes(), [0]);
      expect(api.settings[_key], '0');
    });

    test('nothing stored reads as on, as the old default was', () async {
      expect(await container().read(autoDownloadOnProvider.future), isTrue);
      expect(await launchPushes(), [kAutoDownloadOnMb]);
      expect(api.settings.containsKey(_key), isFalse,
          reason: 'a missing value stays missing');
    });
  });

  test('the switch saves and pushes 0 or the send limit', () async {
    final c = container();
    await c.read(autoDownloadOnProvider.future);
    await c.read(autoDownloadOnProvider.notifier).setOn(false);
    expect(api.settings[_key], '0');
    expect(c.read(autoDownloadOnProvider).valueOrNull, isFalse);
    await c.read(autoDownloadOnProvider.notifier).setOn(true);
    expect(api.settings[_key], '$kAutoDownloadOnMb');
    expect([for (final p in api.pushes) p.$1], [0, kAutoDownloadOnMb]);
  });

  test('an override change never pushes an old stored value', () async {
    api.settings[_key] = '169';
    final c = container();
    await c.read(autoDownloadOverridesProvider.notifier)
        .setOverride('dm:friend', false);
    expect(api.pushes.single.$1, kAutoDownloadOnMb);
    expect(api.pushes.single.$2, '{"dm:friend":false}');
  });

  group('the effective limit for one conversation', () {
    Future<int> effective(String key) async {
      final c = container();
      await c.read(autoDownloadOnProvider.future);
      await c.read(autoDownloadOverridesProvider.future);
      return c.read(Provider((ref) => effectiveAutoDownloadMbRead(ref, key)));
    }

    test('on follows to the send limit, a "never" override is 0', () async {
      api.settings['auto_download_overrides'] = '{"dm:muted":false}';
      expect(await effective('dm:other'), kAutoDownloadOnMb);
      expect(await effective('dm:muted'), 0);
    });

    test('off is 0, an "always" override is the send limit', () async {
      api.settings[_key] = '0';
      api.settings['auto_download_overrides'] = '{"server:s1":true}';
      expect(await effective('server:other'), 0);
      expect(await effective('server:s1'), kAutoDownloadOnMb);
    });

    test('an old 169 never reaches a reader', () async {
      api.settings[_key] = '169';
      api.settings['auto_download_overrides'] = '{"server:s1":true}';
      expect(await effective('server:s1'), kAutoDownloadOnMb);
      expect(await effective('dm:x'), kAutoDownloadOnMb);
    });
  });
}
