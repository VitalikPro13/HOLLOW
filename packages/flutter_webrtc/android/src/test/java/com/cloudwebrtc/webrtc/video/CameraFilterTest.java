package com.cloudwebrtc.webrtc.video;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.webrtc.JavaI420Buffer;
import org.webrtc.VideoFrame;

/**
 * The background blur's gate on Android (#31), through the LocalVideoTrack the camera's source
 * runs: with blur on, a picture reaches the source only as hollow_blur's answer 1.
 */
public class CameraFilterTest {
    private static final byte CLEAR = FakeBlurApi.CLEAR;
    private static final byte BLURRED = FakeBlurApi.BLURRED;
    private static final long SECONDS = 10;

    private final FakeBlurApi api = new FakeBlurApi();
    /** Buffers made and not released yet, the camera's and the filter's. */
    private final AtomicInteger alive = new AtomicInteger();
    /** What the source was handed, by brightness. */
    private final List<Byte> left = Collections.synchronizedList(new ArrayList<>());
    private final ExecutorService camera = Executors.newSingleThreadExecutor();
    private volatile VideoFrame.Buffer lastBuffer;
    private volatile int lastWidth;
    private volatile int lastRotation;
    private volatile Runnable whileLeaving;
    private CameraFilter filter;
    private LocalVideoTrack track;

    private JavaI420Buffer buffer(int width, int height, byte luma) {
        alive.incrementAndGet();
        final int half = (width + 1) / 2;
        final int stride = width + 8;
        final ByteBuffer y = ByteBuffer.allocateDirect(stride * height);
        for (int i = 0; i < y.capacity(); i++) y.put(i, luma);
        return JavaI420Buffer.wrap(width, height, y, stride,
                ByteBuffer.allocateDirect(half * half * 4), half,
                ByteBuffer.allocateDirect(half * half * 4), half, alive::decrementAndGet);
    }

    @Before
    public void open() {
        filter = new CameraFilter(api, (w, h) -> buffer(w, h, (byte) 0));
        track = new LocalVideoTrack(null, filter);
        track.setSink(frame -> {
            final Runnable wait = whileLeaving;
            if (wait != null) wait.run();
            final VideoFrame.I420Buffer i420 = frame.getBuffer().toI420();
            left.add(i420.getDataY().get(0));
            lastWidth = i420.getWidth();
            lastRotation = frame.getRotation();
            lastBuffer = frame.getBuffer();
            i420.release();
        });
    }

    @After
    public void nothingIsLeftBehind() throws Exception {
        whileLeaving = null;
        filter.close();
        camera.shutdown();
        assertTrue(camera.awaitTermination(SECONDS, TimeUnit.SECONDS));
        assertEquals("a handle was used after its free, twice at once, or freed under a picture",
                0, api.misused.get());
        assertEquals("every filter is freed", api.creates.get(), api.frees.get());
        assertEquals("every buffer is given back", 0, alive.get());
    }

    private Future<?> shootLater(int width, int height, int rotation) {
        return camera.submit(() -> {
            final VideoFrame frame = new VideoFrame(buffer(width, height, CLEAR), rotation, 1);
            track.onFrameCaptured(frame);
            frame.release();
        });
    }

    private void shoot(int width, int height, int rotation) throws Exception {
        shootLater(width, height, rotation).get(SECONDS, TimeUnit.SECONDS);
    }

    /** What leaves for one plain picture, -1 for nothing. */
    private int shot() throws Exception {
        final int before = left.size();
        shoot(64, 48, 0);
        return left.size() == before ? -1 : left.get(before);
    }

    private void loadedAndOn() {
        assertTrue(filter.loadBlur());
        assertTrue(filter.setOn(true));
    }

    private void waitInside(int processed) throws Exception {
        for (int i = 0; i < 5000 && api.processed.get() <= processed; i++) Thread.sleep(1);
        assertTrue(api.processed.get() > processed);
    }

    @Test
    public void offIsTheCamerasOwnPicture() throws Exception {
        assertEquals(CLEAR, shot());
        assertTrue(filter.loadBlur());
        assertEquals(CLEAR, shot());
        assertEquals(0, api.processed.get());
        assertEquals(1, api.creates.get());
        assertTrue(filter.loadBlur());
        assertEquals("one filter for a camera", 1, api.creates.get());
    }

    @Test
    public void onIsTheFiltersPicture() throws Exception {
        assertEquals(-1L, filter.stats().get("msSinceSent"));
        loadedAndOn();
        assertEquals(BLURRED, shot());
        assertTrue("the first picture has a fresh mask", api.lastWasFresh());
        assertEquals(BLURRED, shot());
        assertFalse("and it is kept", api.lastWasFresh());
        assertEquals(72, api.lastStrides[0]);
        assertEquals(32, api.lastStrides[1]);
        assertEquals(72, api.lastStrides[3]);
        assertEquals(true, filter.stats().get("on"));
        assertEquals(2, filter.stats().get("level"));
        assertEquals(1, filter.stats().get("trouble"));
        assertEquals(1, filter.stats().get("wants30"));
        assertEquals(64, filter.stats().get("width"));
        assertEquals(48, filter.stats().get("height"));
        assertEquals(7.5, filter.stats().get("msAverage"));
        assertEquals(2L, filter.stats().get("sent"));
        assertEquals(0L, filter.stats().get("held"));
        assertTrue((long) filter.stats().get("msSinceSent") >= 0);
    }

