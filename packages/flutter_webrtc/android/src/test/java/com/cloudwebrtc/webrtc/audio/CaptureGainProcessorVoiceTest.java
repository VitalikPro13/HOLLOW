package com.cloudwebrtc.webrtc.audio;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertTrue;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;

import org.junit.Test;

/**
 * The Android port's voice handle glue, the checks of the C++ port's
 * voice_swap_test.cc: a handle the processor replaces (the capture rate
 * moved) is freed once the audio thread and every settings, mute or stats
 * call left it; one stays alive; settings and flags that land while a
 * handle loads reach it; a failed create, a panic and a missing chain pass
 * frames through.
 */
public class CaptureGainProcessorVoiceTest {
    private static String json(int n) {
        return "{\"n\":" + n + "}";
    }

    private static ByteBuffer frame(int len, float v) {
        ByteBuffer b = ByteBuffer.allocateDirect(len * 4).order(ByteOrder.nativeOrder());
        for (int i = 0; i < len; i++) b.putFloat(i * 4, v);
        return b;
    }

    private static void waitCreates(CaptureGainProcessor p) throws InterruptedException {
        for (int i = 0; i < 5000 && p.createRunning(); i++) Thread.sleep(1);
        assertFalse("the create ended", p.createRunning());
    }

    @Test
    public void swapsFreeOnlyWhatNothingUses() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        api.lingerUs = 150;
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        p.initialize(48000, 1);
        p.ensureVoice(true);
        assertEquals("no create before the first settings", 0, api.creates.get());

        AtomicBoolean stop = new AtomicBoolean(false);
        Thread audio = new Thread(() -> {
            int n = 0;
            while (!stop.get()) {
                final int rate = (n / 40) % 2 == 0 ? 48000 : 16000;
                if (n % 40 == 0) p.initialize(rate, 1);
                p.process(1, rate / 100, frame(rate / 100, 1000f));
                n++;
            }
        });
        audio.start();
        int lastN = 0;
        boolean lastMuted = false;
        boolean lastHold = false;
        final long until = System.nanoTime() + 3_000_000_000L;
        while (System.nanoTime() < until) {
            lastN++;
            assertTrue("settings parsed", p.setVoiceChain(json(lastN)));
            lastMuted = lastN % 3 == 0;
            lastHold = lastN % 5 == 0;
            p.setMuted(lastMuted);
            p.setServoHold(lastHold);
            p.captureLevel();
            Thread.sleep(0, 300_000);
        }
        stop.set(true);
        audio.join();
        waitCreates(p);

        assertTrue("rate moves made new handles", api.creates.get() > 2);
        assertEquals("nothing used a freed handle", 0, api.usedAfterFree.get());
        assertEquals("one handle alive after the swaps", 1, api.live.size());
        assertEquals("every replaced handle freed", api.creates.get() - 1,
                p.retiredVoiceHandles());
        long h = p.publishVoiceHandle(0, 0);
        FakeVoiceApi.Handle live = api.live.get(h);
        assertEquals("the live handle has the newest settings", lastN, live.settings);
        assertEquals("the live handle has the mute flag", lastMuted, live.muted);
        assertEquals("the live handle has the hold flag", lastHold, live.hold);
        api.free(h);

        // Settings and a mute that land while a handle loads reach it.
        api.lingerUs = 0;
        api.createDelayMs = 30;
        final int entered = api.createsEntered.get();
        p.setVoiceChain(json(1000));
        assertTrue("a create runs", p.createRunning());
        while (api.createsEntered.get() == entered) Thread.yield();
        p.setVoiceChain(json(1001));
        p.setMuted(!lastMuted);
        waitCreates(p);
        api.createDelayMs = 0;
        h = p.publishVoiceHandle(0, 0);
        assertEquals("settings sent during the create reach the new handle", 1001,
                api.live.get(h).settings);
        assertEquals("a mute sent during the create reaches it", !lastMuted,
                api.live.get(h).muted);
        p.publishVoiceHandle(h, api.live.get(h).rate);
    }

    @Test
    public void aRateWantedDuringACreateIsCreatedNext() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        p.initialize(48000, 1);
        assertTrue(p.setVoiceChain(json(1)));
        waitCreates(p);
        api.createDelayMs = 30;
        p.initialize(16000, 1);
        p.ensureVoice(false);
        assertTrue("a create for the moved rate runs", p.createRunning());
        p.initialize(48000, 1);
        p.ensureVoice(false);
        waitCreates(p);
        long h = p.publishVoiceHandle(0, 0);
        assertEquals("the rate asked for last is the one running", 48000,
                api.live.get(h).rate);
        assertEquals("the replaced handles were freed", 1, api.live.size());
    }

    @Test
    public void framesRunThroughTheHandleAndStatsReport() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        p.initialize(48000, 1);
        Map<String, Object> before = p.captureLevel();
        @SuppressWarnings("unchecked")
        Map<String, Object> v0 = (Map<String, Object>) before.get("voice");
        assertEquals("loading", v0.get("state"));
        assertFalse("no delay before a handle", v0.containsKey("delayMs"));
        p.setVoiceChain(json(1));
        waitCreates(p);
        for (int i = 0; i < 20; i++) {
            ByteBuffer f = frame(480, 1000f);
            p.process(1, 480, f);
            assertNotEquals("the chain ran on the frame", 1000f, f.getFloat(0), 0f);
        }
        @SuppressWarnings("unchecked")
        Map<String, Object> v = (Map<String, Object>) p.captureLevel().get("voice");
        assertEquals("ready", v.get("state"));
        assertEquals("dpdfnet", v.get("engine"));
        assertEquals(20L, v.get("frames"));
        assertEquals(40.0, (Double) v.get("delayMs"), 0.0);
        long h = p.publishVoiceHandle(0, 0);
        assertEquals("the stream start reset the handle once", 1, api.live.get(h).resets);
    }

    @Test
    public void failuresPassFramesThrough() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        api.createFails = true;
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        p.initialize(48000, 1);
        p.setVoiceChain(json(1));
        waitCreates(p);
        assertEquals("failed", p.voiceState());
        ByteBuffer f = frame(480, 1000f);
        p.process(1, 480, f);
        assertEquals("no handle: the frame is untouched", 1000f, f.getFloat(0), 0f);
        api.createFails = false;
        p.ensureVoice(false);
        waitCreates(p);
        assertEquals("the poll does not retry a failed create", 0, api.creates.get());
        p.setVoiceChain(json(2));
        waitCreates(p);
        assertEquals("a capture start retries it", 1, api.creates.get());
        assertEquals("ready", p.voiceState());

        api.panics = true;
        final int calls = api.processCalls.get();
        f = frame(480, 1000f);
        p.process(1, 480, f);
        p.process(1, 480, f);
        assertEquals("a panicked frame is untouched", 1000f, f.getFloat(0), 0f);
        assertEquals("a panicked handle is not called again", calls + 1,
                api.processCalls.get());
        assertEquals("bypassed", p.voiceState());

        FakeVoiceApi gone = new FakeVoiceApi();
        gone.available = false;
        CaptureGainProcessor q = new CaptureGainProcessor(gone);
        q.initialize(48000, 1);
        q.setVoiceChain(json(1));
        assertFalse("no create without the chain", q.createRunning());
        assertEquals("unavailable", q.voiceState());
    }
}
