import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/event_provider.dart';

/// The DM sync sweep is the auto-download for files sent while we were away
/// (#41), so it pulls only what the setting would take. A storage-node file
/// can be far larger than a peer could ever send, and the sweep must never
/// start one over the threshold (S6 finding 1, R-SN-22).
void main() {
  const mib = 1024 * 1024;

  test('a file over the threshold waits for its Download tap', () {
    expect(
        dmSweepKeeps(name: 'clip.mp4', ext: 'mp4', sizeBytes: 170 * mib, thresholdMb: 169),
        isFalse);
    expect(
        dmSweepKeeps(name: 'clip.mp4', ext: 'mp4', sizeBytes: 4096 * mib, thresholdMb: 169),
        isFalse);
  });

  test('a file the setting takes is swept', () {
    expect(
        dmSweepKeeps(name: 'clip.mp4', ext: 'mp4', sizeBytes: 169 * mib, thresholdMb: 169),
        isTrue);
    expect(dmSweepKeeps(name: 'a.png', ext: 'png', sizeBytes: 1000, thresholdMb: 50), isTrue);
  });

  test('auto-download off sweeps only genuine voice notes', () {
    expect(dmSweepKeeps(name: 'a.png', ext: 'png', sizeBytes: 1000, thresholdMb: 0), isFalse);
    expect(
        dmSweepKeeps(name: 'voice_1700000000.ogg', ext: 'ogg', sizeBytes: 90000, thresholdMb: 0),
        isTrue);
    expect(
        dmSweepKeeps(name: 'voice_1700000000.ogg', ext: 'exe', sizeBytes: 90000, thresholdMb: 0),
        isFalse,
        reason: 'name, extension and size must all agree');
  });

  test('a voice note stays exempt above a small threshold', () {
    expect(
        dmSweepKeeps(name: 'voice_1700000000.ogg', ext: 'ogg', sizeBytes: 2 * mib, thresholdMb: 1),
        isTrue);
  });
}
