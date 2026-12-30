package com.cloudwebrtc.webrtc.video;

import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * hollow_blur for the JVM tests: writes BLURRED, answers what a test asks for, can hang, and
 * counts every use of a handle that is not alive.
 */
class FakeBlurApi implements BlurApi {
    static final byte CLEAR = 50;
    static final byte BLURRED = 100;

    final Set<Long> live = Collections.synchronizedSet(new HashSet<>());
    final AtomicInteger creates = new AtomicInteger();
    final AtomicInteger frees = new AtomicInteger();
    final AtomicInteger misused = new AtomicInteger();
    final AtomicInteger processed = new AtomicInteger();
    /** For every processed picture: whether a reset came right before it. */
    final List<Boolean> fresh = Collections.synchronizedList(new ArrayList<>());
    volatile boolean createFails;
    volatile boolean throwsInside;
    volatile int answer = SEND;
    volatile int shrink = 1;
    /** While set, process() stays inside until it opens. */
    volatile CountDownLatch hang;
    volatile int[] lastStrides;
    volatile int lastRotation;
    private volatile boolean resetPending;
    private volatile boolean inside;

    private boolean alive(long handle) {
        final boolean ok = live.contains(handle);
        if (!ok) misused.incrementAndGet();
        return ok;
    }

    boolean lastWasFresh() {
        return fresh.get(fresh.size() - 1);
    }

    @Override
    public long create() {
        if (createFails) return 0;
        final long handle = creates.incrementAndGet();
        live.add(handle);
        return handle;
    }

    @Override
    public long outputSize(long handle, int width, int height) {
        return alive(handle) ? (long) (width / shrink) << 32 | height / shrink : 0;
    }

    @Override
    public int process(long handle, ByteBuffer y, ByteBuffer u, ByteBuffer v, int width,
            int height, int rotation, boolean fullRange, ByteBuffer outY, ByteBuffer outU,
            ByteBuffer outV, int outWidth, int outHeight, int[] strides) {
        if (!alive(handle)) return -1;
        if (inside || fullRange || !y.isDirect() || !outY.isDirect()) misused.incrementAndGet();
        inside = true;
        lastStrides = strides.clone();
        lastRotation = rotation;
        fresh.add(resetPending);
        resetPending = false;
        processed.incrementAndGet();
        for (int i = 0; i < strides[3] * outHeight; i++) outY.put(i, BLURRED);
        final CountDownLatch latch = hang;
        if (latch != null) {
            try {
                latch.await();
            } catch (InterruptedException e) {
                throw new AssertionError(e);
            }
        }
        inside = false;
        if (throwsInside) throw new IllegalStateException("as asked");
        return alive(handle) ? answer : -1;
    }

    @Override
    public void reset(long handle) {
        if (alive(handle)) resetPending = true;
    }

    @Override
    public int stats(long handle, float[] floats, long[] counts) {
        if (!alive(handle)) return 1;
        floats[0] = 2f;
        floats[1] = 1f;
        floats[2] = 1f;
        floats[5] = 7.5f;
        return 0;
    }

    @Override
    public void free(long handle) {
        if (inside) misused.incrementAndGet();
        if (live.remove(handle)) {
            frees.incrementAndGet();
        } else {
            misused.incrementAndGet();
        }
    }
}
