package org.webrtc.video;

import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.os.Build;

import androidx.annotation.Nullable;

import com.cloudwebrtc.webrtc.SimulcastVideoEncoderFactoryWrapper;

import org.webrtc.EglBase;
import org.webrtc.HardwareVideoEncoderFactory;
import org.webrtc.SoftwareVideoEncoderFactory;
import org.webrtc.VideoCodecInfo;
import org.webrtc.VideoEncoder;
import org.webrtc.VideoEncoderFactory;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

public class CustomVideoEncoderFactory implements VideoEncoderFactory {
    private SoftwareVideoEncoderFactory softwareVideoEncoderFactory = new SoftwareVideoEncoderFactory();
    private SimulcastVideoEncoderFactoryWrapper simulcastVideoEncoderFactoryWrapper;
    private final EglBase.Context sharedContext;
    private final boolean enableIntelVp8Encoder;
    private final boolean enableH264HighProfile;

    private boolean forceSWCodec  = false;

    private List<String> forceSWCodecs = new ArrayList<>();

    public CustomVideoEncoderFactory(EglBase.Context sharedContext,
                                     boolean enableIntelVp8Encoder,
                                     boolean enableH264HighProfile) {
        this.sharedContext = sharedContext;
        this.enableIntelVp8Encoder = enableIntelVp8Encoder;
        this.enableH264HighProfile = enableH264HighProfile;
        this.simulcastVideoEncoderFactoryWrapper = new SimulcastVideoEncoderFactoryWrapper(sharedContext, enableIntelVp8Encoder, enableH264HighProfile);
    }

    public void setForceSWCodec(boolean forceSWCodec) {
        this.forceSWCodec = forceSWCodec;
    }

    public void setForceSWCodecList(List<String> forceSWCodecs) {
        this.forceSWCodecs = forceSWCodecs;
    }

    /**
     * Hollow fork: whether a VP8 track of this size and rate is encoded in hardware.
     *
     * <p>The codec judged is the one libwebrtc's own factory takes (its order, hardware test and
     * color formats), never a second list of ours that could name another. Its predicate is asked
     * last, so the codec it sees and allows is the pick; the encoder made here opens no codec.
     * Below Android 10 the platform does not say what is hardware, so the answer is no.
     */
    public boolean hardwareVp8Encodes(int width, int height, int fps) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q
                || forceSWCodec || forceSWCodecs.contains("VP8")) {
            return false;
        }
        final MediaCodecInfo[] taken = new MediaCodecInfo[1];
        final VideoEncoder encoder = new HardwareVideoEncoderFactory(
                sharedContext, enableIntelVp8Encoder, enableH264HighProfile, codec -> {
                    taken[0] = codec;
                    return true;
                }).createEncoder(new VideoCodecInfo(
                        "VP8", Collections.emptyMap(), Collections.emptyList()));
        if (encoder == null || taken[0] == null) {
            return false;
        }
        final MediaCodecInfo.VideoCapabilities video = taken[0]
                .getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_VP8).getVideoCapabilities();
        return video != null && video.areSizeAndRateSupported(width, height, fps);
    }

    @Nullable
    @Override
    public VideoEncoder createEncoder(VideoCodecInfo videoCodecInfo) {
        if(forceSWCodec) {
            return softwareVideoEncoderFactory.createEncoder(videoCodecInfo);
        }

        if(!forceSWCodecs.isEmpty()) {
            if(forceSWCodecs.contains(videoCodecInfo.name)) {
                return softwareVideoEncoderFactory.createEncoder(videoCodecInfo);
            }
        }

        return simulcastVideoEncoderFactoryWrapper.createEncoder(videoCodecInfo);
    }

    @Override
    public VideoCodecInfo[] getSupportedCodecs() {
        if(forceSWCodec && forceSWCodecs.isEmpty()) {
            return softwareVideoEncoderFactory.getSupportedCodecs();
        }
        return simulcastVideoEncoderFactoryWrapper.getSupportedCodecs();
    }
}