    @Test
    public void onlyTheAnswerOneSends() throws Exception {
        loadedAndOn();
        long held = 0;
        for (int answer : new int[] {0, 2, -1, -2, -4, 3}) {
            api.answer = answer;
            assertEquals("answer " + answer, -1, shot());
            assertEquals(++held, filter.stats().get("held"));
        }
        api.answer = BlurApi.SEND;
        api.throwsInside = true;
        assertEquals("an exception", -1, shot());
        api.throwsInside = false;
        assertEquals(BLURRED, shot());
        assertTrue("refused pictures did not use the fresh mask up", api.lastWasFresh());
    }

    @Test
    public void aDeadFilterHoldsUntilThePersonSaysOff() throws Exception {
        loadedAndOn();
        api.answer = BlurApi.DEAD;
        assertEquals(-1, shot());
        api.answer = BlurApi.SEND;
        final int processed = api.processed.get();
        assertEquals(-1, shot());
        assertEquals("dead for good", processed, api.processed.get());
        assertEquals(2L, filter.stats().get("held"));
        assertEquals(0, filter.stats().get("level"));
        assertEquals(0, filter.stats().get("trouble"));
        assertFalse(filter.loadBlur());
        assertFalse(filter.setOn(true));
        assertTrue(filter.isOn());
        assertEquals(-1, shot());
        assertTrue(filter.setOn(false));
        assertEquals(CLEAR, shot());
        assertFalse(filter.setOn(true));
        assertEquals(-1, shot());
    }

