package com.cloudwebrtc.webrtc.audio;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * A stand-in for hollow_core's voice chain in the JVM tests: handles are ids
 * into a live table (a freed one is gone, so any later use counts as a use
 * after free), and process() runs a stateful smoother so any feedback from
 * the gate into the chain would show.
 */
class FakeVoiceApi implements VoiceApi {
    static final class Handle {
        final int rate;
        volatile int settings;
        volatile boolean muted;
        volatile boolean hold;
        volatile int resets;
        volatile int lastRate;
        final AtomicLong frames = new AtomicLong();
        float y1 = 0f;
        float g = 1f;

        Handle(int rate) {
            this.rate = rate;
        }
    }

    final ConcurrentHashMap<Long, Handle> live = new ConcurrentHashMap<>();
    final AtomicLong nextId = new AtomicLong(1);
    final AtomicInteger creates = new AtomicInteger();
    /** Creates that have read their settings; a test waits on it to send
     *  newer settings while one is surely in flight. */
    final AtomicInteger createsEntered = new AtomicInteger();
    final AtomicInteger usedAfterFree = new AtomicInteger();
    final AtomicInteger processCalls = new AtomicInteger();
    volatile boolean available = true;
    volatile int createDelayMs = 0;
    volatile boolean createFails = false;
    volatile boolean panics = false;
    volatile int lingerUs = 0;
    final AtomicInteger failedCreates = new AtomicInteger();
    /** When set, the next process() publishes this handle from inside the
     *  frame and then panics: the swap lands while the old handle's frame
     *  still runs. */
    volatile long publishMidFrame = 0;
    volatile CaptureGainProcessor proc;

    static int settingsN(String json) {
        if (json == null) return 0;
        final int i = json.indexOf("\"n\":");
        if (i < 0) return 0;
        int end = i + 4;
        while (end < json.length() && Character.isDigit(json.charAt(end))) end++;
        return Integer.parseInt(json.substring(i + 4, end));
    }

    long add(int rate) {
        final long id = nextId.getAndIncrement();
        live.put(id, new Handle(rate));
        return id;
    }

    private Handle use(long h) {
        final Handle v = live.get(h);
        if (v == null) usedAfterFree.incrementAndGet();
        return v;
    }

    private void linger() {
        final int us = lingerUs;
        if (us <= 0) return;
        final long until = System.nanoTime() + us * 1000L;
        while (System.nanoTime() < until) {
            Thread.yield();
        }
    }

    @Override
    public boolean available() {
        return available;
    }

    @Override
    public long create(int rate, String json) {
        createsEntered.incrementAndGet();
        if (createDelayMs > 0) {
            try {
                Thread.sleep(createDelayMs);
            } catch (InterruptedException e) {
                return 0;
            }
        }
        // Like Rust: settings that do not parse (here: not an object) refuse
        // the create.
        if (createFails || (json != null && !json.startsWith("{"))) {
            failedCreates.incrementAndGet();
            return 0;
        }
        creates.incrementAndGet();
        final long id = add(rate);
        live.get(id).settings = settingsN(json);
        return id;
    }

    @Override
    public int setSettings(long handle, String json) {
        final Handle v = use(handle);
        if (v == null) return 1;
        if (json == null || !json.startsWith("{")) return 1;
        v.settings = settingsN(json);
        linger();
        if (use(handle) == null) return 1;
        return 0;
    }

    @Override
    public int process(long handle, ByteBuffer buffer, int len, int rate) {
        final Handle v = use(handle);
        processCalls.incrementAndGet();
        if (v == null) return 1;
        final long next = publishMidFrame;
        if (next != 0) {
            publishMidFrame = 0;
            proc.publishVoiceHandle(next, rate);
            return PANIC;
        }
        if (panics) return PANIC;
        // The real chain's contract: any supported rate on any handle.
        if (len != rate / 100) return 1;
        v.lastRate = rate;
        final FloatBuffer fb = buffer.order(ByteOrder.nativeOrder()).asFloatBuffer();
        for (int i = 0; i < len; i++) {
            v.y1 = 0.6f * fb.get(i) + 0.4f * v.y1;
            v.g = 0.999f * v.g + 0.001f * (Math.abs(v.y1) > 3000f ? 0.5f : 1.5f);
            fb.put(i, v.y1 * v.g);
        }
        linger();
        if (use(handle) == null) return 1;
        v.frames.incrementAndGet();
        return OK;
    }

    @Override
    public void setMuted(long handle, boolean muted) {
        final Handle v = use(handle);
        if (v != null) v.muted = muted;
    }

    @Override
    public void setHold(long handle, boolean hold) {
        final Handle v = use(handle);
        if (v != null) v.hold = hold;
    }

    @Override
    public void reset(long handle) {
        final Handle v = use(handle);
        if (v == null) return;
        v.resets++;
        v.y1 = 0f;
        v.g = 1f;
    }

    @Override
    public int stats(long handle, float[] out, long[] frames) {
        final Handle v = use(handle);
        if (v == null) return 1;
        linger();
        if (use(handle) == null) return 1;
        out[0] = 1f;          // dpdfnet
        out[4] = 0.5f;        // vad
        out[12] = 40f;        // delay
        frames[0] = v.frames.get();
        return 0;
    }

    @Override
    public void free(long handle) {
        if (live.remove(handle) == null) usedAfterFree.incrementAndGet();
    }
}
