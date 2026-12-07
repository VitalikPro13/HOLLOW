package com.cloudwebrtc.webrtc.audio;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;

/**
 * Hollow fork addition: a capture-post-processor that runs AFTER WebRTC's own
 * APM (AGC/NS/EC) on the local microphone. WebRTC's AGC normalizes to a
 * conservative target (~-18 dBFS), so calls come out quieter than users
 * expect. The prebuilt WebRTC AAR exposes no AGC target-level knob, so this
 * post-processor is where the missing loudness/polish is added.
 *
 * Two modes, switched live via {@link #setEnhance}:
 * <ul>
 *   <li>enhance OFF (legacy): flat makeup gain + a -3 dBFS soft limiter.</li>
 *   <li>enhance ON (default from the app): a STATIC broadcast voice chain —
 *   trim -> EQ (HP 100 Hz 24 dB/oct, low shelf 110 Hz +6 dB, peaking 291/-3,
 *   3k/+2, 7k/+3.5, 12k/+1.5 dB) -> [dynamic mode only: fused gate + upward
 *   compression] -> compressor (-24 dBFS, 3:1, 10/100 ms, +12.5 dB makeup)
 *   -> smoothed peak limiter (-1 dBFS) -> tanh safety net.
 *   All parameters are FIXED (no adaptive leveler): fixed biquads cannot
 *   zipper, and the single compressor uses the Giannoulis decoupled smooth
 *   detector — the anti-crackle rules from the reverted adaptive chain.
 *   Java port of common/cpp/src/flutter_capture_gain_processor.cc — keep
 *   them in sync.</li>
 * </ul>
 *
 * {@link #process} runs on the realtime audio thread, so it is allocation-free
 * and lock-free; gain/enhance are volatile reads and can be updated live
 * mid-call.
 */
