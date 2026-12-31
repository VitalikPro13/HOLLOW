package com.cloudwebrtc.webrtc.video;

import android.util.Log;

import java.nio.ByteBuffer;

/**
 * Runtime bridge to the background blur hollow_core exports through JNI
 * (rust/hollow_core/src/blur_ffi.rs). The export names over there derive from THIS class's
 * full name and its native method names: renaming or moving either silently unbinds the
 * blur. Bound as {@code VoiceBridge} is: any failure leaves every create refused, and a
 * camera that asked for blur stays off.
 */
final class BlurBridge implements BlurApi {
    private static final String TAG = "hollow_blur";
    private static final int EXPECTED_ABI = 1;
    private static final boolean LOADED;

    static final BlurBridge INSTANCE = new BlurBridge();

    /**
     * ART links a native at its first call, so each is called here once with handle 0 (Rust
     * refuses that untouched): a missing one shows now, never on the camera thread. Only
     * nativeCreate waits for its first real call, which is not on that thread either.
     */
    private static boolean probe() {
        final int abi = nativeAbiVersion();
        if (abi != EXPECTED_ABI) {
            Log.w(TAG, "ABI mismatch (core " + abi + ", plugin expects " + EXPECTED_ABI
                    + "); background blur unavailable");
            return false;
        }
        nativeOutputSize(0, 0, 0);
        nativeProcess(0, null, null, null, 0, 0, 0, false, null, null, null, 0, 0, new int[6]);
        nativeReset(0);
        nativeStats(0, new float[STATS_FLOATS], new long[STATS_COUNTS]);
        nativeFree(0);
        return true;
    }

    static {
        boolean ok = false;
        try {
            System.loadLibrary("hollow_core");
            ok = probe();
        } catch (Throwable t) {
            Log.w(TAG, "hollow_core blur natives unavailable: " + t);
        }
        LOADED = ok;
    }

    private BlurBridge() {}

    @Override
    public long create() {
        return LOADED ? nativeCreate(EXPECTED_ABI) : 0;
    }

    @Override
    public long outputSize(long handle, int width, int height) {
        return nativeOutputSize(handle, width, height);
    }

    @Override
    public int process(long handle, ByteBuffer y, ByteBuffer u, ByteBuffer v, int width,
            int height, int rotation, boolean fullRange, ByteBuffer outY, ByteBuffer outU,
            ByteBuffer outV, int outWidth, int outHeight, int[] strides) {
        return nativeProcess(handle, y, u, v, width, height, rotation, fullRange, outY, outU,
                outV, outWidth, outHeight, strides);
    }

    @Override
    public void reset(long handle) {
        nativeReset(handle);
    }

    @Override
    public int stats(long handle, float[] floats, long[] counts) {
        return nativeStats(handle, floats, counts);
    }

    @Override
    public void free(long handle) {
        nativeFree(handle);
    }

    private static native int nativeAbiVersion();
    private static native long nativeCreate(int abi);
    private static native long nativeOutputSize(long handle, int width, int height);
    private static native int nativeProcess(long handle, ByteBuffer y, ByteBuffer u,
            ByteBuffer v, int width, int height, int rotation, boolean fullRange,
            ByteBuffer outY, ByteBuffer outU, ByteBuffer outV, int outWidth, int outHeight,
            int[] strides);
    private static native void nativeReset(long handle);
    private static native int nativeStats(long handle, float[] floats, long[] counts);
    private static native void nativeFree(long handle);
}
