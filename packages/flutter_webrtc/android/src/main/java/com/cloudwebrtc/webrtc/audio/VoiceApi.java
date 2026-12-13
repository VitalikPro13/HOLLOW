package com.cloudwebrtc.webrtc.audio;

import java.nio.ByteBuffer;

/**
 * The voice chain calls the capture processor makes: {@link VoiceBridge} in
 * the app, a fake in the JVM tests (which cannot load hollow_core). Mirrors
 * the C ABI in rust/hollow_core/src/voice_ffi.rs; handle 0 = none.
 */
interface VoiceApi {
    /** process() return codes. */
    int OK = 0;
    int ENGINE_ERROR = 2;
    int PANIC = 3;
    int UNSUPPORTED = 4;

    /** Stats floats, in HollowVoiceStats order (frames rides its own long). */
    int STATS_FLOATS = 13;

    boolean available();

    /** Blocking (weights + calibration): background threads only. */
    long create(int rate, String json);

    /** 0 ok, 1 parse error. Serialized by the caller against free. */
    int setSettings(long handle, String json);

    /** Audio thread: one 10 ms fullband mono frame of int16-scale floats in a
     *  direct buffer from offset 0, in place. */
    int process(long handle, ByteBuffer buffer, int len, int rate);

    void setMuted(long handle, boolean muted);

    void setHold(long handle, boolean hold);

    /** Audio thread, before the first frame of a restarted stream. */
    void reset(long handle);

    /** 0 ok. Serialized by the caller against free. */
    int stats(long handle, float[] out, long[] frames);

    void free(long handle);
}
