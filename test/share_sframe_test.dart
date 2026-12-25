import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/share_sframe.dart';

/// The share mark (#194): a member names the per-direction cryptor rule in
/// every share description it sends, so a peer can tell a 0.15.0 build.
void main() {
  const crlf = 'v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\ns=media\r\n';

  test('the session name becomes the mark, the rest is untouched', () {
    final marked = markShareSframe(crlf);
    expect(marked, crlf.replaceFirst('s=-', 's=$kShareSframeMark'));
    expect(sdpMarksShareSframe(marked), isTrue);
    expect(sdpMarksShareSframe(crlf), isFalse);
    expect(sdpMarksShareSframe(markShareSframe(crlf.replaceAll('\r\n', '\n'))),
        isTrue);
  });

  test('only the session section counts', () {
    const late = 'v=0\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\ns=hollow-share-sframe1\r\n';
    expect(sdpMarksShareSframe(late), isFalse);
    expect(markShareSframe(late), late, reason: 'no session name to replace');
  });

  test('every room share offer and answer we send is marked', () {
    final src = File('lib/src/core/providers/voice_channel_provider.dart')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    for (final type in ['screen_offer', 'screen_answer']) {
      final at = src.indexOf("signalType: '$type',");
      expect(at, isNonNegative, reason: type);
      final block = src.substring(at, at + 420);
      // An offer with the share's sound states its kinds too; the mark leads both.
      expect(
          block,
          contains(type == 'screen_answer'
              ? "'sdp': markShareSframe("
              : "'sdp': service.carriesSound\n"
                  "              ? markShareSeals(sdp, sealed)\n"
                  "              : markShareSframe(sdp)"),
          reason: type);
    }
  });

  test('a DM share offer names the kinds it seals in its session name', () {
    final sealed = markShareSeals(crlf, ['screen_video', 'screen_audio']);
    expect(sealed,
        crlf.replaceFirst('s=-', 's=$kShareSframeMark seals=screen_video,screen_audio'));
    expect(shareSdpSeals(sealed), {'screen_video', 'screen_audio'});
    expect(shareSdpSeals(markShareSeals(crlf, const [])), isEmpty);
    expect(shareSdpSeals(crlf), isNull, reason: 'a 0.15.0 offer');
    expect(shareSdpSeals(markShareSframe(crlf)), isNull,
        reason: 'the bare mark names nothing');
    expect(shareSdpSeals(markShareSeals(crlf.replaceAll('\r\n', '\n'),
        ['screen_video'])), {'screen_video'});
  });

  test('a seals list keeps only the share kinds, and only the session '
      'section counts', () {
    expect(
        shareSdpSeals(crlf.replaceFirst(
            's=-', 's=$kShareSframeMark seals=video,screen_video,x,,')),
        {'screen_video'});
    const late = 'v=0\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n'
        's=hollow-share-sframe1 seals=screen_video\r\n';
    expect(shareSdpSeals(late), isNull);
  });

  test('every DM share offer names its seals and every answer is marked', () {
    final src = File('lib/src/core/providers/call_provider.dart')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    expect(RegExp(r"'screen_offer',\s*jsonEncode\(\s*\{'call_id': callId, "
            r"'sdp': markShareSeals\(").hasMatch(src),
        isTrue);
    expect(RegExp(r"'screen_answer',\s*jsonEncode\(\s*\{'call_id': callId, "
            r"'sdp': markShareAnswer\(answerSdp, sdp\)").hasMatch(src),
        isTrue);
  });

  test('a DM share answer names the leg it answers, and stays marked', () {
    const offer = 'v=0\r\no=- 4611731400430051336 2 IN IP4 127.0.0.1\r\n'
        's=hollow-share-sframe1 seals=screen_video\r\nt=0 0\r\n'
        'm=video 9 UDP/TLS/RTP/SAVPF 96\r\n';
    final answer = markShareAnswer(crlf, offer);
    expect(answer,
        crlf.replaceFirst('s=-', 's=$kShareSframeMark leg=4611731400430051336'));
    expect(shareSdpSessionId(offer), '4611731400430051336');
    expect(shareSdpAnsweredLeg(answer), '4611731400430051336');
    expect(sdpMarksShareSframe(answer), isTrue);
    expect(shareSdpSeals(answer), isNull, reason: 'an answer seals nothing');
    expect(shareSdpAnsweredLeg(markShareSframe(crlf)), isNull);
    expect(shareSdpAnsweredLeg(crlf), isNull, reason: 'a 0.15.0 answer');
    expect(markShareAnswer(crlf, 'v=0\r\ns=-\r\n'), markShareSframe(crlf),
        reason: 'an offer without an origin');
    expect(
        sdpMarksShareSframe(
            crlf.replaceFirst('s=-', 's=${kShareSframeMark}x')),
        isFalse);
  });
}
