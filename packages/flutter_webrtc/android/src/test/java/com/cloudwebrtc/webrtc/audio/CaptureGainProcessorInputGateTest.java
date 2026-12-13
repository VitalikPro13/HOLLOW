package com.cloudwebrtc.webrtc.audio;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

import org.junit.Test;

/**
 * #160: the manual input threshold in the Android capture processor, the
 * same checks as the C++ port's input_gate_test.cc. A gated processor is
 * compared with an ungated twin fed the same frames: the gate sits after the
 * chain and never feeds back into it. Each check runs without a voice handle
 * (frames pass through) and with a fake stateful one standing in for
 * hollow_core's Rust chain.
 */
public class CaptureGainProcessorInputGateTest {
    private static final int RATE = 48000;
    private static final int FRAME = RATE / 100;

    private static CaptureGainProcessor make(boolean chain) {
        FakeVoiceApi api = new FakeVoiceApi();
        CaptureGainProcessor p = new CaptureGainProcessor(api);
        if (chain) p.publishVoiceHandle(api.add(RATE), RATE);
        p.initialize(RATE, 1);
        return p;
    }

    /** A 440 Hz tone with its PEAK at {@code peakDb} dBFS, int16-scale. */
    private static float[] tone(float peakDb, int frameIndex) {
        float[] f = new float[FRAME];
        double amp = 32768.0 * Math.pow(10.0, peakDb / 20.0);
        for (int i = 0; i < FRAME; i++) {
            double t = (double) (frameIndex * FRAME + i) / RATE;
            f[i] = (float) (amp * Math.sin(2.0 * Math.PI * 440.0 * t));
        }
        return f;
    }

    private static float[] run(CaptureGainProcessor p, float[] in) {
        return run(p, in, 1);
    }

    private static float[] run(CaptureGainProcessor p, float[] in, int bands) {
        ByteBuffer b = ByteBuffer.allocateDirect(in.length * 4)
                .order(ByteOrder.nativeOrder());
        b.asFloatBuffer().put(in);
        p.process(bands, in.length / bands, b);
        float[] out = new float[in.length];
        b.order(ByteOrder.nativeOrder()).asFloatBuffer().get(out);
        return out;
    }

    private static boolean allZero(float[] a) {
        for (float v : a) {
            if (v != 0f) return false;
        }
        return true;
    }

