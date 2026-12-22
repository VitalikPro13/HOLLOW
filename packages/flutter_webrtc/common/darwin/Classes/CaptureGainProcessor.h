#import <Foundation/Foundation.h>
#import "AudioProcessingAdapter.h"

NS_ASSUME_NONNULL_BEGIN

/**
 * Hollow fork: the capture post-processor, run AFTER the platform's echo
 * canceller (VPIO on iOS, WebRTC's APM on macOS; AGC stays off). The voice
 * chain itself (noise suppression, high-pass, EQ, de-esser, leveler, upward
 * compressor, compressor, limiter) is ONE Rust implementation in hollow_core,
 * resolved with dlsym; this class is the glue around it: settings hand-off,
 * the handle's lifetime, the #160 input gate and the level readouts. The
 * darwin twin of common/cpp/src/flutter_capture_gain_processor.cc: keep the
 * two in step.
 *
 * audioProcessingProcess: runs on the realtime audio thread (no allocation,
 * no lock). Frames pass through untouched until a voice handle exists, and
 * whenever hollow_core lacks the chain.
 */
@interface CaptureGainProcessor : NSObject <ExternalAudioProcessingDelegate>

/** The whole chain's settings (seam 1 JSON), stored for the next handle and
 *  applied to the live one. NO when Rust could not parse it (chain
 *  unchanged). Starts the background create when no handle exists; a capture
 *  start always sends it. */
- (BOOL)setVoiceChain:(NSString *)json;

/** Starts a background create when hollow_core has the chain, settings were
 *  given and there is no handle, or the live capture rate moved away from
 *  the handle's. [retryFailed] also retries a create that failed before. */
- (void)ensureVoice:(BOOL)retryFailed;

/** Mic muted: the leveler must not learn from what the mic hears while the
 *  track is disabled. Thread-safe. */
- (void)setMuted:(BOOL)muted;

/** Share audio active on this device: adaptation holds for the whole share.
 *  Thread-safe. */
- (void)setServoHold:(BOOL)hold;

/** Live readouts, polled several times a second in a call: levelDb (capture
 *  RMS before the chain, decaying peak-hold, dBFS), vad (the chain's voice
 *  probability, -1 without one), gateOpen/inputDb (#160), voice (the chain's
 *  state and stats; frames > 0 is the proof it ran) and the stream shape and
 *  sentinels (rate, bufferSize, chainEmaMs, captureGaps, worstGapMs). Also
 *  asks for a handle at the live rate (ensureVoice:NO). */
- (NSDictionary<NSString *, id> *)captureLevel;

/** Manual input threshold (#160), as the C++ port's SetInputGate: on, the
 *  capture leaves as silence until a 2.5 ms block of it, as it reaches this
 *  processor (after VPIO's echo canceller, before the voice chain), rises to
 *  [thresholdDb] dBFS, and closes once a 400 ms hold runs out; off, the
 *  audio is never touched once a gate switched off has ramped back to full
 *  sound. Thread-safe, live. */
- (void)setInputGate:(BOOL)enabled thresholdDb:(float)thresholdDb;
/** Whether the gate passed the last frame (YES while it is off). */
- (BOOL)inputGateOpen;
/** Decaying peak-hold of the level the gate judges, dBFS (-100 while off). */
- (float)inputGateLevelDb;

/** The mic test's offline render (issue #40), the twin of the C++ port's
 *  RenderVoiceWavOffline: a processor of its own (never the one a call may
 *  own) over the mono 16-bit PCM WAV at [inPath], set to [json], written to
 *  [outPath]. Nil when done, else the reason; a chain that could not start or
 *  run is one, so the raw take never plays as processed. Blocking file and
 *  DSP work: never on the main thread. */
+ (nullable NSString *)renderVoiceWav:(NSString *)inPath
                                    to:(NSString *)outPath
                              settings:(NSString *)json
                             inputGate:(BOOL)inputGate
                           thresholdDb:(float)thresholdDb;

/** Handle swap (#176): publish returns the handle it replaced; retire frees
 *  it once no frame or settings/stats call can still be inside it. */
- (void *_Nullable)publishVoiceHandle:(void *_Nullable)handle rate:(int)rate;
- (void)retireVoiceHandle:(void *_Nullable)old;
/** Whether a background create still runs. */
- (BOOL)createRunning;
/** Test hook: handles freed through retireVoiceHandle:. */
- (int)retiredVoiceHandles;

@end

NS_ASSUME_NONNULL_END
