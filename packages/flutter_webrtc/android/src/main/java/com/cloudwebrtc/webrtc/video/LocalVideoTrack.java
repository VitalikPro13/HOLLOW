package com.cloudwebrtc.webrtc.video;

import androidx.annotation.Nullable;

import com.cloudwebrtc.webrtc.LocalTrack;

import org.webrtc.VideoFrame;
import org.webrtc.VideoProcessor;
import org.webrtc.VideoSink;
import org.webrtc.VideoTrack;

import java.util.ArrayList;
import java.util.List;

public class LocalVideoTrack extends LocalTrack implements VideoProcessor {
    public interface ExternalVideoFrameProcessing {
        /**
         * Process a video frame. Called on the capture thread.
         *
         * Do not release {@code frame}. To replace it, return a new frame:
         * the track releases that frame once it has been delivered.
         * @param frame
         * @return The processed video frame, or {@code frame} itself; null = nothing is sent.
         */
        public abstract VideoFrame onFrame(VideoFrame frame);
    }

    public LocalVideoTrack(VideoTrack videoTrack) {
        this(videoTrack, null);
    }

    /** Hollow fork: the track a camera's source runs through, with the gate every picture
     *  passes before the processors and the source see it. */
    public LocalVideoTrack(VideoTrack videoTrack, @Nullable CameraFilter cameraFilter) {
        super(videoTrack);
        this.cameraFilter = cameraFilter;
    }

    /** Null for a screen share, a remote track, and a second track on a running camera. */
    @Nullable
    private final CameraFilter cameraFilter;

    List<ExternalVideoFrameProcessing> processors = new ArrayList<>();

    public void addProcessor(ExternalVideoFrameProcessing processor) {
        synchronized (processors) {
            processors.add(processor);
        }
    }

    public void removeProcessor(ExternalVideoFrameProcessing processor) {
        synchronized (processors) {
            processors.remove(processor);
        }
    }

    private VideoSink sink = null;

    @Override
    public void setSink(@Nullable VideoSink videoSink) {
        sink = videoSink;
    }

    @Override
    public void onCapturerStarted(boolean b) {
        if (cameraFilter != null) cameraFilter.onCameraStarted();
    }

    @Override
    public void onCapturerStopped() {}

    @Override
    public void onFrameCaptured(VideoFrame videoFrame) {
        if (sink == null) return;
        if (cameraFilter != null) {
            cameraFilter.onFrame(videoFrame, this::process);
        } else {
            process(videoFrame);
        }
    }

    private void process(VideoFrame videoFrame) {
        VideoFrame frame = videoFrame;
        synchronized (processors) {
            for (ExternalVideoFrameProcessing processor : processors) {
                VideoFrame processed = processor.onFrame(frame);
                // Release a frame made by an earlier processor once it is
                // replaced. The capturer releases the original frame.
                if (processed != frame && frame != videoFrame) {
                    frame.release();
                }
                frame = processed;
                // The source cannot take null for a picture.
                if (frame == null) return;
            }
        }
        sink.onFrame(frame);
        if (frame != videoFrame) {
            frame.release();
        }
    }
}
