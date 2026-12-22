package com.cloudwebrtc.webrtc;

import android.os.Handler;
import android.os.Looper;

import com.cloudwebrtc.webrtc.utils.AnyThreadSink;
import com.cloudwebrtc.webrtc.utils.ConstraintsMap;

import org.webrtc.DataChannel;

import java.nio.charset.Charset;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.concurrent.Executor;

import io.flutter.plugin.common.BinaryMessenger;
import io.flutter.plugin.common.EventChannel;

class DataChannelObserver implements DataChannel.Observer, EventChannel.StreamHandler {

    private final String flutterId;
    private final DataChannel dataChannel;

    private final EventChannel eventChannel;
    /** WebRTC calls this observer on its signaling thread, Dart's listen and cancel come on
     *  the main thread: the sink, the queue and `detached` are touched on the main thread
     *  only, every event hops there first (sendEvent). */
    private final Executor mainThread;
    private EventChannel.EventSink eventSink;
    private final ArrayList eventQueue = new ArrayList();
    /** Dart's handler is gone: late events are dropped, never queued for nobody. */
    private boolean detached;

    DataChannelObserver(BinaryMessenger messenger, String peerConnectionId, String flutterId,
                        DataChannel dataChannel) {
        this(messenger, peerConnectionId, flutterId, dataChannel, MAIN_THREAD);
    }

    DataChannelObserver(BinaryMessenger messenger, String peerConnectionId, String flutterId,
                        DataChannel dataChannel, Executor mainThread) {
        this.flutterId = flutterId;
        this.dataChannel = dataChannel;
        this.mainThread = mainThread;
        eventChannel =
                new EventChannel(messenger, "FlutterWebRTC/dataChannelEvent" + peerConnectionId + flutterId);
        eventChannel.setStreamHandler(this);
    }

    private String dataChannelStateString(DataChannel.State dataChannelState) {
        switch (dataChannelState) {
            case CONNECTING:
                return "connecting";
            case OPEN:
                return "open";
            case CLOSING:
                return "closing";
            case CLOSED:
                return "closed";
        }
        return "";
    }

    @Override
    public void onListen(Object o, EventChannel.EventSink sink) {
        eventSink = new AnyThreadSink(sink);
        for(Object event : eventQueue) {
            eventSink.success(event);
        }
        eventQueue.clear();
    }

    @Override
    public void onCancel(Object o) {
        eventSink = null;
    }

    /** Main thread: removes Dart's handler; WebRTC may still call the observer. */
    void detach() {
        detached = true;
        eventSink = null;
        eventQueue.clear();
        eventChannel.setStreamHandler(null);
    }

    /** Main thread, only once the connection is closed (no callback can be running): lets go
     *  of the handler, the native observer and the channel, unregistering BEFORE the last
     *  reference goes. */
    void release() {
        detach();
        dataChannel.unregisterObserver();
        dataChannel.dispose();
    }
    
    @Override
    public void onBufferedAmountChange(long amount) {
        ConstraintsMap params = new ConstraintsMap();
        params.putString("event", "dataChannelBufferedAmountChange");
        params.putInt("id", dataChannel.id());
        params.putLong("bufferedAmount", dataChannel.bufferedAmount());
        params.putLong("changedAmount", amount);
        sendEvent(params);
    }

    @Override
    public void onStateChange() {
        ConstraintsMap params = new ConstraintsMap();
        params.putString("event", "dataChannelStateChanged");
        params.putInt("id", dataChannel.id());
        params.putString("state", dataChannelStateString(dataChannel.state()));
        sendEvent(params);
    }

    @Override
    public void onMessage(DataChannel.Buffer buffer) {
        ConstraintsMap params = new ConstraintsMap();
        params.putString("event", "dataChannelReceiveMessage");
        params.putInt("id", dataChannel.id());

        byte[] bytes;
        if (buffer.data.hasArray()) {
            bytes = buffer.data.array();
        } else {
            bytes = new byte[buffer.data.remaining()];
            buffer.data.get(bytes);
        }

        if (buffer.binary) {
            params.putString("type", "binary");
            params.putByte("data", bytes);
        } else {
            params.putString("type", "text");
            params.putString("data", new String(bytes, StandardCharsets.UTF_8));
        }

        sendEvent(params);
    }

    private void sendEvent(ConstraintsMap params) {
        final Object event = params.toMap();
        mainThread.execute(() -> {
            if (detached) {
                return;
            }
            if (eventSink != null) {
                eventSink.success(event);
            } else {
                eventQueue.add(event);
            }
        });
    }

    private static final Executor MAIN_THREAD = new Executor() {
        private final Handler handler = new Handler(Looper.getMainLooper());

        @Override
        public void execute(Runnable r) {
            if (Looper.myLooper() == Looper.getMainLooper()) {
                r.run();
            } else {
                handler.post(r);
            }
        }
    };
}
