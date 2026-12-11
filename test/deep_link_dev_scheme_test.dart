import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/deep_link_service.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';

void main() {
  const invite =
      'join?server=15d27728ea32ac6f82a6aed0402bf64a95acd0ce&key=hTM5Ydztp_axgad-ORc8vdki3-lue0TUgYj-U9tZqFQM&relay=relay.anonlisten.com';

  test('a dev flavor link reads as the same hollow link', () {
    final uri = hollowLinkFromOs(Uri.parse('hollow-dev://$invite'));
    expect(uri.toString(), 'hollow://$invite');
    final link = classifyHollowLink(uri.toString());
    expect(link?.type, HollowLinkType.serverInvite);
    expect(link?.id, '15d27728ea32ac6f82a6aed0402bf64a95acd0ce');
  });

  test('other schemes pass through unchanged', () {
    for (final raw in [
      'hollow://$invite',
      'https://hollow.anonlisten.com/join#server=abc',
      'hollowdev://$invite',
    ]) {
      expect(hollowLinkFromOs(Uri.parse(raw)).toString(), raw);
    }
  });
}
