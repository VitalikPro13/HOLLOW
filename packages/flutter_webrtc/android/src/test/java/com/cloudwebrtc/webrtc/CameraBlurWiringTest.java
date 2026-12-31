package com.cloudwebrtc.webrtc;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import android.content.Context;

import com.cloudwebrtc.webrtc.utils.ConstraintsMap;
import com.cloudwebrtc.webrtc.video.CameraFilter;
import com.cloudwebrtc.webrtc.video.LocalVideoTrack;

import io.flutter.plugin.common.MethodChannel;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.Collections;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;

import org.junit.Before;
import org.junit.Test;
import org.webrtc.CapturerObserver;
import org.webrtc.JavaI420Buffer;
import org.webrtc.SurfaceTextureHelper;
import org.webrtc.VideoCapturer;
import org.webrtc.VideoFrame;

/**
 * Which filter a track id reaches (#31): the camera's, whatever track Dart names. The JVM has
 * no hollow_core, so every filter here is a missing one: on = held, off = clear.
 */
public class CameraBlurWiringTest {
  private static final class Answer implements MethodChannel.Result {
    Object value;
    String code;
    String message;

    @Override
    public void success(Object value) {
      this.value = value;
    }

    @Override
    public void error(String code, String message, Object details) {
      this.code = code;
      this.message = message;
    }

    @Override
    public void notImplemented() {}
  }

  private static final class FakeCapturer implements VideoCapturer {
    final AtomicInteger stops = new AtomicInteger();
    Runnable onStop = () -> {};

    @Override public void initialize(SurfaceTextureHelper h, Context c, CapturerObserver o) {}
    @Override public void startCapture(int width, int height, int fps) {}
    @Override public void changeCaptureFormat(int width, int height, int fps) {}
    @Override public void dispose() {}
    @Override public boolean isScreencast() { return false; }

    @Override
    public void stopCapture() {
      onStop.run();
      stops.incrementAndGet();
    }
  }

  private final GetUserMediaImpl media = new GetUserMediaImpl(null, null);
  private final CameraFilter filter = new CameraFilter();
  private final FakeCapturer capturer = new FakeCapturer();
  private final LocalVideoTrack source = new LocalVideoTrack(null, filter);
  private final AtomicInteger left = new AtomicInteger();

  @Before
  public void aCameraWithTwoTracks() {
    GetUserMediaImpl.VideoCapturerInfoEx primary = new GetUserMediaImpl.VideoCapturerInfoEx();
    primary.capturer = capturer;
    primary.cameraName = "front";
    primary.filter = filter;
    GetUserMediaImpl.VideoCapturerInfoEx second = new GetUserMediaImpl.VideoCapturerInfoEx();
    second.cameraName = "front";
    second.primaryTrackId = "first";
    GetUserMediaImpl.VideoCapturerInfoEx share = new GetUserMediaImpl.VideoCapturerInfoEx();
    share.isScreenCapture = true;
    media.mVideoCapturers.put("first", primary);
    media.mVideoCapturers.put("second", second);
    media.mVideoCapturers.put("share", share);
    source.setSink(frame -> left.incrementAndGet());
  }

  private boolean leaves() {
    ByteBuffer plane = ByteBuffer.allocateDirect(64);
    VideoFrame frame =
        new VideoFrame(JavaI420Buffer.wrap(8, 8, plane, 8, plane, 8, plane, 8, null), 0, 1);
    int before = left.get();
    source.onFrameCaptured(frame);
    frame.release();
    return left.get() > before;
  }

  private Answer set(String track, boolean on) {
    Answer answer = new Answer();
    media.setCameraBlur(track, on, answer);
    return answer;
  }

  private static void assertUnavailable(Answer answer) {
    assertEquals("blur_unavailable", answer.code);
    assertTrue(answer.message.contains("blur_unavailable"));
    assertNull(answer.value);
  }

  @Test
  public void everyTrackOfACameraReachesItsOneFilter() {
    assertSame(filter, media.cameraFilter("first"));
    assertSame(filter, media.cameraFilter("second"));
    assertTrue(leaves());
    assertUnavailable(set("second", true));
    assertFalse("a missing filter holds everything", leaves());
    assertEquals(Collections.singletonMap("on", false), set("second", false).value);
    assertTrue(leaves());
  }

