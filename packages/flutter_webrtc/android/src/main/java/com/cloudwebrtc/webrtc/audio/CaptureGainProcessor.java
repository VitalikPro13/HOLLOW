package com.cloudwebrtc.webrtc.audio;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Hollow fork: the capture post-processor, run AFTER the platform's capture
 * processing (the VOICE_COMMUNICATION source and WebRTC's APM; AGC stays
 * off). The voice chain itself (noise suppression, high-pass, EQ, de-esser,
 * leveler, upward compressor, compressor, limiter) is ONE Rust
 * implementation in hollow_core, reached through {@link VoiceBridge}; this
 * class is the glue around it: settings hand-off, the handle's lifetime, the
 * #160 input gate and the level readouts. The Java twin of
 * common/cpp/src/flutter_capture_gain_processor.cc: keep them in step.
 *
 * {@link #process} runs on the realtime audio thread. Frames pass through
 * untouched until a voice handle exists, and whenever hollow_core lacks the
 * chain.
 */
public class CaptureGainProcessor
        implements AudioProcessingAdapter.ExternalAudioFrameProcessing {

    // The capture arrives as float PCM in int16 scale (~ +/-32768), the
    // scale the voice ABI takes too.
    private static final float FULL_SCALE = 32768.0f;
    private static final float LOG_FLOOR = 1e-9f;
    private static final int DEFAULT_RATE = 48000;
    // Capture level meter decay: 40 dB/s at 10 ms frames.
    private static final float LEVEL_DECAY_DB_PER_FRAME = 0.4f;
    private static final float LEVEL_FLOOR_DB = -100.0f;
    private static final String[] ENGINES = {"off", "dpdfnet", "rnnoise"};
    private static final String[] FALLBACKS = {"none", "narrowband", "slow", "error", "few_cores"};

    private final VoiceApi api;

    private volatile boolean muted = false;
    private volatile boolean hold = false;

    // The voice handle and its rate. The audio thread only reads it inside
    // the seq bracket (odd while inside a frame).
    private final AtomicLong voice = new AtomicLong(0);
    private volatile int voiceRate = 0;
    private final AtomicLong voiceSeq = new AtomicLong(0);
    private final AtomicInteger retired = new AtomicInteger(0);
    // Serializes every platform-thread call into the live handle (settings,
    // flags, stats) against a retire freeing it. Never on the audio thread.
    private final Object voiceLock = new Object();
    // Settings and the create request, guarded by wantLock: the JSON with its
    // version (a create that raced a change applies the newer one) and the
    // rate to create at.
    private final Object wantLock = new Object();
    private String json = null;
    private long jsonVersion = 0;
    private int wantRate = 0;
    private final AtomicBoolean createInFlight = new AtomicBoolean(false);
    private volatile boolean createFailed = false;
    // The handle that answered rc 3 (a Rust panic), set on the audio thread:
    // that handle is left alone for good. Keyed to the handle so a swap
    // racing the panicking frame never marks its successor.
    private final AtomicLong bypassed = new AtomicLong(0);
    private volatile int lastRc = 0;
    // Frames whose size (or a non-direct buffer) Rust cannot take, and
    // frames offered to the live handle since its publish or the last
    // stream restart.
    private volatile int shapeSkips = 0;
    private volatile int handleFrames = 0;
    // Frames that left with no voice handle (none created yet, or no chain).
    private volatile int rawFrames = 0;
    private boolean rcLogged = false; // audio thread only

    // Live stream shape: audio thread writes, ensureVoice and the status read.
    private volatile int liveRate = 0;
    private volatile int lastCount = 0;
    private int sampleRate = DEFAULT_RATE; // audio thread only
    private boolean resetPending = false;  // audio thread only

    // Capture loudness for the speaking indicator (issue #37): decaying
    // peak-hold of the frame RMS before the chain, dBFS. KEEP IN SYNC with
    // the C++ and darwin ports.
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
    // Sentinels: each anomaly logs once; counters ride the status map.
    // Single audio-thread writer. KEEP IN SYNC with the C++ and darwin ports.
    private volatile float chainMsEma = 0f;
    private volatile int chainFrames = 0;
    private volatile int captureGaps = 0;
    private volatile int worstGapMs = 0;
    private boolean chainOverrunLogged = false;
    private boolean captureGapLogged = false;
    // Last process() entry (0 = fresh stream so idle time between capture
    // sessions never counts as a gap).
    private long lastProcessNs = 0;

    public CaptureGainProcessor() {
        this(VoiceBridge.INSTANCE);
    }

    CaptureGainProcessor(VoiceApi api) {
        this.api = api;
    }

    /**
     * The whole chain's settings (seam 1 JSON), applied to the live handle
     * and kept for the next create only once Rust took them (with no handle
     * yet the create judges them). False when Rust could not parse it (chain
     * and kept settings unchanged). Starts the background create when no
     * handle exists; a capture start always sends it.
     */
    public boolean setVoiceChain(String settings) {
        int rc = VoiceApi.OK;
        // Lock order as in createLoop: wantLock, then voiceLock.
        synchronized (wantLock) {
            synchronized (voiceLock) {
                final long h = voice.get();
                if (h != 0) rc = api.setSettings(h, settings);
            }
            if (rc == VoiceApi.OK) {
                json = settings;
                jsonVersion++;
            }
        }
        // A capture start sends the settings: that is when a failed create
        // gets another try.
        ensureVoice(true);
        return rc == VoiceApi.OK;
    }

    /**
     * Starts a background create when hollow_core has the chain, settings
     * were given and there is no handle, or the live capture rate moved away
     * from the handle's. After a failed create only {@code retryFailed} (a
     * capture start) tries again, never the level poll.
     */
    public void ensureVoice(boolean retryFailed) {
        if (!api.available()) return;
        final int live = liveRate;
        final int rate = live > 0 ? live : DEFAULT_RATE;
        synchronized (wantLock) {
            if (json == null) return;
            wantRate = rate;
            final boolean have = voice.get() != 0;
            final boolean rateMoved = have && live > 0 && voiceRate != live;
            if (have && !rateMoved) return;
            if (createFailed && !retryFailed) return;
            // A create already running picks up wantRate when it ends.
            if (createInFlight.getAndSet(true)) return;
        }
        new Thread(this::createLoop, "hollow-voice-load").start();
    }

    private void createLoop() {
        for (;;) {
            final int rate;
            final String settings;
            final long version;
            synchronized (wantLock) {
                rate = wantRate > 0 ? wantRate : DEFAULT_RATE;
                settings = json;
                version = jsonVersion;
            }
            final long h = api.create(rate, settings);
            if (h != 0) {
                api.setMuted(h, muted);
                api.setHold(h, hold);
                retireVoiceHandle(publishVoiceHandle(h, rate));
                android.util.Log.i("hollow_voice", "chain ready at " + rate + " Hz");
            } else {
                android.util.Log.w("hollow_voice",
                        "create failed at " + rate + " Hz; frames pass through");
            }
            createFailed = h == 0;
            synchronized (wantLock) {
                if (h != 0) {
                    // A settings, mute or hold change that landed while the
                    // handle loaded went to the old handle (or none): hand
                    // the newest to this one.
                    synchronized (voiceLock) {
                        final long liveHandle = voice.get();
                        if (liveHandle != 0) {
                            // Settings sent while no handle existed were
                            // never judged: a refusal keeps the ones this
                            // handle was made with.
                            if (jsonVersion != version
                                    && api.setSettings(liveHandle, json) != VoiceApi.OK) {
                                json = settings;
                            }
                            api.setMuted(liveHandle, muted);
                            api.setHold(liveHandle, hold);
                        }
                    }
                }
                if (h != 0 && wantRate > 0 && wantRate != rate) continue;
                createInFlight.set(false);
                return;
            }
        }
    }

    /**
     * Mic muted: the leveler must not learn from what the mic hears while
     * the track is disabled (feedback_capture_servo_mute_freeze).
     * Thread-safe.
     */
    public void setMuted(boolean muted) {
        this.muted = muted;
        synchronized (voiceLock) {
            final long h = voice.get();
            if (h != 0) api.setMuted(h, muted);
        }
    }

    /** Share audio active on this device: adaptation holds for the whole
     *  share. Thread-safe. */
    public void setServoHold(boolean hold) {
        this.hold = hold;
        synchronized (voiceLock) {
            final long h = voice.get();
            if (h != 0) api.setHold(h, hold);
        }
    }

    /** Handle swap (#176): returns the handle it replaced. */
    long publishVoiceHandle(long handle, int rate) {
        voiceRate = rate;
        handleFrames = 0;
        return voice.getAndSet(handle);
    }

    /**
     * Frees a replaced handle once no frame can still be inside it: an even
     * use count read after the swap means every later frame loads the new
     * handle. A frame stuck for 2 s keeps the old one (leaked, never freed
     * under it). Background threads.
     */
    void retireVoiceHandle(long old) {
        if (old == 0) return;
        final long seen = voiceSeq.get();
        if ((seen & 1L) != 0) {
            boolean left = false;
            for (int i = 0; i < 200; i++) {
                if (voiceSeq.get() != seen) {
                    left = true;
                    break;
                }
                try {
                    Thread.sleep(10);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return;
                }
            }
            if (!left) {
                android.util.Log.w("hollow_voice",
                        "audio frame stuck for 2 s; old handle kept");
                return;
            }
        }
        // A barrier, not held across the free: a settings or stats call
        // still inside `old` ends first, and every later one loads the new
        // handle.
        synchronized (voiceLock) {
        }
        // No frame can mark `old` any more; a later handle with its value
        // must not read as bypassed.
        bypassed.compareAndSet(old, 0);
        api.free(old);
        retired.incrementAndGet();
    }

    boolean createRunning() {
        return createInFlight.get();
    }

    int retiredVoiceHandles() {
        return retired.get();
    }

    String voiceState() {
        if (!api.available()) return "unavailable";
        final long h = voice.get();
        if (h != 0) return bypassed.get() == h ? "bypassed" : "ready";
        if (createInFlight.get()) return "loading";
        return createFailed ? "failed" : "loading";
    }

    /**
     * Live readouts, polled several times a second in a call: levelDb
     * (capture RMS before the chain, decaying peak-hold, dBFS), vad (the
     * chain's voice probability, -1 without one), gateOpen/inputDb (#160),
     * voice (the chain's state and stats; frames > 0 is the proof it ran)
     * and the stream shape and sentinels. Also asks for a handle at the live
     * rate.
     */
    public Map<String, Object> captureLevel() {
        ensureVoice(false);
        final float[] st = new float[VoiceApi.STATS_FLOATS];
        final long[] frames = new long[1];
        boolean haveStats = false;
        synchronized (voiceLock) {
            final long h = voice.get();
            if (h != 0) haveStats = api.stats(h, st, frames) == VoiceApi.OK;
        }
        final HashMap<String, Object> res = new HashMap<>();
        res.put("levelDb", (double) levelDb);
        res.put("vad", haveStats ? (double) st[4] : -1.0);
        res.put("gateOpen", inputGateOpen);
        res.put("inputDb", (double) inputGateLevelDb);
        res.put("voice", voiceMap(haveStats ? st : null, frames[0]));
        res.put("rate", liveRate);
        res.put("bufferSize", lastCount);
        res.put("chainEmaMs", (double) chainMsEma);
        res.put("captureGaps", captureGaps);
        res.put("worstGapMs", worstGapMs);
        return res;
    }

    // getCaptureLevel's `voice` map (seam 3). The numbers appear only with a
    // live handle: a missing delayMs means "unknown", never zero.
    private Map<String, Object> voiceMap(float[] st, long frames) {
        final HashMap<String, Object> m = new HashMap<>();
        final String state = voiceState();
        m.put("state", state);
        m.put("rc", lastRc);
        // With Rust's own frame count these tell a chain that runs from one
        // that only reads "ready".
        m.put("skipped", shapeSkips);
        m.put("seen", handleFrames);
        m.put("raw", rawFrames);
        if (st == null) {
            m.put("engine", "off");
            m.put("fallback", state.equals("loading") ? "none" : "error");
            m.put("frames", 0);
            return m;
        }
        final int e = (int) st[0];
        final int f = (int) st[1];
        m.put("engine", ENGINES[e >= 0 && e <= 2 ? e : 0]);
        m.put("fallback", FALLBACKS[f >= 0 && f <= 4 ? f : 3]);
        m.put("nsMs", (double) st[2]);
        m.put("nsMsP99", (double) st[3]);
        m.put("vad", (double) st[4]);
        m.put("inputDb", (double) st[5]);
        m.put("outputDb", (double) st[6]);
        m.put("levelerDb", (double) st[7]);
        m.put("upwardDb", (double) st[8]);
        m.put("compGrDb", (double) st[9]);
        m.put("limiterGrDb", (double) st[10]);
        m.put("deessGrDb", (double) st[11]);
        m.put("delayMs", (double) st[12]);
        m.put("frames", frames);
        return m;
    }

    /**
     * Manual input threshold (#160), as the C++ port's SetInputGate: on, the
     * capture leaves as silence until a 2.5 ms block of it, as it reaches
     * this processor (the VOICE_COMMUNICATION source's own processing done,
     * before the voice chain), rises to {@code thresholdDb} dBFS, and closes
     * once a 400 ms hold runs out; off, the audio is never touched once a
     * gate switched off has ramped back to full sound. Thread-safe, live.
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

    private void streamRestarted(int rate) {
        if (rate > 0) sampleRate = rate;
        liveRate = sampleRate;
        // Fresh stream: idle time since the last capture session is not a
        // capture gap, and the chain starts from clean state with its
        // settings.
        lastProcessNs = 0;
        inputGateRan = false;
        inputGateFresh = true;
        resetPending = true;
        // The readings describe this stream from here on.
        lastRc = VoiceApi.OK;
    }

    /** The rate of a 10 ms frame of {@code samples}, or 0 when it names no
     *  rate the chain runs. */
    private static int frameRate(int samples) {
        switch (samples) {
            case 80:
            case 160:
            case 240:
            case 320:
            case 441:
            case 480:
                return samples * 100;
            default:
                return 0;
        }
    }

    @Override
    public void initialize(int sampleRateHz, int numChannels) {
        streamRestarted(sampleRateHz);
    }

    @Override
    public void reset(int newRate) {
        streamRestarted(newRate);
    }

    /**
     * One frame through the voice handle, inside the seq bracket. The buffer
     * is ALWAYS live FULLBAND mono: the AAR's ExternalAudioProcessor
     * (webrtc-sdk sdk/android/src/jni/pc/external_audio_processor.cc) passes
     * audio->channels()[0], one 10 ms frame at sampleRate, while numBands is
     * the APM's INTERNAL split count, not this buffer's layout (the
     * 2026-07-18 Pixel "pixelated mic"). The frame runs at its own 10 ms
     * rate; a size that names no rate (or a buffer Rust cannot address)
     * passes through, reported as rc 4 and counted, so the app never reads a
     * chain that does not run as one that does.
     */
    private void processVoice(ByteBuffer buffer, int count) {
        // Odd while this frame may hold the handle: retireVoiceHandle frees a
        // replaced handle only once it reads an even count after the swap.
        voiceSeq.incrementAndGet();
        try {
            final long h = voice.get();
            if (h == 0) {
                rawFrames = rawFrames + 1;
                return;
            }
            // A panicked handle stays alone until a new one is published.
            if (bypassed.get() == h) return;
            if (resetPending) {
                resetPending = false;
                api.reset(h);
                handleFrames = 0;
            }
            handleFrames = handleFrames + 1;
            final int rate = frameRate(count);
            int rc = VoiceApi.UNSUPPORTED;
            if (!buffer.isDirect() || rate == 0) {
                shapeSkips = shapeSkips + 1;
            } else {
                rc = api.process(h, buffer, count, rate);
            }
            lastRc = rc;
            if (rc == VoiceApi.OK || rc == VoiceApi.ENGINE_ERROR) return;
            // A panic would repeat every frame: pass through until a new
            // handle.
            if (rc == VoiceApi.PANIC) bypassed.set(h);
            if (!rcLogged) {
                rcLogged = true;
                android.util.Log.w("hollow_voice", "process rc=" + rc + " (rate="
                        + sampleRate + " count=" + count + "); frame untouched");
            }
        } finally {
            voiceSeq.incrementAndGet();
        }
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
        final int count = buffer.remaining() / 4;
        lastCount = count;

        // Read once per frame: a toggle mid-frame must not judge one half
        // and scale the other.
        final boolean gate = inputGate;
        if (gate) {
            measureInputGate(numBands, buffer);
        }
        measureCaptureLevel(buffer, count);
        processVoice(buffer, count);
        if (gate) {
            applyInputGate(numBands, buffer);
        } else if (inputGateRan) {
            releaseInputGate(numBands, buffer);
        }
        inputGateFresh = false;

        // [SENTINEL] whole-process() cost EMA, 100-frame warmup grace.
        // Budget is 10 ms/frame; sustained >2 ms is an anomaly worth one
        // line. Never bails.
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
     * Frame RMS as it reaches the processor (before the chain), into a
     * decaying peak-hold, dBFS. KEEP THE CONSTANTS IN SYNC with the other
     * ports.
     */
    private void measureCaptureLevel(ByteBuffer buffer, int count) {
        float held = levelDb - LEVEL_DECAY_DB_PER_FRAME;
        if (count > 0) {
            final FloatBuffer fb =
                    buffer.order(ByteOrder.nativeOrder()).asFloatBuffer();
            double sumsq = 0.0;
            for (int i = 0; i < count; i++) {
                final double v = fb.get(i);
                sumsq += v * v;
            }
            final float rms = (float) Math.sqrt(sumsq / (double) count);
            final float rmsDb = (float) (20.0
                    * Math.log10(Math.max(rms, LOG_FLOOR) / FULL_SCALE));
            if (rmsDb > held) {
                held = rmsDb; // instant attack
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
}