    @Test
    public void offLeavesTheAudioBitForBit() {
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor plain = make(chain);
            CaptureGainProcessor off = make(chain);
            CaptureGainProcessor wasOn = make(chain);
            off.setInputGate(false, -40f);
            wasOn.setInputGate(true, -40f);
            for (int n = 0; n < 200; n++) {
                if (n == 100) wasOn.setInputGate(false, -40f);
                float level = (n / 10) % 2 == 0 ? -20f : -55f;
                float[] in = tone(level, n);
                float[] a = run(plain, in.clone());
                float[] b = run(off, in.clone());
                float[] c = run(wasOn, in.clone());
                assertArrayEquals("gate configured off changed the audio", a, b, 0f);
                if (n >= 100) {
                    assertArrayEquals("gate switched off still changes the audio", a, c, 0f);
                }
                assertTrue(off.inputGateOpen());
            }
            assertTrue(wasOn.inputGateOpen());
            assertEquals(-100f, wasOn.inputGateLevelDb(), 0f);
        }
    }

    @Test
    public void underTheLineIsSilence() {
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor p = make(chain);
            p.setInputGate(true, -40f);
            for (int n = 0; n < 100; n++) {
                assertTrue("a frame under the threshold left with sound",
                        allZero(run(p, tone(-60f, n))));
                assertFalse(p.inputGateOpen());
            }
            float level = p.inputGateLevelDb();
            assertTrue("the gate level is not the raw RMS: " + level,
                    level > -66f && level < -60f);
            p.setInputGate(true, -70f);
            assertFalse("a lowered threshold did not open the gate",
                    allZero(run(p, tone(-60f, 100))));

            // Switched off while shut: the readouts say off at once.
            CaptureGainProcessor shut = make(chain);
            shut.setInputGate(true, -40f);
            for (int n = 0; n < 20; n++) {
                run(shut, tone(-60f, n));
            }
            assertFalse(shut.inputGateOpen());
            shut.setInputGate(false, -40f);
            run(shut, tone(-60f, 20));
            assertTrue("a gate switched off while shut reports shut",
                    shut.inputGateOpen());
            assertEquals(-100f, shut.inputGateLevelDb(), 0f);
        }
    }

    @Test
    public void aWordPassesWhole() {
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor gated = make(chain);
            CaptureGainProcessor plain = make(chain);
            gated.setInputGate(true, -40f);
            int quietBefore = 20, loud = 30, quietAfter = 100;
            int holdFrames = 400 / 10;
            int ramp = RATE * 5 / 1000;
            for (int n = 0; n < quietBefore + loud + quietAfter; n++) {
                boolean isLoud = n >= quietBefore && n < quietBefore + loud;
                float[] in = tone(isLoud ? -20f : -60f, n);
                float[] g = run(gated, in.clone());
                float[] r = run(plain, in.clone());
                int after = n - (quietBefore + loud);
                if (n < quietBefore) {
                    assertTrue("the gate opened before the word", allZero(g));
                } else if (n == quietBefore) {
                    for (int i = ramp + 1; i < FRAME; i++) {
                        assertEquals("the first loud frame is not whole", r[i], g[i], 0f);
                    }
                    assertTrue(gated.inputGateOpen());
                } else if (isLoud || after < holdFrames) {
                    assertArrayEquals("the word or its tail was cut", r, g, 0f);
                    assertTrue(gated.inputGateOpen());
                } else if (after >= holdFrames + 3) {
                    assertTrue("the gate never closed after the hold", allZero(g));
                    assertFalse(gated.inputGateOpen());
                }
            }
        }
    }

    /** A quiet frame (-60 dBFS peak) that turns into {@code peakDb} at {@code from}. */
    private static float[] lateOnset(float peakDb, int from, int frameIndex) {
        float[] f = tone(-60f, frameIndex);
        float[] loud = tone(peakDb, frameIndex);
        System.arraycopy(loud, from, f, from, FRAME - from);
        return f;
    }

    private static double headSum(float[] a, int n) {
        double s = 0;
        for (int i = 0; i < n; i++) s += Math.abs(a[i]);
        return s;
    }

    @Test
    public void aLateOnsetOpensWhereItStarts() {
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor gated = make(chain);
            CaptureGainProcessor plain = make(chain);
            gated.setInputGate(true, -30f);
            for (int n = 0; n < 20; n++) {
                float[] in = tone(-60f, n);
                run(gated, in.clone());
                run(plain, in.clone());
            }
            int onset = FRAME * 3 / 4;
            float[] in = lateOnset(-24f, onset, 20);
            float[] g = run(gated, in.clone());
            float[] r = run(plain, in.clone());
            assertTrue("a late onset left the gate shut", gated.inputGateOpen());
            boolean afterHeard = false;
            for (int i = 0; i < FRAME; i++) {
                if (i < onset) assertEquals("the gate opened before the onset", 0f, g[i], 0f);
                if (i > onset && g[i] != 0f) afterHeard = true;
                assertTrue("the open ramp overshoots", Math.abs(g[i]) <= Math.abs(r[i]));
            }
            assertTrue("the onset's block left as silence", afterHeard);
            int ramp = RATE * 5 / 1000;
            float[] in2 = tone(-24f, 21);
            float[] g2 = run(gated, in2.clone());
            float[] r2 = run(plain, in2.clone());
            for (int i = ramp - (FRAME - onset) + 1; i < FRAME; i++) {
                assertEquals("the ramp did not start at the onset", r2[i], g2[i], 0f);
            }
        }
    }

    @Test
    public void switchingOffWhileShutRampsBack() {
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor gated = make(chain);
            CaptureGainProcessor plain = make(chain);
            gated.setInputGate(true, -40f);
            for (int n = 0; n < 20; n++) {
                float[] in = tone(-60f, n);
                run(gated, in.clone());
                run(plain, in.clone());
            }
            gated.setInputGate(false, -40f);
            int ramp = RATE * 5 / 1000;
            float[] in = tone(-20f, 20);
            float[] g = run(gated, in.clone());
            float[] r = run(plain, in.clone());
            assertTrue(gated.inputGateOpen());
            assertEquals(-100f, gated.inputGateLevelDb(), 0f);
            assertTrue("switching off jumped straight to full sound",
                    headSum(g, ramp / 2) < headSum(r, ramp / 2) * 0.5);
            for (int i = 0; i < FRAME; i++) {
                assertTrue("the switch-off ramp overshoots", Math.abs(g[i]) <= Math.abs(r[i]));
                if (i > ramp) assertEquals("the switch-off ramp outlasted itself", r[i], g[i], 0f);
            }
            for (int n = 21; n < 40; n++) {
                float[] in2 = tone(n % 2 == 1 ? -20f : -60f, n);
                assertArrayEquals("a gate switched off still changes the audio",
                        run(plain, in2.clone()), run(gated, in2.clone()), 0f);
            }
        }
    }

    @Test
    public void switchingOnMidStreamFades() {
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor gated = make(chain);
            CaptureGainProcessor plain = make(chain);
            for (int n = 0; n < 20; n++) {
                float[] in = tone(-20f, n);
                run(gated, in.clone());
                run(plain, in.clone());
            }
            gated.setInputGate(true, -40f);
            for (int n = 20; n < 26; n++) {
                float[] in = tone(-50f, n);
                float[] g = run(gated, in.clone());
                float[] r = run(plain, in.clone());
                if (n == 20) {
                    assertTrue("switching on cut the sound in one step",
                            headSum(g, FRAME / 10) > headSum(r, FRAME / 10) * 0.9);
                }
                if (n >= 23) assertTrue("the gate never closed", allZero(g));
            }
        }
    }

    @Test
    public void bandsShareTheRamp() {
        final int bands = 3, band = FRAME / bands;
        for (boolean chain : new boolean[] {false, true}) {
            CaptureGainProcessor gated = make(chain);
            CaptureGainProcessor plain = make(chain);
            gated.setInputGate(true, -40f);
            for (int n = 0; n < 21; n++) {
                float[] t = tone(n < 20 ? -60f : -20f, n);
                float[] in = new float[FRAME];
                for (int b = 0; b < bands; b++) System.arraycopy(t, 0, in, b * band, band);
                float[] g = run(gated, in.clone(), bands);
                float[] r = run(plain, in.clone(), bands);
                if (n < 20) continue;
                for (int i = 0; i < band; i++) {
                    if (r[i] == 0f) continue;
                    float g0 = g[i] / r[i];
                    for (int b = 1; b < bands; b++) {
                        float rb = r[b * band + i];
                        if (rb == 0f) continue;
                        assertEquals("the bands took different gains", g0, g[b * band + i] / rb, 1e-4f);
                    }
                }
            }
        }
    }

    /** A capture gap logs a sentinel line; off a device that must not throw. */
    @Test
    public void aCaptureGapIsOnlyLogged() throws InterruptedException {
        CaptureGainProcessor p = make(false);
        run(p, tone(-20f, 0));
        Thread.sleep(45);
        run(p, tone(-20f, 1));
    }

    @Test
    public void noHandleIsPassthrough() {
        CaptureGainProcessor p = make(false);
        for (int n = 0; n < 50; n++) {
            float[] in = tone((n / 5) % 2 == 0 ? -20f : -55f, n);
            assertArrayEquals("a frame without a voice handle was changed",
                    in, run(p, in.clone()), 0f);
        }
    }
}
