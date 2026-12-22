package com.cloudwebrtc.webrtc.audio;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.Map;

import org.junit.Test;

/**
 * The Android port's glue rules around the voice handle, the checks of the
 * C++ port's voice_glue_test.cc (review of v2-glue, Dec 13), read through
 * captureLevel as the app reads them: a frame Rust never saw is reported
 * (rc 4, counted), a frame runs at its own 10 ms rate, a refused settings
 * JSON never becomes the next create's, a failed create is not retried by
 * every level poll, a panic latch belongs to the handle that panicked, and
 * the bridge binds only when every native method resolves.
 */
public class CaptureGainProcessorGlueTest {
    private static ByteBuffer frame(int len, boolean direct) {
        ByteBuffer b = direct
                ? ByteBuffer.allocateDirect(len * 4).order(ByteOrder.nativeOrder())
                : ByteBuffer.allocate(len * 4).order(ByteOrder.nativeOrder());
        for (int i = 0; i < len; i++) b.putFloat(i * 4, 1000f);
        return b;
    }

    private static void feed(CaptureGainProcessor p, int len, int n, boolean direct) {
        for (int i = 0; i < n; i++) p.process(1, len, frame(len, direct));
    }

    private static void waitCreates(CaptureGainProcessor p) throws InterruptedException {
        for (int i = 0; i < 5000 && p.createRunning(); i++) Thread.sleep(1);
        assertFalse("the create ended", p.createRunning());
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> voice(CaptureGainProcessor p) {
        return (Map<String, Object>) p.captureLevel().get("voice");
    }

    private static CaptureGainProcessor ready(FakeVoiceApi api) throws Exception {
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        api.proc = p;
        p.initialize(48000, 1);
        assertTrue("settings accepted", p.setVoiceChain("{}"));
        waitCreates(p);
        assertEquals("ready", "ready", voice(p).get("state"));
        return p;
    }

    private static FakeVoiceApi.Handle live(FakeVoiceApi api) {
        assertEquals("one handle", 1, api.live.size());
        return api.live.values().iterator().next();
    }

    @Test
    public void framesWithNoHandleAreCountedRaw() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        p.initialize(48000, 1);
        feed(p, 480, 5, true);
        assertEquals("frames with no handle yet are counted raw", 5, voice(p).get("raw"));
        assertTrue("settings accepted", p.setVoiceChain("{}"));
        waitCreates(p);
        feed(p, 480, 5, true);
        assertEquals("frames through the handle are not raw", 5, voice(p).get("raw"));
    }

    @Test
    public void aFrameRustNeverSawIsReported() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = ready(api);
        feed(p, 160, 50, true);
        Map<String, Object> m = voice(p);
        assertEquals("a 10 ms frame at 16 kHz runs", 0, m.get("rc"));
        assertEquals("every 16 kHz frame reached Rust", 50, live(api).frames.get());
        assertEquals("at the frame's own rate", 16000, live(api).lastRate);
        feed(p, 7, 3, true);
        feed(p, 480, 2, false);
        m = voice(p);
        assertEquals("an unknown shape reads rc 4", 4, m.get("rc"));
        assertEquals("each skipped frame counted", 5, m.get("skipped"));
        assertEquals("frames the handle was offered", 55, m.get("seen"));
        assertEquals("the skipped frames never reached Rust", 50, live(api).frames.get());
        p.initialize(48000, 1);
        feed(p, 480, 2, true);
        m = voice(p);
        assertEquals("a new stream clears the rc", 0, m.get("rc"));
        assertEquals("offered frames count from the restart", 2, m.get("seen"));
    }

    @Test
    public void aRefusedJsonIsNeverKept() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = ready(api);
        assertFalse("a refused JSON returns false", p.setVoiceChain("not json"));
        waitCreates(p);
        p.initialize(16000, 1);
        for (int i = 0; i < 25; i++) {
            p.captureLevel();
            waitCreates(p);
        }
        assertEquals("the refused JSON never fed a create", 0, api.failedCreates.get());
        assertEquals("one create, then one for the moved rate", 2, api.creates.get());
    }

    @Test
    public void aFailedCreateIsNotRetriedByThePoll() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = ready(api);
        api.createFails = true;
        p.initialize(16000, 1);
        for (int i = 0; i < 25; i++) {
            p.captureLevel();
            waitCreates(p);
        }
        assertEquals("a failed rate-move create is not retried per poll", 1,
                api.failedCreates.get());
        assertEquals("the old handle keeps running", "ready", voice(p).get("state"));
        api.createFails = false;
        p.setVoiceChain("{}");
        waitCreates(p);
        assertEquals("a capture start retries", 2, api.creates.get());
    }

    @Test
    public void thePanicLatchBelongsToItsHandle() throws Exception {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = ready(api);
        final long fresh = api.add(48000);
        api.publishMidFrame = fresh;
        feed(p, 480, 1, true);
        assertEquals("the new handle is not bypassed", "ready", voice(p).get("state"));
        feed(p, 480, 4, true);
        assertEquals("frames run through the new handle", 4,
                api.live.get(fresh).frames.get());
        api.panics = true;
        feed(p, 480, 2, true);
        assertEquals("the panicked handle reads bypassed", "bypassed", voice(p).get("state"));
        api.panics = false;
        feed(p, 480, 2, true);
        assertEquals("a bypassed handle is not called again", 4,
                api.live.get(fresh).frames.get());
    }

    /** Every native, called the way the bridge probes it at load. */
    private static final class Probe implements VoiceBridge.Natives {
        String missing;
        int abi = 1;

        private void call(String name) {
            if (name.equals(missing)) throw new UnsatisfiedLinkError(name);
        }

        @Override public int abiVersion() { call("abiVersion"); return abi; }
        @Override public long create(int rate, String json) { call("create"); return 0; }
        @Override public int setSettings(long h, String json) { call("setSettings"); return 1; }
        @Override public int process(long h, ByteBuffer b, int len, int rate) { call("process"); return 1; }
        @Override public void setMuted(long h, boolean m) { call("setMuted"); }
        @Override public void setHold(long h, boolean m) { call("setHold"); }
        @Override public void reset(long h) { call("reset"); }
        @Override public int stats(long h, float[] f, long[] n) { call("stats"); return 1; }
        @Override public void free(long h) { call("free"); }
    }

    @Test
    public void theBridgeBindsOnlyWhenEveryNativeResolves() {
        assertTrue("all nine resolve: bound", VoiceBridge.probe(new Probe()));
        for (String name : new String[] {"abiVersion", "create", "setSettings", "process",
                "setMuted", "setHold", "reset", "stats", "free"}) {
            Probe probe = new Probe();
            probe.missing = name;
            assertFalse("a missing " + name + " leaves the chain unbound",
                    VoiceBridge.probe(probe));
        }
        Probe wrong = new Probe();
        wrong.abi = 2;
        assertFalse("a wrong ABI leaves it unbound", VoiceBridge.probe(wrong));
    }
}
