package com.cloudwebrtc.webrtc.audio;

import android.util.Log;

import java.nio.ByteBuffer;

/**
 * Runtime bridge to the voice chain hollow_core exports through JNI
 * (rust/hollow_core/src/voice_ffi.rs). The JNI export names over there derive
 * from THIS class's fully-qualified name and its native method names:
 * renaming or moving either silently unbinds the chain (frames pass
 * untouched, never a build error), so keep the two files in step.
 *
 * flutter_rust_bridge loads libhollow_core.so through Dart FFI's dlopen,
 * which does NOT register it with ART: the System.loadLibrary in the static
 * initializer binds the same already-mapped .so (the loader refcounts it) and
 * registers native-method lookup. Any failure leaves {@link #available()}
 * false and the chain unavailable, never broken audio.
 */
final class VoiceBridge implements VoiceApi {
    private static final String TAG = "hollow_voice";
    private static final int EXPECTED_ABI = 1;
    private static final boolean LOADED;

    static final VoiceBridge INSTANCE = new VoiceBridge();

    /** The nine natives, as {@link #probe} calls them. */
    interface Natives {
        int abiVersion();
        long create(int rate, String json);
        int setSettings(long handle, String json);
        int process(long handle, ByteBuffer buffer, int len, int rate);
        void setMuted(long handle, boolean muted);
        void setHold(long handle, boolean hold);
        void reset(long handle);
        int stats(long handle, float[] out, long[] frames);
        void free(long handle);
    }

    private static final Natives REAL = new Natives() {
        @Override public int abiVersion() { return nativeAbiVersion(); }
        @Override public long create(int rate, String json) { return nativeCreate(rate, json); }
        @Override public int setSettings(long h, String json) { return nativeSetSettings(h, json); }
        @Override public int process(long h, ByteBuffer b, int len, int rate) {
            return nativeProcess(h, b, len, rate);
        }
        @Override public void setMuted(long h, boolean m) { nativeSetMuted(h, m); }
        @Override public void setHold(long h, boolean m) { nativeSetHold(h, m); }
        @Override public void reset(long h) { nativeReset(h); }
        @Override public int stats(long h, float[] f, long[] n) { return nativeStats(h, f, n); }
        @Override public void free(long h) { nativeFree(h); }
    };

    /**
     * Whether the chain may be used: the ABI matches and every native method
     * resolves. ART links a native at its first call, so each is called here
     * once, with a null handle (Rust answers those without touching
     * anything) and an invalid rate for create: a missing symbol then throws
     * at load, never later on the audio thread.
     */
    static boolean probe(Natives n) {
        try {
            final int abi = n.abiVersion();
            if (abi != EXPECTED_ABI) {
                Log.w(TAG, "ABI mismatch (core " + abi + ", plugin expects "
                        + EXPECTED_ABI + "); voice chain unavailable");
                return false;
            }
            n.create(0, null);
            n.setSettings(0, "{}");
            n.process(0, null, 0, 0);
            n.setMuted(0, false);
            n.setHold(0, false);
            n.reset(0);
            n.stats(0, new float[VoiceApi.STATS_FLOATS], new long[1]);
            n.free(0);
            return true;
        } catch (Throwable t) {
            Log.w(TAG, "hollow_core voice natives unavailable: " + t);
            return false;
        }
    }

    static {
        boolean ok = false;
        try {
            System.loadLibrary("hollow_core");
            ok = probe(REAL);
        } catch (Throwable t) {
            Log.w(TAG, "hollow_core voice natives unavailable: " + t);
        }
        LOADED = ok;
    }

    private VoiceBridge() {}

    @Override
    public boolean available() {
        return LOADED;
    }

    @Override
    public long create(int rate, String json) {
        if (!LOADED) return 0;
        try {
            return nativeCreate(rate, json);
        } catch (Throwable t) {
            Log.w(TAG, "create failed: " + t);
            return 0;
        }
    }

    @Override
    public int setSettings(long handle, String json) {
        if (!LOADED || handle == 0) return 1;
        return nativeSetSettings(handle, json);
    }

    @Override
    public int process(long handle, ByteBuffer buffer, int len, int rate) {
        if (!LOADED || handle == 0) return 1;
        return nativeProcess(handle, buffer, len, rate);
    }

    @Override
    public void setMuted(long handle, boolean muted) {
        if (LOADED && handle != 0) nativeSetMuted(handle, muted);
    }

    @Override
    public void setHold(long handle, boolean hold) {
        if (LOADED && handle != 0) nativeSetHold(handle, hold);
    }

    @Override
    public void reset(long handle) {
        if (LOADED && handle != 0) nativeReset(handle);
    }

    @Override
    public int stats(long handle, float[] out, long[] frames) {
        if (!LOADED || handle == 0) return 1;
        return nativeStats(handle, out, frames);
    }

    @Override
    public void free(long handle) {
        if (LOADED && handle != 0) nativeFree(handle);
    }

    private static native int nativeAbiVersion();
    private static native long nativeCreate(int rate, String json);
    private static native int nativeSetSettings(long handle, String json);
    private static native int nativeProcess(long handle, ByteBuffer buffer,
            int len, int rate);
    private static native void nativeSetMuted(long handle, boolean muted);
    private static native void nativeSetHold(long handle, boolean hold);
    private static native void nativeReset(long handle);
    private static native int nativeStats(long handle, float[] out,
            long[] frames);
    private static native void nativeFree(long handle);
}
