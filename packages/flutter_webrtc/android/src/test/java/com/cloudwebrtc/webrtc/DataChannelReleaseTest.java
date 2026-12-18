package com.cloudwebrtc.webrtc;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

import com.cloudwebrtc.webrtc.utils.ConstraintsMap;

import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import org.junit.Test;
import org.webrtc.DataChannel;
import org.webrtc.PeerConnection;

import io.flutter.plugin.common.BinaryMessenger;
import io.flutter.plugin.common.MethodChannel;

/**
 * Hollow fork: a disposed connection leaves no data channel behind (no event handler, no
 * observer, no native reference), else a peer that makes us redial grows memory without
 * end (HOL-SEC-294's residual on Android).
 */
public class DataChannelReleaseTest {

    /** One ordered record of what native objects saw, across the connection and its channels. */
    static final class Log {
        final List<String> steps = new ArrayList<>();
        int indexOf(String step) {
            int i = steps.indexOf(step);
            assertTrue("missing step " + step + " in " + steps, i >= 0);
            return i;
        }
    }

    static final class FakeChannel extends DataChannel {
        final int sid;
        final Log log;
        boolean observed;
        boolean disposed;

        FakeChannel(int sid, Log log) {
            super(0L);
            this.sid = sid;
            this.log = log;
        }

        @Override public void registerObserver(DataChannel.Observer observer) {
            observed = true;
        }
        @Override public void unregisterObserver() {
            observed = false;
            log.steps.add("unregister " + sid);
        }
        @Override public String label() { return "hollow"; }
        @Override public int id() { return sid; }
        @Override public DataChannel.State state() { return DataChannel.State.OPEN; }
        @Override public long bufferedAmount() { return 0; }
        @Override public void close() { log.steps.add("close " + sid); }
        @Override public boolean send(DataChannel.Buffer buffer) { return true; }
        @Override public void dispose() {
            disposed = true;
            log.steps.add("dispose " + sid);
        }
    }

    static final class FakePeerConnection extends PeerConnection {
        final Log log;
        final List<FakeChannel> made = new ArrayList<>();

        FakePeerConnection(Log log) {
            super(() -> 0L);
            this.log = log;
        }

        @Override public DataChannel createDataChannel(String label, DataChannel.Init init) {
            FakeChannel c = new FakeChannel(100 + made.size(), log);
            made.add(c);
            return c;
        }
        @Override public void close() { log.steps.add("pc close"); }
        @Override public void dispose() { log.steps.add("pc dispose"); }
    }

    /** Keeps the handlers registered on it, as Flutter's messenger does. */
    static final class HandlerMessenger implements BinaryMessenger {
        final Map<String, BinaryMessageHandler> handlers = new HashMap<>();

        @Override public void send(String channel, ByteBuffer message) {}
        @Override public void send(String channel, ByteBuffer message, BinaryReply callback) {}
        @Override public void setMessageHandler(String channel, BinaryMessageHandler handler) {
            if (handler == null) {
                handlers.remove(channel);
            } else {
                handlers.put(channel, handler);
            }
        }

        List<String> dataChannelHandlers() {
            List<String> out = new ArrayList<>();
            for (String name : handlers.keySet()) {
                if (name.startsWith("FlutterWebRTC/dataChannelEvent")) out.add(name);
            }
            return out;
        }
    }

    static final class NullResult implements MethodChannel.Result {
        Object value;
        @Override public void success(Object result) { value = result; }
        @Override public void error(String code, String message, Object details) {}
        @Override public void notImplemented() {}
    }

    private static PeerConnectionObserver connection(HandlerMessenger messenger, FakePeerConnection native_) {
        PeerConnectionObserver pc = new PeerConnectionObserver(null, null, messenger, "pc");
        pc.setPeerConnection(native_);
        return pc;
    }

    private static List<FakeChannel> peerOpens(PeerConnectionObserver pc, Log log, int n) {
        List<FakeChannel> out = new ArrayList<>();
        for (int i = 0; i < n; i++) {
            FakeChannel c = new FakeChannel(i, log);
            out.add(c);
            pc.onDataChannel(c);
        }
        return out;
    }

    private static void assertReleasedAfterClose(Log log, List<FakeChannel> channels) {
        int pcClose = log.indexOf("pc close");
        for (FakeChannel c : channels) {
            assertEquals("channel " + c.sid + " still observed", false, c.observed);
            assertEquals("channel " + c.sid + " let go", true, c.disposed);
            int unregister = log.indexOf("unregister " + c.sid);
            int dispose = log.indexOf("dispose " + c.sid);
            assertTrue("channel " + c.sid + " unregistered before the connection closed", unregister > pcClose);
            assertTrue("channel " + c.sid + " disposed before it was unregistered", dispose > unregister);
        }
    }

    @Test
    public void closeThenDisposeLetsEveryChannelGo() {
        Log log = new Log();
        HandlerMessenger messenger = new HandlerMessenger();
        FakePeerConnection native_ = new FakePeerConnection(log);
        PeerConnectionObserver pc = connection(messenger, native_);

        List<FakeChannel> all = new ArrayList<>(peerOpens(pc, log, 3));
        ConstraintsMap init = new ConstraintsMap();
        NullResult created = new NullResult();
        pc.createDataChannel("hollow-data", init, created);
        all.addAll(native_.made);
        assertEquals(4, messenger.dataChannelHandlers().size());

        pc.close();
        assertEquals("close keeps the handlers Dart may still cancel", 4,
                messenger.dataChannelHandlers().size());
        pc.dispose();

        assertEquals("handlers left after dispose", new ArrayList<String>(),
                messenger.dataChannelHandlers());
        assertReleasedAfterClose(log, all);
    }

    @Test
    public void aChannelDartClosedIsLetGoAtDispose() {
        Log log = new Log();
        HandlerMessenger messenger = new HandlerMessenger();
        FakePeerConnection native_ = new FakePeerConnection(log);
        PeerConnectionObserver pc = connection(messenger, native_);
        NullResult created = new NullResult();
        pc.createDataChannel("hollow-data", new ConstraintsMap(), created);
        String flutterId = (String) ((Map<?, ?>) created.value).get("flutterId");

        pc.dataChannelClose(flutterId);
        assertEquals("Dart cancelled before closing, so its handler goes at once",
                new ArrayList<String>(), messenger.dataChannelHandlers());
        assertEquals("not freed while WebRTC may still call it", false, native_.made.get(0).disposed);

        pc.dispose();
        assertReleasedAfterClose(log, native_.made);
    }

    @Test
    public void disposeWithoutCloseClosesFirst() {
        Log log = new Log();
        HandlerMessenger messenger = new HandlerMessenger();
        FakePeerConnection native_ = new FakePeerConnection(log);
        PeerConnectionObserver pc = connection(messenger, native_);
        List<FakeChannel> opened = peerOpens(pc, log, 2);

        pc.dispose();

        assertEquals(new ArrayList<String>(), messenger.dataChannelHandlers());
        assertReleasedAfterClose(log, opened);
    }
}
