package com.cloudwebrtc.webrtc;

import static org.junit.Assert.assertEquals;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Executor;

import org.junit.Test;
import org.webrtc.DataChannel;

import io.flutter.plugin.common.EventChannel;

/**
 * Hollow fork: WebRTC calls a data channel's observer on its signaling thread while Dart's
 * listen and cancel run on the main thread, so the event queue and sink are touched on the
 * main thread only (an ArrayList walked by one thread and appended by another throws, and
 * that channel's events are lost).
 */
public class DataChannelEventThreadTest {

    /** The main thread's queue, run by the test when it says so. */
    static final class MainQueue implements Executor {
        final List<Runnable> pending = new ArrayList<>();
        @Override public void execute(Runnable r) { pending.add(r); }
        void drain() {
            while (!pending.isEmpty()) pending.remove(0).run();
        }
    }

    static final class Sink implements EventChannel.EventSink {
        final List<String> got = new ArrayList<>();
        @Override public void success(Object event) {
            Map<?, ?> m = (Map<?, ?>) event;
            Object data = m.get("data");
            got.add(m.get("event") + (data == null ? "" : ":" + data));
        }
        @Override public void error(String code, String message, Object details) {}
        @Override public void endOfStream() {}
    }

    private static DataChannel.Buffer text(String s) {
        return new DataChannel.Buffer(ByteBuffer.wrap(s.getBytes(StandardCharsets.UTF_8)), false);
    }

    private static DataChannelObserver observer(MainQueue main) {
        return new DataChannelObserver(new DataChannelReleaseTest.HandlerMessenger(), "pc", "dc",
                new DataChannelCapTest.FakeChannel(1), main);
    }

    @Test
    public void aSignalingThreadEventWaitsForTheMainThread() {
        MainQueue main = new MainQueue();
        DataChannelObserver dc = observer(main);
        Sink sink = new Sink();
        dc.onListen(null, sink);

        dc.onMessage(text("a"));
        assertEquals("delivered off the main thread", new ArrayList<String>(), sink.got);

        main.drain();
        assertEquals(1, sink.got.size());
    }

    @Test
    public void eventsBeforeAndAfterListenKeepTheirOrder() {
        MainQueue main = new MainQueue();
        DataChannelObserver dc = observer(main);
        Sink sink = new Sink();

        dc.onMessage(text("1"));
        main.drain();
        dc.onMessage(text("2"));
        dc.onListen(null, sink);
        dc.onMessage(text("3"));
        main.drain();

        List<String> want = new ArrayList<>();
        want.add("dataChannelReceiveMessage:1");
        want.add("dataChannelReceiveMessage:2");
        want.add("dataChannelReceiveMessage:3");
        assertEquals(want, sink.got);
    }

    @Test
    public void nothingReachesDartAfterItsHandlerWent() {
        MainQueue main = new MainQueue();
        DataChannelObserver dc = observer(main);
        Sink sink = new Sink();
        dc.onListen(null, sink);

        dc.onMessage(text("late"));
        dc.detach();
        main.drain();
        dc.onMessage(text("later"));
        main.drain();

        assertEquals(new ArrayList<String>(), sink.got);
        Sink again = new Sink();
        dc.onListen(null, again);
        assertEquals("events kept for nobody", new ArrayList<String>(), again.got);
    }
}
