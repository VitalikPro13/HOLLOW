package com.cloudwebrtc.webrtc;

import static org.junit.Assert.assertEquals;

import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

import org.junit.Test;
import org.webrtc.DataChannel;

import io.flutter.plugin.common.BinaryMessenger;
import io.flutter.plugin.common.EventChannel;

/**
 * Hollow fork: a peer that opens data channels without end leaves a connection at most
 * 16 (the bound darwin and the C++ port keep too), and Dart never hears of a refused one.
 */
public class DataChannelCapTest {

    private static final int MAX = 16;

    /** A channel with no native object behind it. */
    static final class FakeChannel extends DataChannel {
        final int sid;
        boolean closed;
        boolean disposed;
        boolean observed;

        FakeChannel(int sid) {
            super(0L);
            this.sid = sid;
        }

        @Override public void registerObserver(DataChannel.Observer observer) { observed = true; }
        @Override public void unregisterObserver() { observed = false; }
        @Override public String label() { return "hollow"; }
        @Override public int id() { return sid; }
        @Override public DataChannel.State state() { return closed ? DataChannel.State.CLOSED : DataChannel.State.OPEN; }
        @Override public long bufferedAmount() { return 0; }
        @Override public void close() { closed = true; }
        @Override public boolean send(DataChannel.Buffer buffer) { return true; }
        @Override public void dispose() { disposed = true; }
    }

    static final class NullMessenger implements BinaryMessenger {
        @Override public void send(String channel, ByteBuffer message) {}
        @Override public void send(String channel, ByteBuffer message, BinaryReply callback) {}
        @Override public void setMessageHandler(String channel, BinaryMessageHandler handler) {}
    }

    static final class Events implements EventChannel.EventSink {
        final List<Object> got = new ArrayList<>();
        @Override public void success(Object event) { got.add(event); }
        @Override public void error(String code, String message, Object details) {}
        @Override public void endOfStream() {}

        int opened() {
            int n = 0;
            for (Object e : got) {
                if ("didOpenDataChannel".equals(((Map<?, ?>) e).get("event"))) n++;
            }
            return n;
        }
    }

    @Test
    public void aPeerThatOpensFortyOneChannelsLeavesSixteen() {
        PeerConnectionObserver pc = new PeerConnectionObserver(null, null, new NullMessenger(), "pc");
        Events events = new Events();
        pc.onListen(null, events);
        List<FakeChannel> sent = new ArrayList<>();
        for (int i = 0; i < 41; i++) {
            FakeChannel c = new FakeChannel(i);
            sent.add(c);
            pc.onDataChannel(c);
        }
        int max = MAX;
        assertEquals("didOpenDataChannel events", max, events.opened());
        for (int i = 0; i < sent.size(); i++) {
            FakeChannel c = sent.get(i);
            boolean kept = i < max;
            assertEquals("channel " + i + " observed", kept, c.observed);
            assertEquals("channel " + i + " closed", !kept, c.closed);
            assertEquals("channel " + i + " let go", !kept, c.disposed);
        }
    }

    @Test
    public void aChannelDartClosesMakesRoomForTheNext() {
        PeerConnectionObserver pc = new PeerConnectionObserver(null, null, new NullMessenger(), "pc");
        Events events = new Events();
        pc.onListen(null, events);
        for (int i = 0; i < MAX; i++) {
            pc.onDataChannel(new FakeChannel(i));
        }
        Object first = ((Map<?, ?>) events.got.get(0)).get("flutterId");
        pc.dataChannelClose((String) first);
        FakeChannel next = new FakeChannel(99);
        pc.onDataChannel(next);
        assertEquals(MAX + 1, events.opened());
        assertEquals(false, next.closed);
    }
}