    /** Loads this package's classes anew and notes which. */
    private static final class Watcher extends ClassLoader {
        final Set<String> loaded = new HashSet<>();

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            final String here = "com.cloudwebrtc.webrtc.video.";
            if (!name.startsWith(here)) return super.loadClass(name, resolve);
            final Class<?> known = findLoadedClass(name);
            if (known != null) return known;
            loaded.add(name.substring(here.length()));
            try (InputStream in = getResourceAsStream(name.replace('.', '/') + ".class")) {
                final byte[] code = in.readAllBytes();
                return defineClass(name, code, 0, code.length);
            } catch (IOException e) {
                throw new ClassNotFoundException(name, e);
            }
        }
    }

    /** BlurBridge loads hollow_core as soon as anybody names it. */
    @Test
    public void aCameraWithoutTheKeyLoadsNoLibrary() throws Exception {
        final Watcher watcher = new Watcher();
        final Class<?> type = watcher.loadClass(CameraFilter.class.getName());
        final Object plain = type.getConstructor().newInstance();
        type.getMethod("stats").invoke(plain);
        assertEquals(false, type.getMethod("setOn", boolean.class).invoke(plain, true));
        assertEquals(true, type.getMethod("setOn", boolean.class).invoke(plain, false));
        assertFalse(watcher.loaded.contains("BlurBridge"));
        assertEquals("the JVM has no hollow_core", false, type.getMethod("loadBlur").invoke(plain));
        assertTrue("asked for blur, it looks", watcher.loaded.contains("BlurBridge"));
        type.getMethod("close").invoke(plain);
    }

    @Test
    public void withoutAFilterOnHoldsEverything() throws Exception {
        api.createFails = true;
        assertFalse(filter.loadBlur());
        assertEquals(CLEAR, shot());
        assertFalse(filter.setOn(true));
        assertEquals(-1, shot());
        assertEquals(true, filter.stats().get("on"));
        assertTrue(filter.setOn(false));
        assertEquals(CLEAR, shot());
    }

    @Test
    public void afterTheAnswerNoPictureOfTheOtherKindLeaves() throws Exception {
        assertTrue(filter.loadBlur());
        final boolean[] stop = {false};
        final Future<?> feeder = camera.submit(() -> {
            while (!stop[0]) {
                final VideoFrame frame = new VideoFrame(buffer(64, 48, CLEAR), 0, 1);
                track.onFrameCaptured(frame);
                frame.release();
                Thread.yield();
            }
        });
        int wrong = 0;
        for (int i = 0; i < 300; i++) {
            final boolean on = i % 2 == 0;
            final int processed = api.fresh.size();
            assertTrue(filter.setOn(on));
            final int from = left.size();
            for (int w = 0; w < 5000 && left.size() < from + 3; w++) Thread.sleep(1);
            for (int k = from; k < from + 3; k++) {
                if (left.get(k) != (on ? BLURRED : CLEAR)) wrong++;
            }
            if (on) assertTrue("a fresh mask after switching on", api.fresh.get(processed));
        }
        stop[0] = true;
        feeder.get(SECONDS, TimeUnit.SECONDS);
        assertEquals(0, wrong);
    }

    @Test
    public void onWaitsForAClearPictureOnItsWay() throws Exception {
        assertTrue(filter.loadBlur());
        final CountDownLatch leaving = new CountDownLatch(1);
        final CountDownLatch go = new CountDownLatch(1);
        whileLeaving = () -> {
            leaving.countDown();
            try {
                go.await();
            } catch (InterruptedException e) {
                throw new AssertionError(e);
            }
        };
        final Future<?> picture = shootLater(64, 48, 0);
        assertTrue(leaving.await(SECONDS, TimeUnit.SECONDS));
        final int[] leftAtAnswer = {-1};
        final Thread press = new Thread(() -> {
            filter.setOn(true);
            leftAtAnswer[0] = left.size();
        });
        press.start();
        press.join(200);
        assertTrue("answered over a clear picture on its way", press.isAlive());
        go.countDown();
        press.join();
        picture.get(SECONDS, TimeUnit.SECONDS);
        assertEquals(1, leftAtAnswer[0]);
        assertEquals(1, left.size());
    }

    @Test
    public void offDoesNotWaitForTheFilter() throws Exception {
        loadedAndOn();
        api.hang = new CountDownLatch(1);
        final Future<?> picture = shootLater(64, 48, 0);
        waitInside(0);
        assertTrue(filter.setOn(false));
        Thread.sleep(1100);
        assertTrue("off again is off, although that picture hangs by now", filter.setOn(false));
        assertFalse(filter.isOn());
        api.hang.countDown();
        picture.get(SECONDS, TimeUnit.SECONDS);
        assertEquals("the picture that was inside does not leave after off", 0, left.size());
        assertEquals(CLEAR, shot());
    }

    @Test
    public void aHangHoldsNobodyUp() throws Exception {
        loadedAndOn();
        assertEquals(BLURRED, shot());
        api.hang = new CountDownLatch(1);
        final Future<?> picture = shootLater(64, 48, 0);
        waitInside(1);
        Thread.sleep(1100);
        final long start = System.nanoTime();
        assertFalse("off cannot be promised", filter.setOn(false));
        assertTrue(filter.isOn());
        assertFalse(filter.setOn(true));
        assertTrue((long) filter.stats().get("msSinceSent") > 1000);
        filter.close();
        assertTrue(System.nanoTime() - start < 500_000_000L);
        assertEquals("not freed under a picture", 0, api.frees.get());
        api.hang.countDown();
        picture.get(SECONDS, TimeUnit.SECONDS);
        assertEquals("freed when the picture is done", 1, api.frees.get());
        assertEquals("and that picture does not leave", 1, left.size());
    }

    @Test
    public void aNewLensOrShapeGetsAFreshMask() throws Exception {
        loadedAndOn();
        shot();
        shot();
        assertFalse(api.lastWasFresh());
        track.onCapturerStarted(true);
        shot();
        assertTrue("flip, resume, new mode", api.lastWasFresh());
        shot();
        assertFalse(api.lastWasFresh());
        shoot(32, 48, 0);
        assertTrue("another size", api.lastWasFresh());
        assertEquals(32, lastWidth);
        shoot(32, 48, 90);
        assertTrue("turned", api.lastWasFresh());
        assertEquals(90, api.lastRotation);
        assertEquals(90, lastRotation);
        api.shrink = 2;
        shot();
        assertEquals("a smaller output, from this very picture on", 32, lastWidth);
        api.shrink = 1;
        shot();
        assertEquals(64, lastWidth);
    }

    @Test
    public void aClosedCameraSendsNothing() throws Exception {
        assertTrue(filter.loadBlur());
        assertEquals(CLEAR, shot());
        filter.close();
        assertEquals(1, api.frees.get());
        assertEquals("a late clear picture", -1, shot());
        assertFalse(filter.setOn(true));
        assertEquals(-1, shot());
        assertFalse("nor can it come back", filter.loadBlur());
    }

    @Test
    public void processorsSeeTheFilteredPictureAndNullIsNothing() throws Exception {
        loadedAndOn();
        final List<Byte> seen = new ArrayList<>();
        final LocalVideoTrack.ExternalVideoFrameProcessing dropper = frame -> {
            seen.add(((VideoFrame.I420Buffer) frame.getBuffer()).getDataY().get(0));
            return null;
        };
        track.addProcessor(dropper);
        assertEquals(-1, shot());
        assertEquals(Collections.singletonList(BLURRED), seen);
        track.removeProcessor(dropper);
        assertEquals(BLURRED, shot());

        final LocalVideoTrack share = new LocalVideoTrack(null);
        final AtomicInteger pictures = new AtomicInteger();
        share.setSink(frame -> pictures.incrementAndGet());
        share.onCapturerStarted(true);
        final VideoFrame frame = new VideoFrame(buffer(64, 48, CLEAR), 0, 1);
        share.onFrameCaptured(frame);
        share.addProcessor(dropper);
        share.onFrameCaptured(frame);
        frame.release();
        assertEquals("a screen share has no filter, and null is a dropped picture there too",
                1, pictures.get());
    }
}