  @Test
  public void theFilterOutlivesTheFirstTrack() {
    set("first", true);
    media.removeVideoCapturer("first");
    assertEquals(0, capturer.stops.get());
    assertSame(filter, media.cameraFilter("second"));
    assertNull(media.cameraFilter("first"));
    assertFalse("still held", leaves());
    set("second", false);
    assertTrue(leaves());
    boolean[] leftWhileStopping = {true};
    capturer.onStop = () -> leftWhileStopping[0] = leaves();
    media.removeVideoCapturer("second");
    assertEquals(1, capturer.stops.get());
    assertFalse("closed before the capture stops", leftWhileStopping[0]);
    assertFalse(leaves());
  }

  @Test
  public void aTrackThatIsNoCameraIsAnError() {
    for (String track : new String[] {"share", "nobody", null}) {
      assertUnavailable(set(track, true));
      assertUnavailable(set(track, false));
      Answer stats = new Answer();
      media.cameraBlurStats(track, stats);
      assertUnavailable(stats);
    }
    Answer stats = new Answer();
    media.cameraBlurStats("second", stats);
    assertEquals(0, ((Map<?, ?>) stats.value).get("level"));
    assertEquals(-1L, ((Map<?, ?>) stats.value).get("msSinceSent"));
  }

  @Test
  public void anythingButAClearOffIsAWishForBlur() {
    assertNull(GetUserMediaImpl.blurWish(null));
    Map<String, Object> video = new HashMap<>();
    assertNull(GetUserMediaImpl.blurWish(new ConstraintsMap(video)));
    video.put("backgroundBlur", false);
    assertEquals(false, GetUserMediaImpl.blurWish(new ConstraintsMap(video)));
    for (Object wish : new Object[] {true, null, "false", 0, new HashMap<String, Object>()}) {
      video.put("backgroundBlur", wish);
      assertEquals(true, GetUserMediaImpl.blurWish(new ConstraintsMap(video)));
    }
  }

  @Test
  public void aRefusedWishDoesNotTouchTheCameraThatRuns() throws Exception {
    GetUserMediaImpl.prepareFilter(filter, null);
    GetUserMediaImpl.prepareFilter(filter, false);
    assertTrue(leaves());
    try {
      GetUserMediaImpl.prepareFilter(filter, true);
      fail("no filter, no camera");
    } catch (GetUserMediaImpl.BlurUnavailable expected) {
      assertTrue("the first track's picture goes on", leaves());
    }
  }

  @Test
  public void aSecondWishNeverTurnsBlurOff() throws Exception {
    set("first", true);
    GetUserMediaImpl.prepareFilter(filter, false);
    assertTrue(filter.isOn());
    assertFalse(leaves());
  }

  /** getUserVideo needs libwebrtc's natives, so its order is read, not run. */
  @Test
  public void theGateStandsBeforeTheCameraStarts() throws Exception {
    String source = new String(Files.readAllBytes(Paths.get(
        "src/main/java/com/cloudwebrtc/webrtc/GetUserMediaImpl.java")), StandardCharsets.UTF_8);
    int camera = source.indexOf("private ConstraintsMap getUserVideo(");
    int after = source.indexOf("private void growCapture(");
    int last = camera;
    for (String step : new String[] {
        "prepareFilter(existing.filter, blurWish);", "buildSharedVideoTrack(",
        "prepareFilter(filter, blurWish);", "createVideoCapturer(",
        "new LocalVideoTrack(track, filter)", "videoSource.setVideoProcessor(localVideoTrack);",
        "videoCapturer.startCapture("}) {
      int at = source.indexOf(step, last);
      assertTrue(step, at > last && at < after);
      last = at;
    }
    int share = source.lastIndexOf("getDisplayMediaInner(");
    String inner = source.substring(share, source.indexOf("private void getUserMedia(", share));
    assertTrue(inner.contains("new LocalVideoTrack(displayTrack)"));
    assertFalse("a screen share never gets a filter", inner.contains("CameraFilter"));
  }
}
