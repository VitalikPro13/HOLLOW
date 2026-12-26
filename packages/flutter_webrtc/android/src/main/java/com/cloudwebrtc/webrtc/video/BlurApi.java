package com.cloudwebrtc.webrtc.video;

import java.nio.ByteBuffer;

/**
 * The background blur calls {@link CameraFilter} makes: {@link BlurBridge} in the app, a
 * fake in the JVM tests (which cannot load hollow_core). Mirrors the C ABI in
 * rust/hollow_core/src/blur_ffi.rs; handle 0 = none.
 */
interface BlurApi {
    /** The one {@link #process} answer on which the output may be sent. */
    int SEND = 1;
    /** The filter broke for good. */
    int DEAD = -3;

    /** {@link #stats} floats: level, trouble, wants30, outWidth, outHeight, msAvg, ... */
    int STATS_FLOATS = 12;
    int STATS_COUNTS = 3;

    /** 0 when this app has no usable filter. Loads the models: never on the camera thread. */
    long create();

    /** Width in the upper 32 bits, height in the lower; 0 = no picture of this size. */
    long outputSize(long handle, int width, int height);

    /** I420 in, I420 out, all direct buffers from their start; strides = in y, u, v, out y, u, v. */
    int process(long handle, ByteBuffer y, ByteBuffer u, ByteBuffer v, int width, int height,
            int rotation, boolean fullRange, ByteBuffer outY, ByteBuffer outU, ByteBuffer outV,
            int outWidth, int outHeight, int[] strides);

    /** The next picture gets a mask of its own. */
    void reset(long handle);

    /** 0 ok. */
    int stats(long handle, float[] floats, long[] counts);

    void free(long handle);
}