public class CaptureGainProcessor
        implements AudioProcessingAdapter.ExternalAudioFrameProcessing {

    // WebRTC's APM delivers float PCM in int16 scale (~ +/-32768), not +/-1.0.
    private static final float FULL_SCALE = 32768.0f;

    // --- Legacy (enhance OFF) path: flat gain + -3 dBFS soft limiter. ------
    private static final float LEGACY_CEILING = 0.7079f * FULL_SCALE; // ~23197
    private static final float LEGACY_KNEE = 0.6f * LEGACY_CEILING;
    private static final float LEGACY_RANGE = LEGACY_CEILING - LEGACY_KNEE;

    // --- Enhance path -------------------------------------------------------
    // The mic-gain slider's "100%" is a linear 2.0 (kMicGainDisplayUnit); in
    // enhance mode the chain owns the loudness so the slider is a trim.
    private static final float ENHANCE_TRIM_SCALE = 0.5f;

    // EQ (Vitalik's Adobe Audition curve).
    private static final float HP_FREQ = 100.0f;
    private static final float HP_Q1 = 0.54119610f; // 4th-order Butterworth
    private static final float HP_Q2 = 1.30656296f;
    private static final float SHELF_FREQ = 110.0f;
    private static final float SHELF_GAIN_DB = 6.0f;
    private static final float[] PEAK_FREQ = {291.0f, 3000.0f, 7005.0f, 12000.0f};
    private static final float[] PEAK_GAIN_DB = {-3.0f, 2.0f, 3.5f, 1.5f};
    private static final float[] PEAK_Q = {1.5f, 1.5f, 2.0f, 2.0f};

    // Compressor: -24 dBFS, 3:1, 10/100 ms, 6 dB knee. Makeup gain is
    // RUNTIME-set (makeupDb, the user's "strength" knob); 12 dB default.
    // Pass 2 / RVox retune 2026-07-06: -18 -> -24 so the servo's -21 dBFS point
    // sits above threshold and the compressor works. KEEP IN SYNC w/ C++/darwin.
    private static final float COMP_THRESHOLD_DB = -24.0f;
    private static final float COMP_RATIO = 3.0f;
    private static final float COMP_ATTACK_MS = 10.0f;
    private static final float COMP_RELEASE_MS = 100.0f;
    private static final float COMP_KNEE_DB = 6.0f;

    // Limiter: -1 dBFS ceiling, gain-smoothed, plus a tanh safety net.
    private static final float LIM_CEILING = 0.8913f * FULL_SCALE; // ~29206
    private static final float LIM_ATTACK_MS = 1.0f;
    private static final float LIM_RELEASE_MS = 100.0f;
    private static final float SAFETY_KNEE = 0.85f * LIM_CEILING;
    private static final float SAFETY_RANGE = LIM_CEILING - SAFETY_KNEE;

    // --- Gate + upward compression (dynamic mode only) ---------------------
    // Port of the fused stage in flutter_capture_gain_processor.cc — KEEP IN
    // SYNC (full design + timing rationale documented there). Sits between
    // the EQ and the compressor, driven by ONE shared fast/slow envelope:
    // upward compression (3:1 toward the speech point, capped +8 dB) lifts
    // word tails / soft speech, gated by SNR above a min-statistics floor
    // tracker AND positive-only 3-8 Hz syllabic modulation; a soft downward
    // expander (4:1, capped -14 dB) cuts the between-words floor.
    private static final float UP_ENV_ATTACK_MS = 1.0f;
    private static final float UP_ENV_RELEASE_MS = 25.0f;
    private static final float UP_THRESHOLD_DB = -15.0f; // harness-calibrated
    private static final float UP_RATIO = 3.0f;
    private static final float UP_MAX_BOOST_DB = 8.0f;
    private static final float UP_KNEE_DB = 6.0f;
    private static final float UP_BOOST_ATTACK_MS = 50.0f;
    private static final float UP_BOOST_RELEASE_MS = 4.0f;
    private static final float FLOOR_WINDOW_MS = 750.0f;
    private static final float FLOOR_SMOOTH_MS = 100.0f;
    private static final float SNR_ZERO_DB = 6.0f;
    private static final float SNR_FULL_DB = 12.0f;
    private static final float MOD_SLOW_MS = 250.0f;
    private static final float MOD_AVG_MS = 400.0f;
    private static final float MOD_CLAMP_DB = 6.0f;
    private static final float MOD_ZERO_DB = 1.0f;
    private static final float MOD_FULL_DB = 3.0f;
    // Gate threshold = LOWER of the absolute ceiling and tracked-floor +
    // 10 dB (absolute-only gating ate quiet speech on weak mics whose servo
    // trim is pinned at +12 — see the C++ port's constants block).
    private static final float GATE_THRESHOLD_DB = UP_THRESHOLD_DB - 17.0f;
    private static final float GATE_ABOVE_FLOOR_DB = 10.0f;
    private static final float GATE_RATIO = 4.0f;
    private static final float GATE_MAX_CUT_DB = 14.0f;
    private static final float GATE_KNEE_DB = 6.0f;
    private static final float GATE_OPEN_MS = 8.0f;
    private static final float GATE_CLOSE_MS = 60.0f;
    // RNNoise voice-probability presence: replaces SNR+modulation presence
    // for the upward boost while the AI-NS engine is actively denoising
    // (breath discrimination). KEEP IN SYNC with the C++ port's constants
    // block — full rationale there.
    private static final float VAD_ZERO_PROB = 0.40f;
    private static final float VAD_FULL_PROB = 0.75f;

    // --- De-esser (both enhance modes) -------------------------------------
    // Port of the de-esser in flutter_capture_gain_processor.cc — KEEP IN
    // SYNC (design + placement rationale documented there). AFTER the
    // compressor, BEFORE the limiter: split v = lp + hf at a fixed lowpass,
    // duck ONLY hf, keyed on the ratio of a TRUE 24 dB/oct highpass detector
    // to the fullband envelope, times a level gate.
    private static final float DEESS_SPLIT_FREQ = 4800.0f;
    private static final float DEESS_ENV_ATTACK_MS = 1.0f;
    private static final float DEESS_ENV_RELEASE_MS = 40.0f;
    private static final float DEESS_RATIO_ZERO_DB = -10.0f;
    private static final float DEESS_RATIO_FULL_DB = -3.0f;
    private static final float DEESS_LEVEL_FLOOR_DB = -40.0f;
    private static final float DEESS_LEVEL_RAMP_DB = 6.0f;
    private static final float DEESS_MAX_CUT_DB = 10.0f;
    private static final float DEESS_CUT_ATTACK_MS = 2.0f;
    private static final float DEESS_CUT_RELEASE_MS = 40.0f;

    // Dynamic mode: a slow speech-gated RMS meter servos ONE input trim so
    // any mic lands at the calibrated speech level (~-28 dBFS RMS at the
    // compressor input — the Shure MV6 golden reference, 2026-07-02).
    // Frame-rate decisions, dB slew limits, per-sample de-zipper; the manual
    // gain/strength knobs are ignored while active.
    // Pass 2 / RVox retune 2026-07-06: -28 -> -21 target + 3.6 -> 9 makeup ->
    // ~-16 LUFS (voice standard). AGC now off -> hotter raw mic -> servo mostly
    // cuts to reach -21 (has -20 dB cut range). KEEP IN SYNC w/ C++/darwin.
    private static final float DYN_TARGET_RMS_DB = -21.0f;
    private static final float DYN_MAKEUP_DB = 12.5f; // -> -16 dBFS (harness-verified)
    private static final float DYN_SPEECH_FLOOR_DB = -55.0f;
    private static final float DYN_METER_TAU_SEC = 2.0f;
    private static final float DYN_UP_DB_PER_SEC = 3.0f;
    private static final float DYN_DOWN_DB_PER_SEC = 9.0f;
    private static final float DYN_TRIM_MIN_DB = -20.0f; // cut wider than boost
    private static final float DYN_TRIM_MAX_DB = 12.0f;
    private static final float DYN_SMOOTH_MS = 5.0f;

    // Crackle insurance.
    private static final float DENORMAL = 1e-15f;
    private static final float LOG_FLOOR = 1e-9f;
    // Capture level meter (issue #37): how fast the peak-hold falls once you
    // stop talking. 40 dB/s empties it in ~1.5 s from a speech peak — slow
    // enough that a ~5 Hz UI poll never misses a syllable, fast enough that
    // the indicator drops with the voice. KEEP IN SYNC with the other ports.
    private static final float LEVEL_DECAY_DB_PER_FRAME = 0.4f;
    private static final float LEVEL_FLOOR_DB = -100.0f;

    private static final int MAX_CHANNELS = 2;
    private static final int NUM_EQ_STAGES = 7; // hp1, hp2, shelf, 4 peaks
    // Per-frame gain trace for the split-band path.
    private static final int MAX_BAND_LEN = 1024;

    private volatile float gain = 1.0f;
    private volatile boolean enhance = false;
    private volatile float makeupDb = 12.0f;
    private volatile boolean dynamic = false;
    private volatile boolean muted = false;
    private volatile boolean servoHold = false;

    // AI noise suppression (RNNoise default / DFN3 optional) — mirrors the
    // C++ port's fields. The handle is created on a background thread and
    // lives until an engine SWAP publishes a replacement (the old handle
    // deliberately leaks — the audio thread may still be inside it); the
    // audio thread only does volatile reads.
    private volatile boolean noiseSuppressAi = false;
    private volatile long dfnHandle = 0;
    /** Engine id of the PUBLISHED handle (-1 = none yet). */
    private volatile int dfnEngine = -1;
    private final java.util.concurrent.atomic.AtomicBoolean dfnCreateInFlight =
            new java.util.concurrent.atomic.AtomicBoolean(false);
    private volatile boolean dfnBailed = false;
    private volatile boolean dfnFormatOk = true;
    // DFN realtime watchdog. Single writer (audio thread); volatile so the
    // status getter can report frames/cost from the platform thread.
    private volatile float dfnMsEma = 0f;
    private volatile int dfnFrames = 0;
    private boolean dfnFormatLogged = false;
    // Raw capture shape as last seen by process() — stored even with DFN
    // off so the status getter can say WHY a format was rejected.
    private volatile int lastBands = 0;
    private volatile int lastCount = 0;
    // Speech presence for THIS frame from the AI-NS engine (RNNoise's voice
    // probability; -1 = unavailable). Written by maybeProcessDfn and read
    // by gateUpwardGainDb in the SAME process() call on the audio thread.
    private float vadPresence = -1f;
    // Status-getter diagnostic mirror.
    private volatile float dfnVad = -1f;
    // Capture loudness for the speaking indicator (issue #37): decaying
    // peak-hold of the frame RMS in dBFS. Single audio-thread writer;
    // the platform thread reads it via captureLevel().
    private volatile float levelDb = -100f;
    // Input gate (#160): settings from the platform thread, readouts from
    // the audio thread, the rest audio-thread state (where this frame first
    // crossed the line, frames of hold left, the gain ramp, whether the gate
    // ran last frame, whether the stream has run a frame yet). Volatile
    // already orders the threshold before the switch. KEEP IN SYNC with the
    // C++ and darwin ports.
    private volatile boolean inputGate = false;
    private volatile float inputGateDb = -50f;
    private volatile boolean inputGateOpen = true;
    private volatile float inputGateLevelDb = -100f;
    private int inputGateOnset = -1;
    private int inputGateHoldLeft = 0;
    private float inputGateGain = 0f;
    private boolean inputGateRan = false;
    private boolean inputGateFresh = true;
    // -- Performance sentinels (see process()). Quiet by default: each
    // anomaly logs ONCE (latched boolean); counters ride the status map.
    // volatile: single audio-thread writer, status getter reads from the
    // platform thread. KEEP IN SYNC with the C++ and darwin ports.
    private volatile float chainMsEma = 0f;
    private volatile int chainFrames = 0;
    private volatile int captureGaps = 0;
    private volatile int worstGapMs = 0;
    private boolean chainOverrunLogged = false;
    private boolean captureGapLogged = false;
    // Last process() entry time (audio thread only; 0 = fresh stream so idle
    // time between capture sessions never counts as a gap).
    private long lastProcessNs = 0;

    // Dynamic-mode servo (single mic — one servo, not per-channel).
    private float dynMeterDb;
    private boolean dynMeterPrimed;
    private float dynTrimDb;
    private float dynTrimLin = 1.0f;
    private float dynSmoothAlpha;
    // Per-sample trim trace, shared time-aligned across channels/bands.
    private final float[] trimBuf = new float[MAX_BAND_LEN];

    // Per-channel biquad coefficients (identical per channel) + state.
    private final float[] cB0 = new float[NUM_EQ_STAGES];
    private final float[] cB1 = new float[NUM_EQ_STAGES];
    private final float[] cB2 = new float[NUM_EQ_STAGES];
    private final float[] cA1 = new float[NUM_EQ_STAGES];
    private final float[] cA2 = new float[NUM_EQ_STAGES];
    private final float[][] eqX1 = new float[MAX_CHANNELS][NUM_EQ_STAGES];
    private final float[][] eqX2 = new float[MAX_CHANNELS][NUM_EQ_STAGES];
    private final float[][] eqY1 = new float[MAX_CHANNELS][NUM_EQ_STAGES];
    private final float[][] eqY2 = new float[MAX_CHANNELS][NUM_EQ_STAGES];
    private final float[] compY1 = new float[MAX_CHANNELS];
    private final float[] compYl = new float[MAX_CHANNELS];
    private final float[] limGr = new float[MAX_CHANNELS];
    private final float[] bandGain = new float[MAX_BAND_LEN];
    // Fused gate + upward-compression stage state (dynamic mode only).
    private final float[] upEnv = new float[MAX_CHANNELS];
    private final float[] upBoostDb = new float[MAX_CHANNELS];
    private final float[] gateCutDb = new float[MAX_CHANNELS];
    private final float[] modSlowDb = new float[MAX_CHANNELS];
    private final float[] modDepthDb = new float[MAX_CHANNELS];
    private final float[] upFloorDb = new float[MAX_CHANNELS];
    private final float[] floorSubMinDb = new float[MAX_CHANNELS];
    private final float[] floorPrevMinDb = new float[MAX_CHANNELS];
    private final int[] floorCount = new int[MAX_CHANNELS];
    // De-esser (both enhance modes): filter coefficients (shared) + state
    // {x1,x2,y1,y2} per channel, envelopes and smoothed cut.
    private final float[] deLpCoef = new float[5]; // b0,b1,b2,a1,a2
    private final float[] deHpCoef = new float[5];
    private final float[][] deLpState = new float[MAX_CHANNELS][4];
    private final float[][] deHp1State = new float[MAX_CHANNELS][4];
    private final float[][] deHp2State = new float[MAX_CHANNELS][4];
    private final float[] deEnvHf = new float[MAX_CHANNELS];
    private final float[] deEnvFb = new float[MAX_CHANNELS];
    private final float[] deCutDb = new float[MAX_CHANNELS];

    private int sampleRate = 48000;
    private int channels = 1;
    private float compAlphaA;
    private float compAlphaR;
    private float limAlphaA;
    private float limAlphaR;
    private float upEnvAlphaA;
    private float upEnvAlphaR;
    private float upBoostAlphaUp;
    private float upBoostAlphaDn;
    private float gateAlphaOpen;
    private float gateAlphaClose;
    private float modSlowAlpha;
    private float modAvgAlpha;
    private float floorSmoothAlpha;
    private int floorWinSamples = 36000;
    private float deEnvAlphaA;
    private float deEnvAlphaR;
    private float deCutAlphaA;
    private float deCutAlphaR;

    public CaptureGainProcessor() {
        setupFilters(sampleRate);
        resetState();
    }

    /**
     * Linear makeup-gain multiplier (1.0 = transparent in legacy mode; in
     * enhance mode rescaled so the slider's "100%" (2.0) is unity trim).
     * Thread-safe.
     */
    public void setGain(float gain) {
        this.gain = gain;
    }

    /** Enables the EQ+compressor+limiter voice chain. Thread-safe, live. */
    public void setEnhance(boolean enabled) {
        this.enhance = enabled;
    }

    /**
     * Compressor makeup gain (dB) for the enhance chain — the "strength"
     * knob (0 = no loudness boost, 12 = default). Thread-safe, live.
     */
    public void setEnhanceMakeup(float db) {
        this.makeupDb = db;
    }

    /**
     * Dynamic mode: a slow speech-gated RMS meter servos the input trim so
     * any mic lands at the calibrated speech level; the manual gain/strength
     * knobs are ignored while active. Thread-safe, live.
     */
    public void setEnhanceDynamic(boolean enabled) {
        this.dynamic = enabled;
    }

    /**
     * Mic muted: FREEZE the dynamic servo's meter/trim adaptation. The APM
     * capture path keeps running on real mic input while the outbound track
     * is disabled, and whatever the mic hears while muted (e.g. shared music
     * on the speakers) is by definition not call speech — adapting to it
     * slams the trim down and the voice comes back buried on unmute.
     * Thread-safe, live.
     */
    public void setMuted(boolean muted) {
        this.muted = muted;
    }

    /**
     * Screen-share audio is ACTIVE somewhere on this device (sharing WITH
     * audio, or playing a received share): room/speaker bleed passes the
     * servo's speech floor continuously, so even between unmuted words it
     * would re-calibrate to the music and bury the voice. Freeze adaptation
     * for the whole share; the pre-share speech calibration holds.
     * Thread-safe, live.
     */
    public void setServoHold(boolean hold) {
        this.servoHold = hold;
    }

    /**
     * AI noise suppression (RNNoise default / DFN3 via {@code engine}, both
     * behind hollow_core's JNI exports + the Rust format adapter,
     * HOLLOW_PLAN ~2008): runs at the HEAD of process() — post-APM-AEC,
     * before the enhancement chain. The first enable spawns a one-shot
     * background create (RNNoise instant; DFN3 measured ~15 s on a Pixel);
     * frames pass through untouched until ready. A later call with a
     * DIFFERENT engine performs a live swap (new handle published over the
     * old one, latches reset). Thread-safe, live.
     */
    public void setNoiseSuppressAi(boolean enabled, int engine,
            float attenLimDb, float postFilterBeta) {
        noiseSuppressAi = enabled;
        if (!enabled || !DfnBridge.available()) {
            return;
        }
        final long h = dfnHandle;
        if (h != 0 && dfnEngine == engine) {
            // Right engine already loaded: live parameter update (lock-free
            // FFI staging).
            DfnBridge.setAttenLim(h, attenLimDb);
            DfnBridge.setPostFilterBeta(h, postFilterBeta);
            return;
        }
        if (!dfnCreateInFlight.compareAndSet(false, true)) {
            return; // create already in flight
        }
        new Thread(() -> {
            final long handle = DfnBridge.createEngine(engine);
            if (handle != 0) {
                DfnBridge.setAttenLim(handle, attenLimDb);
                DfnBridge.setPostFilterBeta(handle, postFilterBeta);
                // Publish + reset the latches/watchdog: a new engine
                // deserves a fresh verdict (a DFN3 realtime bail must not
                // condemn the RNNoise it was swapped for).
                dfnFrames = 0;
                dfnMsEma = 0f;
                dfnBailed = false;
                dfnFormatOk = true;
                dfnEngine = engine;
                dfnHandle = handle;
            }
            dfnCreateInFlight.set(false);
        }, "hollow-dfn-load").start();
    }

    /**
     * Live mic loudness for the speaking indicator (issue #37):
     * {levelDb: decaying peak-hold of the capture RMS in dBFS, -100 =
     * silence, vad: DFN/RNNoise voice probability 0..1, -1 when the
     * denoiser is off}. Polled several times a second during a call, so it
     * stays two volatile reads and is NOT folded into the status map.
     */
    public java.util.Map<String, Object> captureLevel() {
        final java.util.HashMap<String, Object> res = new java.util.HashMap<>();
        res.put("levelDb", (double) levelDb);
        res.put("vad", (double) dfnVad);
        res.put("gateOpen", inputGateOpen);
        res.put("inputDb", (double) inputGateLevelDb);
        return res;
    }

    /**
     * Manual input threshold (#160), as the C++ port's SetInputGate: on, the
     * capture leaves as silence until a 2.5 ms block of it, as it reaches
     * this processor (the VOICE_COMMUNICATION source's own processing done,
     * before the denoiser and the chain), rises to {@code thresholdDb} dBFS,
     * and closes once a 400 ms hold runs out; off, the audio is never touched
     * once a gate switched off has ramped back to full sound. Thread-safe,
     * live.
     */
    public void setInputGate(boolean enabled, float thresholdDb) {
        inputGateDb = thresholdDb;
        inputGate = enabled;
    }

    /** Whether the gate passed the last frame (true while it is off). */
    public boolean inputGateOpen() {
        return inputGateOpen;
    }

    /** Decaying peak-hold of the level the gate judges, dBFS (-100 while off). */
    public float inputGateLevelDb() {
        return inputGateLevelDb;
    }

    /** DFN status snapshot for the Dart WebRTC-NS fallback logic. */
    public java.util.Map<String, Object> noiseSuppressAiStatus() {
        final boolean enabled = noiseSuppressAi;
        final boolean ready = dfnHandle != 0;
        final boolean bailed = dfnBailed;
        final boolean formatOk = dfnFormatOk;
        final java.util.HashMap<String, Object> res = new java.util.HashMap<>();
        res.put("available", DfnBridge.available());
        res.put("enabled", enabled);
        res.put("ready", ready);
        res.put("bailed", bailed);
        res.put("formatOk", formatOk);
        res.put("active", enabled && ready && !bailed && formatOk);
        // frames > 0 is the proof the engine is actually denoising the mic.
        res.put("frames", dfnFrames);
        res.put("emaMs", (double) dfnMsEma);
        // Engine id of the published handle (-1 = none): 0 RNNoise, 1 DFN3.
        res.put("engine", dfnEngine);
        // Voice probability of the last denoised frame (-1 = none) —
        // proves the RNNoise VAD is feeding the chain's speech gate.
        res.put("vad", (double) dfnVad);
        // Raw capture shape — says WHY a format was rejected.
        res.put("rate", sampleRate);
        res.put("channels", channels);
        res.put("bands", lastBands);
        res.put("bufferSize", lastCount);
        // Performance sentinels: smoothed WHOLE-chain cost per 10 ms frame,
        // and capture-gap count/worst (>30 ms between process() calls).
        res.put("chainEmaMs", (double) chainMsEma);
        res.put("captureGaps", captureGaps);
        res.put("worstGapMs", worstGapMs);
        return res;
    }

    /**
     * Head-of-chain AI-NS step (audio thread only). Keep behavior-identical
     * to FlutterCaptureGainProcessor::ProcessDfn in the C++ port: the
     * buffer is fullband mono (see the layout note at the call below), so
     * the Rust adapter (ABI v2) runs its direct-48 kHz or 16 kHz-resample
     * path. rc 4 = a rate the adapter can't convert (frame untouched,
     * latch formatOk for the WebRTC-NS fallback); other nonzero = engine
     * error (latch session bypass).
     */
    private void maybeProcessDfn(int numBands, ByteBuffer buffer, int count) {
        // Shape breadcrumbs for the status getter (stored even with AI NS
        // off).
        lastBands = numBands;
        lastCount = count;
        // Default: no engine VAD this frame — every early-out below leaves
        // the gate stage on its own SNR+modulation presence.
        vadPresence = -1f;
        dfnVad = -1f;
        if (!noiseSuppressAi || dfnBailed) {
            return;
        }
        final long h = dfnHandle;
        if (h == 0) {
            return; // engine still loading (or unavailable) — pass through
        }
        if (!buffer.isDirect()) {
            dfnFormatOk = false;
            if (!dfnFormatLogged) {
                dfnFormatLogged = true;
                android.util.Log.w("hollow_dfn",
                        "capture buffer is not direct — AI NS bypassed");
            }
            return;
        }
        // CRITICAL — the buffer is ALWAYS live FULLBAND mono, never split
        // bands: the AAR's ExternalAudioProcessor (webrtc-sdk
        // sdk/android/src/jni/pc/external_audio_processor.cc) passes
        // audio->channels()[0] — the merged channel-0 samples, count = one
        // 10 ms frame at sampleRate — while numBands is the APM's INTERNAL
        // split count, not this buffer's layout. Passing numBands through
        // as if the buffer were banded runs filterbank synthesis on raw
        // PCM chunks = spectral garbage (the 2026-07-18 Pixel "pixelated
        // mic" field test).
        final long t0 = System.nanoTime();
        final int rc = DfnBridge.processDirectEx(
                h, buffer, count, /*numBands=*/1, sampleRate, /*channels=*/1);
        final float ms = (System.nanoTime() - t0) / 1_000_000.0f;
        if (rc == 4) {
            dfnFormatOk = false;
            if (!dfnFormatLogged) {
                dfnFormatLogged = true;
                android.util.Log.w("hollow_dfn",
                        "unsupported capture shape (bands=" + numBands
                                + " rate=" + sampleRate + " count=" + count
                                + " chans=" + channels
                                + ") — AI NS bypassed");
            }
            return;
        }
        dfnFormatOk = true;
        if (rc != 0) {
            dfnBailed = true;
            android.util.Log.w("hollow_dfn",
                    "process rc=" + rc + " — bypassed for session");
            return;
        }
        // Frame denoised: pick up the engine's voice probability for the
        // gate stage (RNNoise supplies one; DFN3 returns -1 -> fallback).
        vadPresence = DfnBridge.lastVad(h);
        dfnVad = vadPresence;
        // Realtime watchdog: EMA of per-frame cost, 100-frame warmup grace.
        // Budget is 10 ms; sustained >6 ms latches bypass — this matters
        // most on phones (WebRTC NS is Dart's fallback).
        dfnFrames++;
        dfnMsEma = dfnFrames == 1 ? ms : 0.98f * dfnMsEma + 0.02f * ms;
        if (dfnFrames > 100 && dfnMsEma > 6.0f) {
            dfnBailed = true;
            android.util.Log.w("hollow_dfn", "realtime overrun (EMA "
                    + dfnMsEma + " ms/frame) — bypassed for session");
        }
    }

    @Override
    public void initialize(int sampleRateHz, int numChannels) {
        if (sampleRateHz > 0) {
            sampleRate = sampleRateHz;
        }
        channels = numChannels > 0 ? numChannels : 1;
        setupFilters(sampleRate);
        resetState();
        // Fresh stream: idle time since the last capture session is not a
        // capture gap (the gap sentinel only measures WITHIN a stream).
        lastProcessNs = 0;
        inputGateRan = false;
        inputGateFresh = true;
    }

    @Override
    public void reset(int newRate) {
        if (newRate > 0) {
            sampleRate = newRate;
            setupFilters(sampleRate);
        }
        resetState();
        lastProcessNs = 0;
        inputGateRan = false;
        inputGateFresh = true;
    }

    @Override
    public void process(int numBands, int numFrames, ByteBuffer buffer) {
        if (buffer == null) {
            return;
        }
        // [SENTINEL] capture-gap detector: >30 ms between process() calls
        // (3 lost 10 ms frames) = a HAL stall (the mute-churn signature)
        // seen from the audio side. Log-once; counter + worst ride the
        // status map. KEEP IN SYNC with the C++ and darwin ports.
        final long chainT0 = System.nanoTime();
        if (lastProcessNs > 0) {
            final long gapMs = (chainT0 - lastProcessNs) / 1_000_000L;
            if (gapMs > 30) {
                captureGaps++;
                if (gapMs > worstGapMs) {
                    worstGapMs = (int) gapMs;
                }
                if (!captureGapLogged) {
                    captureGapLogged = true;
                    android.util.Log.w("hollow_sentinel",
                            "[SENTINEL] capture gap " + gapMs
                                    + "ms (first this session; counting "
                                    + "further gaps in status)");
                }
            }
        }
        lastProcessNs = chainT0;

        // Read once per frame: a toggle mid-frame must not judge one half
        // and scale the other.
        final boolean gate = inputGate;
        if (gate) {
            measureInputGate(numBands, buffer);
        }
        processChain(numBands, numFrames, buffer);
        if (gate) {
            applyInputGate(numBands, buffer);
        } else if (inputGateRan) {
            releaseInputGate(numBands, buffer);
        }
        inputGateFresh = false;

        // [SENTINEL] whole-chain cost EMA — same pattern as the DFN
        // watchdog (EMA, 100-frame warmup grace) but for the ENTIRE
        // process() chain. Budget is 10 ms/frame; sustained >2 ms is an
        // anomaly worth one line. Never bails — the chain stays live.
        final float chainMs = (System.nanoTime() - chainT0) / 1_000_000.0f;
        chainFrames++;
        chainMsEma = chainFrames == 1
                ? chainMs
                : 0.98f * chainMsEma + 0.02f * chainMs;
        if (!chainOverrunLogged && chainFrames > 100 && chainMsEma > 2.0f) {
            chainOverrunLogged = true;
            android.util.Log.w("hollow_sentinel",
                    "[SENTINEL] audio chain sustained " + chainMsEma
                            + " ms/frame (10 ms budget)");
        }
    }

    /**
     * The actual per-frame chain (AI-NS + gain/enhance stages). process()
     * is a thin sentinel wrapper around this so the whole-chain cost is
     * measured across every early return.
     */
    /**
     * Capture level meter — port of FlutterCaptureGainProcessor::
     * MeasureCaptureLevel. Frame RMS into a decaying peak-hold, dBFS,
     * measured after the denoiser and before the chain so it tracks the
     * voice rather than the servo's output target. Feeds the speaking
     * indicator (issue #37). KEEP THE CONSTANTS IN SYNC with the other ports.
     */
    private void measureCaptureLevel(int numBands, FloatBuffer fb, int count) {
        final boolean fullbandMono = count == sampleRate / 100;
        final int segLen =
                fullbandMono ? count : (numBands > 1 ? count / numBands : count);
        float held = levelDb - LEVEL_DECAY_DB_PER_FRAME;
        if (segLen > 0) {
            double sumsq = 0.0;
            for (int i = 0; i < segLen; i++) {
                final double v = fb.get(i);
                sumsq += v * v;
            }
            final float rms = (float) Math.sqrt(sumsq / (double) segLen);
            final float rmsDb = (float) (20.0
                    * Math.log10(Math.max(rms, LOG_FLOOR) / FULL_SCALE));
            if (rmsDb > held) {
                held = rmsDb;  // instant attack
            }
        }
        levelDb = Math.max(held, LEVEL_FLOOR_DB);
    }

    // Input gate (#160) timing, as in the C++ port: the hold carries a
    // word's quiet tail and the gaps between words, the open ramp keeps the
    // onset without a click, the close fade runs once the hold is over, and
    // a frame is judged in 2.5 ms blocks so a late onset opens where it
    // starts.
    private static final int INPUT_GATE_HOLD_FRAMES = 40; // 400 ms
    private static final float INPUT_GATE_OPEN_MS = 5f;
    private static final float INPUT_GATE_CLOSE_MS = 25f;
    private static final float INPUT_GATE_BLOCK_MS = 2.5f;

    /** Port of InputGateShape: {segment length, segments}. */
    private int[] inputGateShape(int numBands, int count) {
        if (numBands > 1 && count % numBands == 0) {
            return new int[] {count / numBands, numBands};
        }
        return new int[] {count, 1};
    }

    private float inputGateSamplesPerMs(int numBands, int segLen) {
        final float perMs = numBands > 1 ? segLen / 10f : sampleRate / 1000f;
        return Math.max(1f, perMs);
    }

    /** Port of FlutterCaptureGainProcessor::MeasureInputGate. */
    private void measureInputGate(int numBands, ByteBuffer buffer) {
        if (!inputGateRan) {
            // Switched on: a stream that just started is closed until
            // something is loud; one already sending fades out from full
            // sound, never a click.
            inputGateRan = true;
            inputGateHoldLeft = 0;
            inputGateGain = inputGateFresh ? 0f : 1f;
        }
        final float threshold = inputGateDb;
        final FloatBuffer fb =
                buffer.order(ByteOrder.nativeOrder()).asFloatBuffer();
        final int segLen = inputGateShape(numBands, fb.remaining())[0];
        final int block = Math.max(1, Math.round(
                inputGateSamplesPerMs(numBands, segLen) * INPUT_GATE_BLOCK_MS));
        double total = 0.0;
        int onset = -1;
        for (int start = 0; start < segLen; start += block) {
            final int stop = Math.min(segLen, start + block);
            double sumsq = 0.0;
            for (int i = start; i < stop; i++) {
                final double v = fb.get(i);
                sumsq += v * v;
            }
            total += sumsq;
            if (onset < 0) {
                final float rms = (float) Math.sqrt(sumsq / (double) (stop - start));
                final float db = (float) (20.0
                        * Math.log10(Math.max(rms, LOG_FLOOR) / FULL_SCALE));
                if (db >= threshold) {
                    onset = start;
                }
            }
        }
        inputGateOnset = onset;
        final float rms =
                segLen > 0 ? (float) Math.sqrt(total / (double) segLen) : 0f;
        final float db = (float) (20.0
                * Math.log10(Math.max(rms, LOG_FLOOR) / FULL_SCALE));
        float held = inputGateLevelDb - LEVEL_DECAY_DB_PER_FRAME;
        if (db > held) {
            held = db;
        }
        inputGateLevelDb = Math.max(held, LEVEL_FLOOR_DB);
    }

    /** Port of FlutterCaptureGainProcessor::ApplyInputGate. */
    private void applyInputGate(int numBands, ByteBuffer buffer) {
        final float before = inputGateHoldLeft > 0 ? 1f : 0f;
        final float after;
        int from = 0;
        final boolean open;
        if (inputGateOnset >= 0) {
            from = inputGateOnset;
            after = 1f;
            inputGateHoldLeft = INPUT_GATE_HOLD_FRAMES;
            open = true;
        } else if (inputGateHoldLeft > 0) {
            inputGateHoldLeft--;
            after = 1f;
            open = true;
        } else {
            after = 0f;
            open = false;
        }
        inputGateOpen = open;
        rampInputGate(numBands, buffer, before, from, after, INPUT_GATE_OPEN_MS,
                INPUT_GATE_CLOSE_MS);
    }

    /** Port of FlutterCaptureGainProcessor::ReleaseInputGate. */
    private void releaseInputGate(int numBands, ByteBuffer buffer) {
        inputGateOpen = true;
        inputGateLevelDb = -100f;
        if (inputGateGain < 1f) {
            rampInputGate(numBands, buffer, 1f, 0, 1f, INPUT_GATE_OPEN_MS,
                    INPUT_GATE_OPEN_MS);
        }
        // Pure pass-through from here on: the buffer is not touched again.
        if (inputGateGain >= 1f) {
            inputGateRan = false;
        }
    }

    /**
     * Port of the C++ RampInputGate, run over every band segment from the
     * same start: the gain moves toward {@code before} until {@code from},
     * then toward {@code after}.
     */
    private void rampInputGate(int numBands, ByteBuffer buffer, float before,
            int from, float after, float upMs, float downMs) {
        final FloatBuffer fb =
                buffer.order(ByteOrder.nativeOrder()).asFloatBuffer();
        final int[] shape = inputGateShape(numBands, fb.remaining());
        final int segLen = shape[0];
        final float perMs = inputGateSamplesPerMs(numBands, segLen);
        final float up = 1f / (upMs * perMs);
        final float down = 1f / (downMs * perMs);
        final float start = inputGateGain;
        float g = start;
        for (int s = 0; s < shape[1]; s++) {
            g = start;
            final int base = s * segLen;
            for (int i = 0; i < segLen; i++) {
                final float target = i < from ? before : after;
                if (g < target) {
                    g = Math.min(target, g + up);
                } else if (g > target) {
                    g = Math.max(target, g - down);
                }
                fb.put(base + i, fb.get(base + i) * g);
            }
        }
        inputGateGain = g;
    }

    private void processChain(int numBands, int numFrames, ByteBuffer buffer) {
        final float g = gain;
        final boolean enh = enhance;
        final boolean dyn = dynamic;
        final boolean mut = muted;
        final boolean hold = servoHold;
        final float mkDb = dyn ? DYN_MAKEUP_DB : makeupDb;
        if (buffer == null) {
            return;
        }
        // Native byte order; the buffer holds deinterleaved 32-bit float PCM.
        final FloatBuffer fb = buffer.order(ByteOrder.nativeOrder()).asFloatBuffer();
        final int count = fb.remaining();
        if (count <= 0) {
            return;
        }

        // AI noise suppression (DFN3) — HEAD of the chain, post-APM-AEC,
        // both enhance modes AND the legacy path (see the C++ port).
        maybeProcessDfn(numBands, buffer, count);
        measureCaptureLevel(numBands, fb, count);

        // Layout truth (2026-07-18 Pixel field test — the CRITICAL note in
        // maybeProcessDfn has the wrapper-source receipts): the buffer is
        // channel 0's LIVE FULLBAND samples — one 10 ms frame at
        // sampleRate — while numBands / channels are the APM's INTERNAL
        // metadata, NOT this buffer's layout. Recognize that frame by its
        // size and run the FULL chain on it. Until this fix, 48 kHz-native
        // devices (Pixel) always reported numBands=3 and rode the
        // linear-gains-only split branch below — they never got the EQ,
        // de-esser, or limiter. The split-band and multi-channel
        // interpretations survive below ONLY as insurance for an unknown
        // wrapper whose shape doesn't match. KEEP IN SYNC with the C++ port.
        final boolean fullbandMono = count == sampleRate / 100;

        if (!enh) {
            // Legacy path — flat gain + -3 dBFS soft limiter. A per-sample
            // NONLINEARITY across concatenated split bands would wreck the
            // spectral balance on recombination, so an unknown shape gets
            // the LINEAR gain only (commutes with any filterbank).
            if (numBands > 1 && !fullbandMono) {
                if (g != 1.0f) {
                    for (int i = 0; i < count; i++) {
                        fb.put(i, fb.get(i) * g);
                    }
                }
            } else {
                for (int i = 0; i < count; i++) {
                    fb.put(i, softLimitLegacy(fb.get(i) * g));
                }
            }
            return;
        }

        final float manualTrim = g * ENHANCE_TRIM_SCALE;

        // Segment length carrying ONE time-aligned gain trace: the samples
        // of band 0 (split-band) or of one channel (fullband). The
        // effective layout overrides the APM metadata for the known
        // fullband mono frame (see the layout note above).
        final int chansRaw = Math.min(Math.max(channels, 1), MAX_CHANNELS);
        final int effBands = fullbandMono ? 1 : numBands;
        final int effChans = fullbandMono ? 1 : chansRaw;
        final int segLen = effBands > 1 ? count / effBands : count / effChans;

        // Dynamic-mode servo: frame-rate, speech-gated, measured on the
        // first segment's PRE-trim samples (band0 / channel 0 = the mic).
        // FROZEN while muted and while share audio is active on this device
        // — room bleed (shared music on speakers) passes the speech floor
        // and adapting to non-speech buries the voice.
        if (dyn && segLen > 0 && !mut && !hold) {
            double sumsq = 0.0;
            for (int i = 0; i < segLen; i++) {
                final double v = fb.get(i);
                sumsq += v * v;
            }
            final float rms = (float) Math.sqrt(sumsq / segLen);
            final float rmsDb =
                    20.0f * (float) Math.log10(Math.max(rms, LOG_FLOOR) / FULL_SCALE);
            if (rmsDb > DYN_SPEECH_FLOOR_DB) {
                // Subband samples tick at fs/numBands.
                final float frameSec =
                        (float) segLen * (effBands > 1 ? effBands : 1) / sampleRate;
                if (!dynMeterPrimed) {
                    // First speech: snap straight to the right level, then
                    // servo slowly from there.
                    dynMeterPrimed = true;
                    dynMeterDb = rmsDb;
                    dynTrimDb = clamp(DYN_TARGET_RMS_DB - rmsDb,
                            DYN_TRIM_MIN_DB, DYN_TRIM_MAX_DB);
                } else {
                    final float meterAlpha =
                            Math.min(frameSec / DYN_METER_TAU_SEC, 1.0f);
                    dynMeterDb += meterAlpha * (rmsDb - dynMeterDb);
                    final float desired = clamp(DYN_TARGET_RMS_DB - dynMeterDb,
                            DYN_TRIM_MIN_DB, DYN_TRIM_MAX_DB);
                    float step = desired - dynTrimDb;
                    final float maxUp = DYN_UP_DB_PER_SEC * frameSec;
                    final float maxDown = DYN_DOWN_DB_PER_SEC * frameSec;
                    if (step > maxUp) step = maxUp;
                    if (step < -maxDown) step = -maxDown;
                    dynTrimDb += step;
                }
            }
        }
        final float trimTarget =
                dyn ? (float) Math.pow(10.0, dynTrimDb * 0.05) : manualTrim;

        // Per-sample trim trace (de-zippered in dynamic mode; constant in
        // manual mode), shared time-aligned across channels/bands.
        if (segLen <= 0 || segLen > MAX_BAND_LEN) {
            // Shape we don't understand — constant trim, no chain.
            for (int i = 0; i < count; i++) {
                fb.put(i, softLimitLegacy(fb.get(i) * trimTarget));
            }
            return;
        }
        for (int i = 0; i < segLen; i++) {
            dynTrimLin += (1.0f - dynSmoothAlpha) * (trimTarget - dynTrimLin);
            trimBuf[i] = dynTrimLin;
        }

        if (effBands > 1) {
            // Split-band INSURANCE branch (unknown wrapper shape only —
            // every real capture is the fullband mono frame handled below;
            // see the layout note): EQ/limiter are only valid on fullband
            // audio; apply trim + the band0 compressor gain time-aligned to
            // higher bands (a linear gain commutes with the filterbank).
            for (int i = 0; i < segLen; i++) {
                float t = trimBuf[i];
                float v = fb.get(i) * t;
                // Gate + upward compression (dynamic mode only), computed on
                // band0 and ridden to the higher bands via bandGain like the
                // compressor's gain.
                if (dyn) {
                    final float gs = (float) Math.pow(
                            10.0, gateUpwardGainDb(0, Math.abs(v)) * 0.05);
                    v *= gs;
                    t *= gs;
                }
                final float gc = compressorGain(0, v, mkDb);
                bandGain[i] = t * gc;
                fb.put(i, v * gc);
            }
            for (int b = 1; b < effBands; b++) {
                final int off = b * segLen;
                for (int i = 0; i < segLen; i++) {
                    fb.put(off + i, fb.get(off + i) * bandGain[i]);
                }
            }
            return;
        }

        // Fullband: the known wrapper frame is channel 0 only (effChans ==
        // 1); the deinterleaved multi-channel interpretation survives for a
        // bands==1 shape that is NOT the 10 ms mono frame. Full chain per
        // channel; anything beyond MAX_CHANNELS gets the legacy path.
        if (!fullbandMono
                && (channels > MAX_CHANNELS || count % chansRaw != 0)) {
            for (int i = 0; i < count; i++) {
                fb.put(i, softLimitLegacy(fb.get(i) * g));
            }
            return;
        }
        final int frames = segLen;

        for (int ch = 0; ch < effChans; ch++) {
            final int base = ch * frames;
            final float[] x1 = eqX1[ch];
            final float[] x2 = eqX2[ch];
            final float[] y1 = eqY1[ch];
            final float[] y2 = eqY2[ch];
            for (int i = 0; i < frames; i++) {
                // Trim (per-sample trace, shared across channels).
                float v = fb.get(base + i) * trimBuf[i] + DENORMAL;
                // EQ: 7 fixed biquads, Direct Form I.
                for (int f = 0; f < NUM_EQ_STAGES; f++) {
                    final float y = cB0[f] * v + cB1[f] * x1[f] + cB2[f] * x2[f]
                            - cA1[f] * y1[f] - cA2[f] * y2[f] + DENORMAL;
                    x2[f] = x1[f];
                    x1[f] = v;
                    y2[f] = y1[f];
                    y1[f] = y;
                    v = y;
                }
                // Gate + upward compression (dynamic mode only) between EQ
                // and compressor: gate BEFORE the compressor so its makeup
                // can never lift the pause noise floor.
                if (dyn) {
                    v *= (float) Math.pow(
                            10.0, gateUpwardGainDb(ch, Math.abs(v)) * 0.05);
                }
                // Compressor.
                v *= compressorGain(ch, v, mkDb);
                // De-esser: AFTER the compressor so the full cut lands on
                // the output (the ratio key is invariant to broadband gain).
                v = deEss(ch, v);
                // Limiter: gain-smoothed peak limiter into a tanh safety net.
                final float pv = Math.abs(v);
                final float target = pv > LIM_CEILING ? LIM_CEILING / pv : 1.0f;
                if (target < limGr[ch]) {
                    limGr[ch] = limAlphaA * limGr[ch] + (1.0f - limAlphaA) * target;
                } else {
                    limGr[ch] = limAlphaR * limGr[ch] + (1.0f - limAlphaR) * target;
                }
                fb.put(base + i, softLimitSafety(v * limGr[ch]));
            }
        }
    }

    /**
     * Per-sample step of the fused gate + upward-compression stage (dynamic
     * mode only): updates channel {@code ch}'s envelope + smoothed gains from
     * the rectified sample and returns the stage gain in dB. Mirrors
     * GateUpwardGainDb in the C++ port — keep in sync.
     */
    private float gateUpwardGainDb(int ch, float av) {
        // Envelope follower: fast rise, slow fall.
        final float ae = av > upEnv[ch] ? upEnvAlphaA : upEnvAlphaR;
        upEnv[ch] = ae * upEnv[ch] + (1.0f - ae) * av + DENORMAL;
        final float envDb =
                20.0f * (float) Math.log10(Math.max(upEnv[ch], LOG_FLOOR) / FULL_SCALE);

        // Upward boost target: soft-knee lift below the speech point, capped.
        final float under = UP_THRESHOLD_DB - envDb;
        float bt;
        if (2.0f * under <= -UP_KNEE_DB) {
            bt = 0.0f;
        } else if (2.0f * under >= UP_KNEE_DB) {
            bt = under * (1.0f - 1.0f / UP_RATIO);
        } else {
            final float t = under + UP_KNEE_DB * 0.5f;
            bt = (1.0f - 1.0f / UP_RATIO) * t * t / (2.0f * UP_KNEE_DB);
        }
        bt = Math.min(bt, UP_MAX_BOOST_DB);
        // SNR presence: min-statistics floor tracker, boost only well above.
        floorSubMinDb[ch] = Math.min(floorSubMinDb[ch], envDb);
        if (++floorCount[ch] >= floorWinSamples) {
            floorCount[ch] = 0;
            floorPrevMinDb[ch] = floorSubMinDb[ch];
            floorSubMinDb[ch] = envDb;
        }
        final float floorRaw = Math.min(floorSubMinDb[ch], floorPrevMinDb[ch]);
        upFloorDb[ch] = floorSmoothAlpha * upFloorDb[ch]
                + (1.0f - floorSmoothAlpha) * floorRaw;
        float pr = (envDb - upFloorDb[ch] - SNR_ZERO_DB) / (SNR_FULL_DB - SNR_ZERO_DB);
        pr = clamp(pr, 0.0f, 1.0f);
        // Modulation presence state: kept warm even while the RNNoise VAD
        // is in charge, so a mid-call fallback resumes converged.
        modSlowDb[ch] = modSlowAlpha * modSlowDb[ch] + (1.0f - modSlowAlpha) * envDb;
        final float md = clamp(envDb - modSlowDb[ch], 0.0f, MOD_CLAMP_DB);
        modDepthDb[ch] = modAvgAlpha * modDepthDb[ch] + (1.0f - modAvgAlpha) * md;
        float pm = (modDepthDb[ch] - MOD_ZERO_DB) / (MOD_FULL_DB - MOD_ZERO_DB);
        pm = clamp(pm, 0.0f, 1.0f);
        if (vadPresence >= 0.0f) {
            // RNNoise voice probability REPLACES the SNR+modulation
            // presence (breath discrimination — see the C++ port).
            float pv = (vadPresence - VAD_ZERO_PROB)
                    / (VAD_FULL_PROB - VAD_ZERO_PROB);
            pv = clamp(pv, 0.0f, 1.0f);
            bt *= pv * pv * (3.0f - 2.0f * pv);
        } else {
            bt *= pr * pr * (3.0f - 2.0f * pr);
            bt *= pm * pm * (3.0f - 2.0f * pm);
        }
        final float ab = bt > upBoostDb[ch] ? upBoostAlphaUp : upBoostAlphaDn;
        upBoostDb[ch] = ab * upBoostDb[ch] + (1.0f - ab) * bt;

        // Gate cut target: soft-knee downward expansion below the effective
        // threshold (floor-relative, absolute-capped).
        final float gateThresh =
                Math.min(GATE_THRESHOLD_DB, upFloorDb[ch] + GATE_ABOVE_FLOOR_DB);
        final float underG = gateThresh - envDb;
        float gt;
        if (2.0f * underG <= -GATE_KNEE_DB) {
            gt = 0.0f;
        } else if (2.0f * underG >= GATE_KNEE_DB) {
            gt = underG * (GATE_RATIO - 1.0f);
        } else {
            final float t = underG + GATE_KNEE_DB * 0.5f;
            gt = (GATE_RATIO - 1.0f) * t * t / (2.0f * GATE_KNEE_DB);
        }
        gt = Math.min(gt, GATE_MAX_CUT_DB);
        final float ag = gt > gateCutDb[ch] ? gateAlphaClose : gateAlphaOpen;
        gateCutDb[ch] = ag * gateCutDb[ch] + (1.0f - ag) * gt;

        return upBoostDb[ch] - gateCutDb[ch];
    }

    /**
     * Giannoulis soft-knee gain computer + decoupled smooth peak detector.
     * Returns the linear gain (makeup minus smoothed gain reduction) and
     * advances channel {@code ch}'s detector state.
     */
    private float compressorGain(int ch, float v, float mkDb) {
        final float av = Math.abs(v);
        final float levelDb =
                20.0f * (float) Math.log10(Math.max(av, LOG_FLOOR) / FULL_SCALE);
        final float over = levelDb - COMP_THRESHOLD_DB;
        final float yg;
        if (2.0f * over <= -COMP_KNEE_DB) {
            yg = levelDb;
        } else if (2.0f * over >= COMP_KNEE_DB) {
            yg = COMP_THRESHOLD_DB + over / COMP_RATIO;
        } else {
            final float t = over + COMP_KNEE_DB * 0.5f;
            yg = levelDb + ((1.0f / COMP_RATIO) - 1.0f) * t * t / (2.0f * COMP_KNEE_DB);
        }
        final float xl = levelDb - yg; // gain reduction, dB >= 0
        final float rel = compAlphaR * compY1[ch] + (1.0f - compAlphaR) * xl;
        compY1[ch] = Math.max(xl, rel);
        compYl[ch] = compAlphaA * compYl[ch] + (1.0f - compAlphaA) * compY1[ch];
        return (float) Math.pow(10.0, (mkDb - compYl[ch]) * 0.05);
    }

    private static float clamp(float v, float lo, float hi) {
        return Math.min(Math.max(v, lo), hi);
    }

    /**
     * De-esser step (mirrors the C++ port — keep in sync): splits v into
     * lp + hf, ducks ONLY hf, keyed on the ratio of a 24 dB/oct HF detector
     * to the fullband envelope, times a level gate. Returns the sample.
     */
    private float deEss(int ch, float v) {
        final float lp = biquadStep(deLpCoef, deLpState[ch], v);
        final float hf = v - lp;
        final float hp1 = biquadStep(deHpCoef, deHp1State[ch], v);
        final float hp = biquadStep(deHpCoef, deHp2State[ch], hp1);
        final float ahf = Math.abs(hp);
        final float afb = Math.abs(v);
        final float ah = ahf > deEnvHf[ch] ? deEnvAlphaA : deEnvAlphaR;
        deEnvHf[ch] = ah * deEnvHf[ch] + (1.0f - ah) * ahf + DENORMAL;
        final float af = afb > deEnvFb[ch] ? deEnvAlphaA : deEnvAlphaR;
        deEnvFb[ch] = af * deEnvFb[ch] + (1.0f - af) * afb + DENORMAL;
        final float hfDb = 20.0f
                * (float) Math.log10(Math.max(deEnvHf[ch], LOG_FLOOR) / FULL_SCALE);
        final float fbDb = 20.0f
                * (float) Math.log10(Math.max(deEnvFb[ch], LOG_FLOOR) / FULL_SCALE);
        float ra = (hfDb - fbDb - DEESS_RATIO_ZERO_DB)
                / (DEESS_RATIO_FULL_DB - DEESS_RATIO_ZERO_DB);
        ra = clamp(ra, 0.0f, 1.0f);
        float lv = (fbDb - DEESS_LEVEL_FLOOR_DB) / DEESS_LEVEL_RAMP_DB;
        lv = clamp(lv, 0.0f, 1.0f);
        final float ct = DEESS_MAX_CUT_DB * ra * ra * (3.0f - 2.0f * ra)
                * lv * lv * (3.0f - 2.0f * lv);
        final float ac = ct > deCutDb[ch] ? deCutAlphaA : deCutAlphaR;
        deCutDb[ch] = ac * deCutDb[ch] + (1.0f - ac) * ct;
        return lp + hf * (float) Math.pow(10.0, -deCutDb[ch] * 0.05);
    }

    /** Direct Form I biquad; state layout {x1, x2, y1, y2}. */
    private static float biquadStep(float[] c, float[] st, float x) {
        final float y = c[0] * x + c[1] * st[0] + c[2] * st[1]
                - c[3] * st[2] - c[4] * st[3] + DENORMAL;
        st[1] = st[0];
        st[0] = x;
        st[3] = st[2];
        st[2] = y;
        return y;
    }

    private void setupFilters(int fsHz) {
        final float fs = (float) fsHz;
        int n = 0;
        n = putCoef(n, highpass(HP_FREQ, HP_Q1, fs));
        n = putCoef(n, highpass(HP_FREQ, HP_Q2, fs));
        n = putCoef(n, lowShelf(SHELF_FREQ, SHELF_GAIN_DB, fs));
        for (int i = 0; i < 4; i++) {
            n = putCoef(n, peaking(PEAK_FREQ[i], PEAK_GAIN_DB[i], PEAK_Q[i], fs));
        }
        compAlphaA = alphaFromMs(COMP_ATTACK_MS, fsHz);
        compAlphaR = alphaFromMs(COMP_RELEASE_MS, fsHz);
        limAlphaA = alphaFromMs(LIM_ATTACK_MS, fsHz);
        limAlphaR = alphaFromMs(LIM_RELEASE_MS, fsHz);
        dynSmoothAlpha = alphaFromMs(DYN_SMOOTH_MS, fsHz);
        upEnvAlphaA = alphaFromMs(UP_ENV_ATTACK_MS, fsHz);
        upEnvAlphaR = alphaFromMs(UP_ENV_RELEASE_MS, fsHz);
        upBoostAlphaUp = alphaFromMs(UP_BOOST_ATTACK_MS, fsHz);
        upBoostAlphaDn = alphaFromMs(UP_BOOST_RELEASE_MS, fsHz);
        gateAlphaOpen = alphaFromMs(GATE_OPEN_MS, fsHz);
        gateAlphaClose = alphaFromMs(GATE_CLOSE_MS, fsHz);
        modSlowAlpha = alphaFromMs(MOD_SLOW_MS, fsHz);
        modAvgAlpha = alphaFromMs(MOD_AVG_MS, fsHz);
        floorSmoothAlpha = alphaFromMs(FLOOR_SMOOTH_MS, fsHz);
        floorWinSamples = Math.max(1, (int) (FLOOR_WINDOW_MS * 0.001f * fsHz));
        // De-esser split + 24 dB/oct detector (see the C++ port).
        System.arraycopy(lowpass(DEESS_SPLIT_FREQ, 0.70710678f, fs), 0,
                deLpCoef, 0, 5);
        System.arraycopy(highpass(DEESS_SPLIT_FREQ, 0.70710678f, fs), 0,
                deHpCoef, 0, 5);
        deEnvAlphaA = alphaFromMs(DEESS_ENV_ATTACK_MS, fsHz);
        deEnvAlphaR = alphaFromMs(DEESS_ENV_RELEASE_MS, fsHz);
        deCutAlphaA = alphaFromMs(DEESS_CUT_ATTACK_MS, fsHz);
        deCutAlphaR = alphaFromMs(DEESS_CUT_RELEASE_MS, fsHz);
    }

    private void resetState() {
        for (int ch = 0; ch < MAX_CHANNELS; ch++) {
            for (int f = 0; f < NUM_EQ_STAGES; f++) {
                eqX1[ch][f] = eqX2[ch][f] = eqY1[ch][f] = eqY2[ch][f] = 0.0f;
            }
            compY1[ch] = 0.0f;
            compYl[ch] = 0.0f;
            limGr[ch] = 1.0f;
            upEnv[ch] = 0.0f;
            upBoostDb[ch] = 0.0f;
            // Boot in the gated state (a stream starts in silence) — the gate
            // opens on the first word instead of popping the pre-speech floor.
            gateCutDb[ch] = GATE_MAX_CUT_DB;
            modSlowDb[ch] = -80.0f;
            modDepthDb[ch] = 0.0f;
            // Floor tracker boots HIGH: no boost until real minima observed.
            upFloorDb[ch] = 10.0f;
            floorSubMinDb[ch] = 10.0f;
            floorPrevMinDb[ch] = 10.0f;
            floorCount[ch] = 0;
            java.util.Arrays.fill(deLpState[ch], 0.0f);
            java.util.Arrays.fill(deHp1State[ch], 0.0f);
            java.util.Arrays.fill(deHp2State[ch], 0.0f);
            deEnvHf[ch] = 0.0f;
            deEnvFb[ch] = 0.0f;
            deCutDb[ch] = 0.0f;
        }
        dynMeterDb = 0.0f;
        dynMeterPrimed = false;
        dynTrimDb = 0.0f;
        dynTrimLin = 1.0f;
    }

    private int putCoef(int idx, float[] c) {
        cB0[idx] = c[0];
        cB1[idx] = c[1];
        cB2[idx] = c[2];
        cA1[idx] = c[3];
        cA2[idx] = c[4];
        return idx + 1;
    }

    private static float[] identity() {
        return new float[]{1.0f, 0.0f, 0.0f, 0.0f, 0.0f};
    }

    // RBJ Audio EQ Cookbook, normalized by a0. A band too close to Nyquist
    // collapses to identity.
    private static float[] highpass(float fc, float q, float fs) {
        if (fc >= 0.45f * fs) return identity();
        final float w0 = 2.0f * (float) Math.PI * fc / fs;
        final float cw = (float) Math.cos(w0);
        final float alpha = (float) Math.sin(w0) / (2.0f * q);
        final float a0 = 1.0f + alpha;
        return new float[]{
                (1.0f + cw) / 2.0f / a0, -(1.0f + cw) / a0,
                (1.0f + cw) / 2.0f / a0, -2.0f * cw / a0, (1.0f - alpha) / a0};
    }

    private static float[] lowpass(float fc, float q, float fs) {
        if (fc >= 0.45f * fs) return identity();
        final float w0 = 2.0f * (float) Math.PI * fc / fs;
        final float cw = (float) Math.cos(w0);
        final float alpha = (float) Math.sin(w0) / (2.0f * q);
        final float a0 = 1.0f + alpha;
        return new float[]{
                (1.0f - cw) / 2.0f / a0, (1.0f - cw) / a0,
                (1.0f - cw) / 2.0f / a0, -2.0f * cw / a0, (1.0f - alpha) / a0};
    }

    private static float[] lowShelf(float fc, float gainDb, float fs) {
        if (fc >= 0.45f * fs) return identity();
        final float A = (float) Math.pow(10.0, gainDb / 40.0);
        final float w0 = 2.0f * (float) Math.PI * fc / fs;
        final float cw = (float) Math.cos(w0);
        final float alpha = (float) Math.sin(w0) / 2.0f * (float) Math.sqrt(2.0); // S=1
        final float sqA2a = 2.0f * (float) Math.sqrt(A) * alpha;
        final float a0 = (A + 1.0f) + (A - 1.0f) * cw + sqA2a;
        return new float[]{
                A * ((A + 1.0f) - (A - 1.0f) * cw + sqA2a) / a0,
                2.0f * A * ((A - 1.0f) - (A + 1.0f) * cw) / a0,
                A * ((A + 1.0f) - (A - 1.0f) * cw - sqA2a) / a0,
                -2.0f * ((A - 1.0f) + (A + 1.0f) * cw) / a0,
                ((A + 1.0f) + (A - 1.0f) * cw - sqA2a) / a0};
    }

    private static float[] peaking(float fc, float gainDb, float q, float fs) {
        if (fc >= 0.45f * fs) return identity();
        final float A = (float) Math.pow(10.0, gainDb / 40.0);
        final float w0 = 2.0f * (float) Math.PI * fc / fs;
        final float cw = (float) Math.cos(w0);
        final float alpha = (float) Math.sin(w0) / (2.0f * q);
        final float a0 = 1.0f + alpha / A;
        return new float[]{
                (1.0f + alpha * A) / a0, -2.0f * cw / a0,
                (1.0f - alpha * A) / a0, -2.0f * cw / a0,
                (1.0f - alpha / A) / a0};
    }

    private static float alphaFromMs(float ms, int fs) {
        final float t = ms * 0.001f * (float) fs;
        return t <= 0.0f ? 0.0f : (float) Math.exp(-1.0f / t);
    }

    /**
     * Soft limiter, C1-continuous at the knee, asymptotes to +/-LEGACY_CEILING
     * so the signal can never clip. Transparent below the knee.
     */
    private static float softLimitLegacy(float x) {
        final float ax = Math.abs(x);
        if (ax <= LEGACY_KNEE) {
            return x;
        }
        final float over = ax - LEGACY_KNEE;
        final float limited = LEGACY_KNEE + LEGACY_RANGE * (float) Math.tanh(over / LEGACY_RANGE);
        return x < 0.0f ? -limited : limited;
    }

    private static float softLimitSafety(float x) {
        final float ax = Math.abs(x);
        if (ax <= SAFETY_KNEE) {
            return x;
        }
        final float over = ax - SAFETY_KNEE;
        final float limited = SAFETY_KNEE + SAFETY_RANGE * (float) Math.tanh(over / SAFETY_RANGE);
        return x < 0.0f ? -limited : limited;
    }
}
