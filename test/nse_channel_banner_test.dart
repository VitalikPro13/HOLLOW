import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// The one banner the iOS extension shows for a channel wake, whose fetch reads
/// every post waiting in the server: a mention leads whichever channel it is in and
/// the other channels with new posts are named, since no second push comes for what
/// the fetch read. `ChannelBanner` is compiled and run by
/// `scripts/nse_channel_banner_test.sh` (here on a Mac, and in the iOS release job).
void main() {
  const nse = 'ios/NotificationService/NotificationService.swift';
  const script = 'scripts/nse_channel_banner_test.sh';

  String read(String path) =>
      File(path).readAsStringSync().replaceAll('\r\n', '\n');

  test('the extension builds the channel banner only there', () {
    final source = read(nse);
    final begin = source.indexOf('// CHANNEL-BANNER-BEGIN\n');
    final end = source.indexOf('// CHANNEL-BANNER-END');
    expect(begin, greaterThanOrEqualTo(0));
    expect(end, greaterThan(begin));
    expect(source.substring(begin, end), contains('struct ChannelBanner'));
    final wake = source.substring(
      source.indexOf('private func handleChannelWake('),
      source.indexOf('// MARK: - App Lock\n'),
    );
    // The server the age gate judged, so no other server's post is ever shown.
    expect(
      wake,
      contains(
        'ChannelBanner(fromJSON: json, server: server, channel: channel)',
      ),
    );
    expect(wake, isNot(contains('channel_id')), reason: 'a second reading');
  });

  test('a push loses our own keys before any path delivers it', () {
    final source = read(nse);
    final start = source.indexOf('override func didReceive(');
    final receive = source.substring(
      start,
      source.indexOf('  /// What Rust made of a push\'s wake.'),
    );
    final body = receive.substring(receive.indexOf(') {\n'));
    final strip = body.indexOf(
      'let pushed = ChannelBanner.withoutOwnKeys(request.content)\n'
      '    let content = (pushed.mutableCopy() as! UNMutableNotificationContent)\n'
      '    self.bestAttempt = content\n'
      '    self.original = pushed\n',
    );
    expect(strip, isNonNegative);
    // Nothing is delivered or asked before it, only the handler kept.
    expect(
      body.substring(0, strip).split('\n').map((l) => l.trim()).where(
            (l) => l.isNotEmpty && !l.startsWith('//'),
          ),
      [') {', 'self.contentHandler = contentHandler'],
    );
    // The push as it came is read for its wake and never shown.
    expect(
      RegExp(r'request\.content\b').allMatches(
        source.replaceAll(r'$0.request.content', ''),
      ),
      hasLength(2),
    );
    expect(source, contains('switch openWake(request.content.userInfo, '));
    for (final key in ['leadKey', 'toldKey']) {
      expect(source, contains('[leadKey, toldKey] { copy.userInfo[key] = nil }'));
      expect(
        RegExp('userInfo\\[ChannelBanner\\.$key\\] = ').allMatches(source),
        hasLength(1),
        reason: 'one writer, from the banner it built',
      );
    }
  });

  test('a banner that leads with another channel is that channel\'s', () {
    final source = read(nse);
    final wake = source.substring(
      source.indexOf('private func handleChannelWake('),
    );
    final lead = wake.indexOf('if banner.channel != channel {');
    expect(lead, isNonNegative);
    final block = wake.substring(lead, wake.indexOf('}', lead));
    expect(
      block,
      contains(r'content.threadIdentifier = "\(server):\(banner.channel)"'),
    );
    expect(
      block,
      contains('content.userInfo[ChannelBanner.leadKey] = banner.channel'),
    );
    expect(
      read('lib/src/core/services/push_notification_service.dart'),
      contains("fields['banner_channel']"),
    );
    expect(source, contains('static let leadKey = "banner_channel"'));
  });

  test('a banner leaves the older ones that say something of their own', () {
    final source = read(nse);
    expect(
      source,
      contains('content.userInfo[ChannelBanner.toldKey] = banner.told'),
    );
    final replace = source.substring(
      source.indexOf('private func replacingOlder('),
      source.indexOf('// MARK: - Channel wake'),
    );
    expect(replace, contains('BannerThread.replaced('));
    expect(
      replace,
      contains('told: ChannelBanner.told(in: \$0.request.content))'),
    );
    expect(
      replace,
      contains('told: ChannelBanner.told(in: content), all: all)'),
    );
    expect(source, contains('all: appLockOn(groupRoot), contentHandler)'));
  });

  test('the iOS release job runs the banner tests', () {
    expect(
      read('.github/workflows/release-apple.yml'),
      contains('bash $script'),
    );
  });

  test('the banner passes its scenarios', () async {
    final run = await Process.run('bash', [script]);
    expect(run.exitCode, 0, reason: '${run.stdout}${run.stderr}');
  }, skip: Platform.isMacOS ? false : 'needs swiftc');
}
