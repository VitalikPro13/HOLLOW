package com.cloudwebrtc.webrtc.video;

import android.util.Log;

import androidx.annotation.Nullable;

import org.webrtc.JavaI420Buffer;
import org.webrtc.VideoFrame;
import org.webrtc.VideoSink;

import java.util.HashMap;
import java.util.Map;

/**
 * Hollow fork (#31): the gate every picture of ONE camera passes before anything else sees
 * it, and the background blur behind it (hollow_core, {@link BlurBridge}). It belongs to the
 * capture, not to a track, and is never put on a screen share.
 *
 * <p>The promise: while blur is on, a picture leaves only as the filter's answer 1. Whatever
 * fails, nothing leaves, and no failure ever turns blur off. The darwin twin is
 * common/darwin/Classes/CameraFilter.m: keep the two in step.
 */
public final class CameraFilter {
    private static final String TAG = "hollow_blur";
    /** Longer inside the filter than this is a hang, not a slow picture. */
    private static final long HUNG_MS = 1000;

    /** Where the filtered picture is written. */
    interface Buffers {
        VideoFrame.I420Buffer allocate(int width, int height);
    }

    /** Null in the app: BlurBridge loads hollow_core when it is first named, and a camera
     *  nobody wants blurred must not do that. */
    @Nullable
    private final BlurApi given;
    private final Buffers buffers;
    /** Camera thread only. */
    private final int[] strides = new int[6];

    /**
     * Guards everything below. Held while a picture is handed on, so an answer to Dart is
     * never overtaken by an older picture, and never while the filter works.
     */
    private final Object lock = new Object();
    /** Whose handle {@link #blur} is. */
    private BlurApi api;
    private long blur;
    private boolean on;
    private boolean dead;
    private boolean closed;
    /** Bumped by every change that makes a picture already on its way worthless. */
    private long turn;
    /** The next blurred picture needs a mask of its own. */
    private boolean fresh = true;
    private boolean inside;
    private long insideSince;
    private int seenWidth;
    private int seenHeight;
    private int seenRotation;
    private long sent;
    private long held;
    private long lastSent;
    private int sentWidth;
    private int sentHeight;

    public CameraFilter() {
        this(null, JavaI420Buffer::allocate);
    }

    CameraFilter(@Nullable BlurApi given, Buffers buffers) {
        this.given = given;
        this.buffers = buffers;
    }

    private static long nowMs() {
        return System.nanoTime() / 1_000_000L;
    }

    /**
     * Makes the blur filter unless there is one (a few ms, never on the camera thread).
     * False when this app's hollow_core has none, or the one here is dead.
     */
    public boolean loadBlur() {
        synchronized (lock) {
            if (blur != 0) return !dead;
        }
        final BlurApi found = given != null ? given : BlurBridge.INSTANCE;
        long made = 0;
        try {
            made = found.create();
        } catch (Throwable t) {
            Log.w(TAG, "create failed: " + t);
        }
        if (made == 0) return false;
        synchronized (lock) {
            if (blur == 0 && !closed) {
                api = found;
                blur = made;
                return true;
            }
        }
        found.free(made);
        return false;
    }

    /** Whether blur is asked for. Stays true when the filter is missing or dead: the camera
     *  then sends nothing. */
    public boolean isOn() {
        synchronized (lock) {
            return on;
        }
    }

    /**
     * Once this returned true, no picture of the other kind leaves. False = blur_unavailable:
     * for on, the camera holds everything from now on; for off, a picture has hung
     * inside the filter for over a second and blur stays on. Never waits for the filter.
     */
    public boolean setOn(boolean wish) {
        synchronized (lock) {
            final boolean hung = inside && nowMs() - insideSince > HUNG_MS;
            if (wish) {
                if (!on) {
                    on = true;
                    fresh = true;
                }
                return !hung && blur != 0 && !dead && !closed;
            }
            if (!on) return true;
            if (hung) return false;
            on = false;
            turn++;
            return true;
        }
    }

    /** Camera thread, before the first picture of a lens that was flipped to, resumed or
     *  changed its mode: no picture of the old capture comes after this. */
    void onCameraStarted() {
        synchronized (lock) {
            fresh = true;
        }
    }

