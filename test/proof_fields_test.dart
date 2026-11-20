import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/ui/settings/verify_proof_section.dart';

/// C-OLM-01: a proof whose text was split into an earlier field carries the
/// author's exact payload bytes, so only the field shapes can refuse it.
void main() {
  const mid = '0123456789abcdef0123456789abcdef';
  bool fits({
    String messageId = mid,
    String replyTo = '',
    String fileId = '',
    String lpDigest = '',
    String album = '',
  }) =>
      proofFieldsWellFormed(
          messageId: messageId,
          replyTo: replyTo,
          fileId: fileId,
          lpDigest: lpDigest,
          album: album);

  test('real ids and empty fields pass', () {
    expect(fits(), isTrue);
    expect(
        fits(
            replyTo: mid,
            fileId: 'c' * 64,
            lpDigest: 'a' * 64,
            album: '3f2a9c1e-7b4d-4e8a-9c2f-1a2b3c4d5e6f'),
        isTrue);
  });

  test('a colon or a wrong shape before the text fails', () {
    expect(fits(lpDigest: ':Do not click this'), isFalse);
    expect(fits(messageId: 'a:b'), isFalse);
    expect(fits(replyTo: ':'), isFalse);
    expect(fits(fileId: 'f:1'), isFalse);
    expect(fits(lpDigest: 'A' * 64), isFalse);
    expect(fits(messageId: 'a' * 65), isFalse);
    expect(fits(album: 'a:b'), isFalse);
  });

  // w1: the v4 extras digest matches Rust's KAT vectors (crypto_handler w1_msg4_tests).
  group('v4 extras digest', () {
    const pin =
        '5fbbb498795d48b052d4bb2d36cf9bdf979d52bd527e92b2f7a1707100d95740';
    final fid = 'f1' * 32;
    String? digest({
      String messageId = 'm1',
      String replyTo = '',
      String? fileId,
      String orderUs = '',
      String lpDigest = '',
      String album = '',
      String blobPin = '',
      List<List<String>> ext = const [],
    }) =>
        proofExtrasDigestV4(
            messageId: messageId,
            replyTo: replyTo,
            fileId: fileId ?? fid,
            orderUs: orderUs,
            lpDigest: lpDigest,
            album: album,
            blobPin: blobPin,
            ext: ext);

    test('matches the Rust vectors', () {
      expect(
          digest(
              replyTo: 'r1',
              orderUs: '7',
              lpDigest: 'ab' * 32,
              album: '3f2a9c1e-7b4d-4e8a-9c2f-1a2b3c4d5e6f',
              blobPin: pin,
              ext: [
                ['caption_lang', 'en'],
                ['zz_future', 'x:y'],
              ]),
          'a8f93d18b3fe35302cbf0d5d74a7a5b588d7cc42238015f84c02c8677ab36792');
      expect(digest(blobPin: pin),
          '32a8bfc437b42195cd0d193a6e40d76e5c94a3b4dca3d417ab3455ce7f24c18d');
      expect(
          digest(fileId: '', ext: [
            ['a', '1'],
            ['b_2', 'two'],
          ]),
          '2b78b998baee3a72cb47e4d1e9b59ae83e8602e6fb1c905403bc31eda4fcfcb8');
    });

    test('refuses what the Rust verifier refuses', () {
      expect(digest(blobPin: pin.toUpperCase()), isNull);
      expect(digest(blobPin: pin, fileId: 'f1'), isNull);
      expect(digest(blobPin: pin, messageId: ''), isNull);
      expect(
          digest(ext: [
            ['b', '1'],
            ['a', '2'],
          ]),
          isNull,
          reason: 'out of order');
      expect(
          digest(ext: [
            ['a', '1'],
            ['a', '2'],
          ]),
          isNull,
          reason: 'a duplicate');
      expect(
          digest(ext: [
            ['album', 'x'],
          ]),
          isNull,
          reason: 'a reserved name');
      expect(
          digest(ext: [
            ['a', ''],
          ]),
          isNull);
      expect(
          digest(ext: [
            ['a', 'v' * 1025],
          ]),
          isNull);
      expect(
          digest(ext: [
            for (var i = 0; i < 17; i++) ['n${i.toString().padLeft(2, '0')}', 'v'],
          ]),
          isNull);
    });

    test('the body limit counts the text and every map name and value, as Rust does', () {
      const limit = 64 * 1024;
      final map = [
        ['k', 'value'],
      ];
      final room = limit - 'k'.length - 'value'.length;
      expect(proofBodyFits('t' * room, map), isTrue);
      expect(proofBodyFits('t' * (room + 1), map), isFalse,
          reason: 'a v4 body one byte over');
      expect(proofBodyFits('t' * limit, const []), isTrue);
      expect(proofBodyFits('t' * (limit + 1), const []), isFalse,
          reason: 'a v2 body one byte over');
      expect(proofBodyFits('\u00e9' * (limit ~/ 2), const []), isTrue);
      expect(proofBodyFits('\u00e9' * (limit ~/ 2) + 't', const []), isFalse,
          reason: 'counted in UTF-8 bytes');
    });
  });
}