    /** Camera thread: hands {@code next} the picture that may leave, or does not call it. */
    void onFrame(VideoFrame frame, VideoSink next) {
        final long handle;
        final long startTurn;
        final boolean blurred;
        final boolean reset;
        synchronized (lock) {
            final int width = frame.getBuffer().getWidth();
            final int height = frame.getBuffer().getHeight();
            if (width != seenWidth || height != seenHeight || frame.getRotation() != seenRotation) {
                fresh = true;
                seenWidth = width;
                seenHeight = height;
                seenRotation = frame.getRotation();
            }
            if (closed || (on && (blur == 0 || dead || inside))) {
                held++;
                return;
            }
            if (!on) {
                send(frame, next);
                return;
            }
            handle = blur;
            startTurn = turn;
            reset = fresh;
            inside = true;
            insideSince = nowMs();
        }

        VideoFrame out = null;
        int answer = 0;
        try {
            if (reset) api.reset(handle);
            final VideoFrame.I420Buffer input = frame.getBuffer().toI420();
            if (input != null) {
                try {
                    final long size = api.outputSize(handle, input.getWidth(), input.getHeight());
                    if (size != 0) {
                        final VideoFrame.I420Buffer made =
                                buffers.allocate((int) (size >> 32), (int) size);
                        try {
                            answer = process(handle, input, frame.getRotation(), made);
                        } finally {
                            if (answer != BlurApi.SEND) made.release();
                        }
                        if (answer == BlurApi.SEND) {
                            out = new VideoFrame(made, frame.getRotation(), frame.getTimestampNs());
                        }
                    }
                } finally {
                    input.release();
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "picture dropped: " + t);
        }

        final long unused;
        try {
            synchronized (lock) {
                inside = false;
                if (answer == BlurApi.DEAD) dead = true;
                unused = takeUnusedBlur();
                if (out != null && startTurn == turn) {
                    fresh = false;
                    send(out, next);
                } else {
                    held++;
                }
            }
        } finally {
            if (out != null) out.release();
        }
        if (unused != 0) api.free(unused);
    }

    private int process(long handle, VideoFrame.I420Buffer in, int rotation,
            VideoFrame.I420Buffer out) {
        strides[0] = in.getStrideY();
        strides[1] = in.getStrideU();
        strides[2] = in.getStrideV();
        strides[3] = out.getStrideY();
        strides[4] = out.getStrideU();
        strides[5] = out.getStrideV();
        // libwebrtc converts a camera texture to limited range.
        return api.process(handle, in.getDataY(), in.getDataU(), in.getDataV(), in.getWidth(),
                in.getHeight(), rotation, false, out.getDataY(), out.getDataU(), out.getDataV(),
                out.getWidth(), out.getHeight(), strides);
    }

    /** Under the lock. */
    private void send(VideoFrame frame, VideoSink next) {
        next.onFrame(frame);
        sent++;
        lastSent = nowMs();
        sentWidth = frame.getBuffer().getWidth();
        sentHeight = frame.getBuffer().getHeight();
    }

    /** Under the lock: the filter of a closed camera, once no picture is inside it. */
    private long takeUnusedBlur() {
        if (!closed || inside) return 0;
        final long unused = blur;
        blur = 0;
        return unused;
    }

    /** The camera is gone: nothing leaves any more, and the filter is freed once no picture
     *  is inside it. */
    public void close() {
        final long unused;
        synchronized (lock) {
            closed = true;
            turn++;
            unused = takeUnusedBlur();
        }
        if (unused != 0) api.free(unused);
    }

    /** The answer of {@code cameraBlurStats}. */
    public Map<String, Object> stats() {
        final float[] floats = new float[BlurApi.STATS_FLOATS];
        final long[] counts = new long[BlurApi.STATS_COUNTS];
        final Map<String, Object> stats = new HashMap<>();
        synchronized (lock) {
            final boolean works = blur != 0 && !dead && api.stats(blur, floats, counts) == 0;
            stats.put("on", on);
            stats.put("level", works ? (int) floats[0] : 0);
            stats.put("trouble", works ? (int) floats[1] : 0);
            stats.put("wants30", works ? (int) floats[2] : 0);
            stats.put("width", sentWidth);
            stats.put("height", sentHeight);
            stats.put("msAverage", works ? (double) floats[5] : 0.0);
            stats.put("sent", sent);
            stats.put("held", held);
            stats.put("msSinceSent", sent == 0 ? -1L : nowMs() - lastSent);
        }
        return stats;
    }
}
