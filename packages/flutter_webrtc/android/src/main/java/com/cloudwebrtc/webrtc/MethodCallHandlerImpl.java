package com.cloudwebrtc.webrtc;

import static com.cloudwebrtc.webrtc.utils.MediaConstraintsUtils.parseMediaConstraints;

import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.SurfaceTexture;
import android.hardware.Camera;
import android.hardware.Camera.CameraInfo;
import android.media.AudioManager;
import android.media.MediaRecorder;
import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.util.LongSparseArray;
import android.view.Surface;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.annotation.RequiresApi;

import com.cloudwebrtc.webrtc.audio.AudioDeviceKind;
import com.cloudwebrtc.webrtc.audio.AudioProcessingController;
import com.cloudwebrtc.webrtc.audio.AudioSwitchManager;
import com.cloudwebrtc.webrtc.audio.CallAudioHolders;
import com.cloudwebrtc.webrtc.audio.AudioUtils;
import com.cloudwebrtc.webrtc.audio.LocalAudioTrack;
import com.cloudwebrtc.webrtc.audio.PlaybackSamplesReadyCallbackAdapter;
import com.cloudwebrtc.webrtc.audio.RecordSamplesReadyCallbackAdapter;
import com.cloudwebrtc.webrtc.record.AudioChannel;
import com.cloudwebrtc.webrtc.record.FrameCapturer;
import com.cloudwebrtc.webrtc.utils.AnyThreadResult;
import com.cloudwebrtc.webrtc.utils.Callback;
import com.cloudwebrtc.webrtc.utils.ConstraintsArray;
import com.cloudwebrtc.webrtc.utils.ConstraintsMap;
import com.cloudwebrtc.webrtc.utils.EglUtils;
import com.cloudwebrtc.webrtc.utils.ObjectType;
import com.cloudwebrtc.webrtc.utils.PermissionUtils;
import com.cloudwebrtc.webrtc.utils.Utils;
import com.cloudwebrtc.webrtc.video.VideoCapturerInfo;
import com.cloudwebrtc.webrtc.video.camera.CameraUtils;
import com.cloudwebrtc.webrtc.video.camera.Point;
import com.cloudwebrtc.webrtc.video.LocalVideoTrack;
import com.twilio.audioswitch.AudioDevice;

import org.webrtc.AudioTrack;
import org.webrtc.CryptoOptions;
import org.webrtc.DtmfSender;
import org.webrtc.EglBase;
import org.webrtc.IceCandidate;
import org.webrtc.Logging;
import org.webrtc.Logging.Severity;
import org.webrtc.Loggable;
import org.webrtc.MediaConstraints;
import org.webrtc.MediaConstraints.KeyValuePair;
import org.webrtc.MediaStream;
import org.webrtc.MediaStreamTrack;
import org.webrtc.PeerConnection;
import org.webrtc.PeerConnection.BundlePolicy;
import org.webrtc.PeerConnection.CandidateNetworkPolicy;
import org.webrtc.PeerConnection.ContinualGatheringPolicy;
import org.webrtc.PeerConnection.IceServer;
import org.webrtc.PeerConnection.IceServer.Builder;
import org.webrtc.PeerConnection.IceTransportsType;
import org.webrtc.PeerConnection.KeyType;
import org.webrtc.PeerConnection.RTCConfiguration;
import org.webrtc.PeerConnection.RtcpMuxPolicy;
import org.webrtc.PeerConnection.SdpSemantics;
import org.webrtc.PeerConnection.TcpCandidatePolicy;
import org.webrtc.PeerConnectionFactory;
import org.webrtc.PeerConnectionFactory.InitializationOptions;
import org.webrtc.PeerConnectionFactory.Options;
import org.webrtc.RtpCapabilities;
import org.webrtc.RtpSender;
import org.webrtc.SdpObserver;
import org.webrtc.SessionDescription;
import org.webrtc.SessionDescription.Type;
import org.webrtc.VideoTrack;
import org.webrtc.audio.AudioDeviceModule;
import org.webrtc.audio.JavaAudioDeviceModule;
import org.webrtc.video.CustomVideoDecoderFactory;
import org.webrtc.video.CustomVideoEncoderFactory;

import java.io.File;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Map.Entry;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

import io.flutter.plugin.common.BinaryMessenger;
import io.flutter.plugin.common.EventChannel;
import io.flutter.plugin.common.MethodCall;
import io.flutter.plugin.common.MethodChannel.MethodCallHandler;
import io.flutter.plugin.common.MethodChannel.Result;
import io.flutter.view.TextureRegistry;
import io.flutter.view.TextureRegistry.SurfaceTextureEntry;

public class MethodCallHandlerImpl implements MethodCallHandler, StateProvider {
  static public final String TAG = "FlutterWebRTCPlugin";

  private final Map<String, PeerConnectionObserver> mPeerConnectionObservers = new HashMap<>();
  private final BinaryMessenger messenger;
  private final Context context;
  private final TextureRegistry textures;
  private PeerConnectionFactory mFactory;
  private final Map<String, MediaStream> localStreams = new HashMap<>();
  private final Map<String, LocalTrack> localTracks = new HashMap<>();
  private final Set<String> appCallAudioKeys = new HashSet<>();
  private final LongSparseArray<FlutterRTCVideoRenderer> renders = new LongSparseArray<>();

  public RecordSamplesReadyCallbackAdapter recordSamplesReadyCallbackAdapter;

  public PlaybackSamplesReadyCallbackAdapter playbackSamplesReadyCallbackAdapter;

  /**
   * The implementation of {@code getUserMedia} extracted into a separate file in order to reduce
   * complexity and to (somewhat) separate concerns.
   */
  private GetUserMediaImpl getUserMediaImpl;

  private CameraUtils cameraUtils;

  private JavaAudioDeviceModule audioDeviceModule;

  // JavaAudioDeviceModule has no mute getter, so mirror the last value set
  // via the "setMicrophoneMuted" method call.
  private boolean microphoneMuted = false;

  private FlutterRTCFrameCryptor frameCryptor;

  private FlutterDataPacketCryptor dataPacketCryptor;

  private Activity activity;

  private CustomVideoEncoderFactory videoEncoderFactory;

  private CustomVideoDecoderFactory videoDecoderFactory;

  public AudioProcessingController audioProcessingController;

  // Hollow fork: post-APM voice chain glue, driven by setVoiceChain.
  // Registered on the capture-post-processing chain.
  private com.cloudwebrtc.webrtc.audio.CaptureGainProcessor captureGainProcessor;

  // Hollow fork: native PCM player for received screen-share audio, driven by
  // startScreenAudioPlayer / writeScreenAudioPcm / stopScreenAudioPlayer.
  // Plays on the MEDIA stream, outside the call's voice-comm audio path.
  private com.cloudwebrtc.webrtc.audio.ScreenAudioPlayer screenAudioPlayer;

  // Hollow fork: PCM EventChannel for SENT screen-share audio (system-audio
  // AudioPlaybackCapture -> Dart -> Rust Opus encode -> 0x03 data channel).
  // Same channel name + payload contract as the macOS SCK send path.
  private EventChannel screenShareAudioChannel;
  private EventChannel.EventSink screenShareAudioSink;
  // WARP (WebRTC Abridged Roundtrip Protocol, draft-uberti-tsvwg-warp) is opted
  // into through the `enableWARP` initialize() option. The part of it that
  // libwebrtc implements is `WebRTC-IceHandshakeDtls`, the DTLS handshake
  // piggybacked on the ICE STUN binding exchange. Field trials are process-global
  // and are read when a peer connection builds its transports, so they are passed
  // to PeerConnectionFactory.initialize() before any peer connection exists.
  private static final String FIELD_TRIAL_ICE_HANDSHAKE_DTLS =
          "WebRTC-IceHandshakeDtls/Enabled/";

  // `WebRTC-ForcePlayoutDelay` renders every frame as soon as it is decoded instead
  // of holding it back for the jitter buffer target delay. Opted into through the
  // `zeroPlayoutDelay` initialize() option, and read at the same moment as the
  // trial above.
  private static final String FIELD_TRIAL_FORCE_PLAYOUT_DELAY =
          "WebRTC-ForcePlayoutDelay/min_ms:0,max_ms:0/";

  // FlexFEC (flexfec-03) for video senders, opted into through the
  // `enableFlexFec` initialize() option. Receiving FlexFEC needs no trial.
  private static final String FIELD_TRIAL_FLEXFEC =
          "WebRTC-FlexFEC-03/Enabled/WebRTC-FlexFEC-03-Advertised/Enabled/";

  private static boolean warpEnabled = false;

  public static class LogSink implements Loggable {
    @Override
    public void onLogMessage(String message, Severity sev, String tag) {
      ConstraintsMap params = new ConstraintsMap();
      params.putString("event", "onLogData");
      params.putString("data", message);
      FlutterWebRTCPlugin.sharedSingleton.sendEvent(params.toMap());
    }
  }

  ExecutorService executor = Executors.newSingleThreadExecutor();
  Handler mainHandler = new Handler(Looper.getMainLooper());

  // Hollow fork: serial executor for AUDIO track enable/volume ops.
  // MediaStreamTrack.setEnabled is a SYNCHRONOUS hop onto WebRTC's
  // signaling thread, and for the local mic it is anything but cheap: this
  // build's LiveKit core releases the microphone while all audio tracks
  // are disabled (that's why the OS mic indicator turns off on mute), so
  // every mute/unmute is a full audio-HAL stream teardown/open — ~0.5 s,
  // multi-second when toggles queue. With Flutter's merged UI/platform
  // thread that froze the whole UI (Pixel mute freeze 2026-07-18: main
  // thread parked in Java_org_webrtc_MediaStreamTrack_nativeSetEnabled for
  // 2+ s, trace_40..42). Running the ops here keeps their order, keeps the
  // audible behavior identical, and never blocks a frame.
  ExecutorService audioTrackOpExecutor = Executors.newSingleThreadExecutor();

  // [SENTINEL] enqueue->run latency watchdog for audioTrackOpExecutor: the
  // executor keeps a congested signaling thread from freezing the UI, but an
  // op waiting >500 ms is still an anomaly worth ONE line per episode (the
  // latch re-arms once ops run promptly again). KEEP IN SYNC with the darwin
  // HollowAudioTrackOpQueue port.
  private final java.util.concurrent.atomic.AtomicBoolean audioOpCongested =
      new java.util.concurrent.atomic.AtomicBoolean(false);

  private void runAudioTrackOp(final String opName, final Runnable op) {
    final long enqueuedAt = android.os.SystemClock.elapsedRealtime();
    audioTrackOpExecutor.execute(() -> {
      final long waitMs = android.os.SystemClock.elapsedRealtime() - enqueuedAt;
      if (waitMs > 500) {
        if (audioOpCongested.compareAndSet(false, true)) {
          Log.w(TAG, "[SENTINEL] audioTrackOp " + opName + " enqueue->run "
              + waitMs + "ms (signaling thread congested)");
        }
      } else if (waitMs < 100) {
        audioOpCongested.set(false);
      }
      op.run();
    });
  }

  public static LogSink logSink = new LogSink();

  MethodCallHandlerImpl(Context context, BinaryMessenger messenger, TextureRegistry textureRegistry) {
    this.context = context;
    this.textures = textureRegistry;
    this.messenger = messenger;
    // Hollow fork: register eagerly (Dart subscribes BEFORE invoking
    // startScreenShareAudioCapture — a lazily-registered channel would eat
    // that first onListen and no PCM would ever flow).
    ensureScreenShareAudioEventChannel();
  }

  // Hollow fork: register the send-side screen-audio PCM EventChannel once.
  // Lazy (first startScreenShareAudioCapture call): Dart subscribes right
  // after the start method returns, so onListen always finds the handler.
  private void ensureScreenShareAudioEventChannel() {
    if (screenShareAudioChannel != null) return;
    screenShareAudioChannel = new EventChannel(messenger, "FlutterWebRTC/ScreenShareAudio");
    screenShareAudioChannel.setStreamHandler(new EventChannel.StreamHandler() {
      @Override
      public void onListen(Object arguments, EventChannel.EventSink events) {
        screenShareAudioSink = events;
      }

      @Override
      public void onCancel(Object arguments) {
        screenShareAudioSink = null;
      }
    });
  }

  static private void resultError(String method, String error, Result result) {
    String errorMsg = method + "(): " + error;
    result.error(method, errorMsg, null);
    Log.d(TAG, errorMsg);
  }

  /**
   * Hollow fork (#154): gives back every call-audio hold this engine took, so an engine that goes
   * away (an FCM wake's) never ends another engine's call and never leaves its own holds behind.
   */
  void releaseCallAudio() {
    AudioSwitchManager manager = AudioSwitchManager.instance;
    if (manager == null) return;
    synchronized (localTracks) {
      for (String trackId : localTracks.keySet()) {
        manager.release(CallAudioHolders.mic(trackId));
      }
    }
    for (String id : mPeerConnectionObservers.keySet()) {
      manager.release(CallAudioHolders.peerConnection(id));
    }
  }

  void dispose() {
    releaseCallAudio();
    for (int i = 0; i < renders.size(); i++) {
      FlutterRTCVideoRenderer renderer = renders.valueAt(i);
      if (renderer != null) {
        try {
          renderer.Dispose();
        } catch (Exception e) {
          Log.w(TAG, "dispose(): error disposing renderer", e);
        }
      }
    }
    renders.clear();
    for (final MediaStream mediaStream : localStreams.values()) {
      try {
        streamDispose(mediaStream);
      } catch (Exception e) {
        Log.w(TAG, "dispose(): error in streamDispose", e);
      }
      try {
        mediaStream.audioTracks.clear();
        mediaStream.videoTracks.clear();
        mediaStream.preservedVideoTracks.clear();
        mediaStream.dispose();
      } catch (Exception e) {
        Log.w(TAG, "dispose(): error disposing media stream", e);
      }
    }
    localStreams.clear();
    synchronized (localTracks) {
      for (final LocalTrack track : localTracks.values()) {
        try {
          track.dispose();
        } catch (Exception e) {
          Log.w(TAG, "dispose(): error disposing local track", e);
        }
      }
      localTracks.clear();
    }
    for (final PeerConnectionObserver connection : mPeerConnectionObservers.values()) {
      try {
        peerConnectionDispose(connection);
      } catch (Exception e) {
        Log.w(TAG, "dispose(): error disposing peer connection", e);
      }
    }
    mPeerConnectionObservers.clear();
    releaseAppCallAudioKeys();
  }

  // The keys Dart holds for its calls and voice rooms, given back with the engine.
  private void releaseAppCallAudioKeys() {
    AudioSwitchManager manager = AudioSwitchManager.instance;
    if (manager == null) return;
    for (String key : appCallAudioKeys) {
      manager.release(CallAudioHolders.app(key));
    }
    appCallAudioKeys.clear();
  }
  private void initialize(boolean bypassVoiceProcessing, boolean androidUseHardwareAudioProcessing, int networkIgnoreMask, boolean forceSWCodec, List<String> forceSWCodecList,
  @Nullable ConstraintsMap androidAudioConfiguration, Severity logSeverity, @Nullable Integer audioSampleRate, @Nullable Integer audioOutputSampleRate, boolean enableWARP, boolean zeroPlayoutDelay, boolean enableFlexFec) {
    if (mFactory != null) {
      return;
    }

    warpEnabled = enableWARP;

    InitializationOptions.Builder initializationOptionsBuilder =
            InitializationOptions.builder(context)
                    .setEnableInternalTracer(true)
                    .setInjectableLogger(logSink, logSeverity);

    String fieldTrials = "";
    if (enableWARP) {
      fieldTrials += FIELD_TRIAL_ICE_HANDSHAKE_DTLS;
    }
    if (zeroPlayoutDelay) {
      fieldTrials += FIELD_TRIAL_FORCE_PLAYOUT_DELAY;
    }
    if (enableFlexFec) {
      fieldTrials += FIELD_TRIAL_FLEXFEC;
    }
    if (!fieldTrials.isEmpty()) {
      initializationOptionsBuilder.setFieldTrials(fieldTrials);
      Log.d(TAG, "enabled field trials: " + fieldTrials);
    }

    PeerConnectionFactory.initialize(initializationOptionsBuilder.createInitializationOptions());

    getUserMediaImpl = new GetUserMediaImpl(this, context);

    cameraUtils = new CameraUtils(getUserMediaImpl, activity);

    frameCryptor = new FlutterRTCFrameCryptor(this);

    dataPacketCryptor = new FlutterDataPacketCryptor(frameCryptor);

    AudioAttributes audioAttributes = null;
    if (androidAudioConfiguration != null) {
      Integer usageType = AudioUtils.getAudioAttributesUsageTypeForString(
              androidAudioConfiguration.getString("androidAudioAttributesUsageType"));
      Integer contentType = AudioUtils.getAudioAttributesContentTypeFromString(
              androidAudioConfiguration.getString("androidAudioAttributesContentType"));

      // Warn if one is provided without the other.
      if (usageType == null ^ contentType == null) {
          Log.w(TAG, "usageType and contentType must both be provided!");
      }

      if (usageType != null && contentType != null) {
          audioAttributes = new AudioAttributes.Builder()
                  .setUsage(usageType)
                  .setContentType(contentType)
                  .build();
      }
    }
    JavaAudioDeviceModule.Builder audioDeviceModuleBuilder = JavaAudioDeviceModule.builder(context);

    recordSamplesReadyCallbackAdapter = new RecordSamplesReadyCallbackAdapter();
    playbackSamplesReadyCallbackAdapter = new PlaybackSamplesReadyCallbackAdapter();

    if(bypassVoiceProcessing) {
      audioDeviceModuleBuilder.setUseHardwareAcousticEchoCanceler(false)
                        .setUseHardwareNoiseSuppressor(false)
                        .setUseStereoInput(true)
                        .setUseStereoOutput(true)
                        .setAudioSource(MediaRecorder.AudioSource.MIC);
    } else {
      boolean useHardwareAudioProcessing = androidUseHardwareAudioProcessing && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q;
      boolean useLowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O;
      audioDeviceModuleBuilder.setUseHardwareAcousticEchoCanceler(useHardwareAudioProcessing)
                        .setUseLowLatency(useLowLatency)
                        .setUseHardwareNoiseSuppressor(useHardwareAudioProcessing);
    }

    // Configure audio sample rates if specified
    // This allows high-quality audio playback instead of defaulting to WebRtcAudioManager's queried rate
    if (audioSampleRate != null) {
      Log.i(TAG, "Setting audio sample rate (both input and output) to: " + audioSampleRate + " Hz");
      audioDeviceModuleBuilder.setSampleRate(audioSampleRate);
    }

    // audioOutputSampleRate takes precedence over audioSampleRate for output
    if (audioOutputSampleRate != null) {
      Log.i(TAG, "Setting audio output sample rate to: " + audioOutputSampleRate + " Hz");
      audioDeviceModuleBuilder.setOutputSampleRate(audioOutputSampleRate);
    } else if (bypassVoiceProcessing && audioSampleRate == null && audioOutputSampleRate == null) {
      // When bypassVoiceProcessing is enabled, use the device's native optimal sample rate
      // This prevents the default behavior which may use a low sample rate based on audio mode
      AudioManager audioManager = (AudioManager) context.getSystemService(Context.AUDIO_SERVICE);
      if (audioManager != null) {
        String nativeSampleRateStr = audioManager.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE);
        int nativeSampleRate = 48000; // fallback default
        if (nativeSampleRateStr != null) {
          try {
            nativeSampleRate = Integer.parseInt(nativeSampleRateStr);
          } catch (NumberFormatException e) {
            Log.w(TAG, "Failed to parse native sample rate, using default: " + e.getMessage());
          }
        }
        Log.i(TAG, "bypassVoiceProcessing enabled with no explicit sample rate - using device's native optimal rate: " + nativeSampleRate + " Hz");
        audioDeviceModuleBuilder.setOutputSampleRate(nativeSampleRate);
      } else {
        Log.w(TAG, "AudioManager not available, defaulting to 48000 Hz output");
        audioDeviceModuleBuilder.setOutputSampleRate(48000);
      }
    }

    audioDeviceModuleBuilder.setSamplesReadyCallback(recordSamplesReadyCallbackAdapter);
    audioDeviceModuleBuilder.setPlaybackSamplesReadyCallback(playbackSamplesReadyCallbackAdapter);

    recordSamplesReadyCallbackAdapter.addCallback(getUserMediaImpl.inputSamplesInterceptor);

    recordSamplesReadyCallbackAdapter.addCallback(new JavaAudioDeviceModule.SamplesReadyCallback() {
      @Override
      public void onWebRtcAudioRecordSamplesReady(JavaAudioDeviceModule.AudioSamples audioSamples) {
        List<LocalTrack> tracksCopy;
        synchronized (localTracks) {
          tracksCopy = new ArrayList<>(localTracks.values());
        }
        for(LocalTrack track : tracksCopy) {
          if (track instanceof LocalAudioTrack) {
            ((LocalAudioTrack) track).onWebRtcAudioRecordSamplesReady(audioSamples);
          }
        }
      }
    });

    if (audioAttributes != null) {
      audioDeviceModuleBuilder.setAudioAttributes(audioAttributes);
    }

    audioDeviceModule = audioDeviceModuleBuilder.createAudioDeviceModule();

    if(!bypassVoiceProcessing) {
       if(JavaAudioDeviceModule.isBuiltInNoiseSuppressorSupported()) {
         audioDeviceModule.setNoiseSuppressorEnabled(true);
       }
    }


    getUserMediaImpl.audioDeviceModule = (JavaAudioDeviceModule) audioDeviceModule;

    final Options options = new Options();
    options.networkIgnoreMask = networkIgnoreMask;

    final PeerConnectionFactory.Builder factoryBuilder = PeerConnectionFactory.builder()
            .setOptions(options);

    // Initialize EGL contexts required for HW acceleration.
    EglBase.Context eglContext = EglUtils.getRootEglBaseContext();

    videoEncoderFactory = new CustomVideoEncoderFactory(eglContext, true, true);
    videoDecoderFactory = new CustomVideoDecoderFactory(eglContext);

    factoryBuilder
            .setVideoEncoderFactory(videoEncoderFactory)
            .setVideoDecoderFactory(videoDecoderFactory);

    videoDecoderFactory.setForceSWCodec(forceSWCodec);
    videoDecoderFactory.setForceSWCodecList(forceSWCodecList);
    videoEncoderFactory.setForceSWCodec(forceSWCodec);
    videoEncoderFactory.setForceSWCodecList(forceSWCodecList);

    audioProcessingController = new AudioProcessingController();

    factoryBuilder.setAudioProcessingFactory(audioProcessingController.externalAudioProcessingFactory);

    // Hollow fork: install the post-APM voice chain glue (hollow_core's Rust
    // chain). Process-global: covers DM calls and voice channels alike.
    // Driven via setVoiceChain.
    captureGainProcessor = new com.cloudwebrtc.webrtc.audio.CaptureGainProcessor();
    audioProcessingController.capturePostProcessing.addProcessor(captureGainProcessor);

    mFactory = factoryBuilder
            .setAudioDeviceModule(audioDeviceModule)
            .createPeerConnectionFactory();

  }

  @Override
  public void onMethodCall(MethodCall call, @NonNull Result notSafeResult) {

    final AnyThreadResult result = new AnyThreadResult(notSafeResult);
    switch (call.method) {
      case "initialize": {
        int networkIgnoreMask = Options.ADAPTER_TYPE_UNKNOWN;
        Map<String, Object> options = call.argument("options");
        ConstraintsMap constraintsMap = new ConstraintsMap(options);
        if (constraintsMap.hasKey("networkIgnoreMask")
                && constraintsMap.getType("networkIgnoreMask") == ObjectType.Array) {
          final ConstraintsArray ignoredAdapters = constraintsMap.getArray("networkIgnoreMask");
          if (ignoredAdapters != null) {
            for (Object adapter : ignoredAdapters.toArrayList()) {
              switch (adapter.toString()) {
                case "adapterTypeEthernet":
                  networkIgnoreMask += Options.ADAPTER_TYPE_ETHERNET;
                  break;
                case "adapterTypeWifi":
                  networkIgnoreMask += Options.ADAPTER_TYPE_WIFI;
                  break;
                case "adapterTypeCellular":
                  networkIgnoreMask += Options.ADAPTER_TYPE_CELLULAR;
                  break;
                case "adapterTypeVpn":
                  networkIgnoreMask += Options.ADAPTER_TYPE_VPN;
                  break;
                case "adapterTypeLoopback":
                  networkIgnoreMask += Options.ADAPTER_TYPE_LOOPBACK;
                  break;
                case "adapterTypeAny":
                  networkIgnoreMask += Options.ADAPTER_TYPE_ANY;
                  break;
              }
            }

          }
        }
        boolean forceSWCodec = false;
        if (constraintsMap.hasKey("forceSWCodec")
                && constraintsMap.getType("forceSWCodec") == ObjectType.Boolean) {
          final boolean v = constraintsMap.getBoolean("forceSWCodec");
          forceSWCodec = v;
        }
        List<String> forceSWCodecList = new ArrayList<>();
        if(constraintsMap.hasKey("forceSWCodecList")
                && constraintsMap.getType("forceSWCodecList") == ObjectType.Array) {
          final List<Object> array = constraintsMap.getListArray("forceSWCodecList");
          for(Object v : array) {
            forceSWCodecList.add(v.toString());
          }
        } else {
          // disable HW Codec for VP9 by default.
          forceSWCodecList.add("VP9");
        }

        ConstraintsMap androidAudioConfiguration = null;
        if (constraintsMap.hasKey("androidAudioConfiguration")
                && constraintsMap.getType("androidAudioConfiguration") == ObjectType.Map) {
            androidAudioConfiguration = constraintsMap.getMap("androidAudioConfiguration");
        }
        boolean enableBypassVoiceProcessing = false;
        if(options.get("bypassVoiceProcessing") != null) {
          enableBypassVoiceProcessing = (boolean)options.get("bypassVoiceProcessing");
        }

        // Defaults to true, matching the previous behaviour. Set to false to leave the
        // platform hardware AEC/NS off so the WebRTC software APM handles echo/noise
        // instead. Useful on devices whose built-in AEC is unreliable (#1433).
        boolean androidUseHardwareAudioProcessing = true;
        if(options.get("androidUseHardwareAudioProcessing") != null) {
          androidUseHardwareAudioProcessing = (boolean)options.get("androidUseHardwareAudioProcessing");
        }

        Severity logSeverity = Severity.LS_NONE;
        if (constraintsMap.hasKey("logSeverity")
                && constraintsMap.getType("logSeverity") == ObjectType.String) {
          String logSeverityStr = constraintsMap.getString("logSeverity");
          logSeverity = str2LogSeverity(logSeverityStr);
        }

        Integer audioSampleRate = null;
        if (constraintsMap.hasKey("audioSampleRate")
                && constraintsMap.getType("audioSampleRate") == ObjectType.Number) {
          audioSampleRate = constraintsMap.getInt("audioSampleRate");
        }

        Integer audioOutputSampleRate = null;
        if (constraintsMap.hasKey("audioOutputSampleRate")
                && constraintsMap.getType("audioOutputSampleRate") == ObjectType.Number) {
          audioOutputSampleRate = constraintsMap.getInt("audioOutputSampleRate");
        }

        // WARP (draft-uberti-tsvwg-warp): shortens the connection setup by running
        // the DTLS handshake inside the ICE STUN binding exchange. Has to be known
        // here, the field trial is read before any peer connection is built.
        boolean enableWARP = false;
        if (constraintsMap.hasKey("enableWARP")
                && constraintsMap.getType("enableWARP") == ObjectType.Boolean) {
          enableWARP = constraintsMap.getBoolean("enableWARP");
        }

        // Render frames as soon as they are decoded, trading jitter buffer smoothing
        // for latency. Same timing constraint as WARP: it is a field trial.
        boolean zeroPlayoutDelay = false;
        if (constraintsMap.hasKey("zeroPlayoutDelay")
                && constraintsMap.getType("zeroPlayoutDelay") == ObjectType.Boolean) {
          zeroPlayoutDelay = constraintsMap.getBoolean("zeroPlayoutDelay");
        }

        // Let video senders negotiate FlexFEC. A field trial as well.
        boolean enableFlexFec = false;
        if (constraintsMap.hasKey("enableFlexFec")
                && constraintsMap.getType("enableFlexFec") == ObjectType.Boolean) {
          enableFlexFec = constraintsMap.getBoolean("enableFlexFec");
        }

        initialize(enableBypassVoiceProcessing, androidUseHardwareAudioProcessing, networkIgnoreMask, forceSWCodec, forceSWCodecList, androidAudioConfiguration, logSeverity, audioSampleRate, audioOutputSampleRate, enableWARP, zeroPlayoutDelay, enableFlexFec);
        result.success(null);
        break;
      }
      case "createPeerConnection": {
        Map<String, Object> constraints = call.argument("constraints");
        Map<String, Object> configuration = call.argument("configuration");
        String peerConnectionId = peerConnectionInit(new ConstraintsMap(configuration),
                new ConstraintsMap((constraints)));
        ConstraintsMap res = new ConstraintsMap();
        res.putString("peerConnectionId", peerConnectionId);
        result.success(res.toMap());
        break;
      }
      case "getUserMedia": {
        Map<String, Object> constraints = call.argument("constraints");
        ConstraintsMap constraintsMap = new ConstraintsMap(constraints);
        getUserMedia(constraintsMap, result);
        break;
      }
      case "createLocalMediaStream":
        createLocalMediaStream(result);
        break;
      case "getSources":
        getSources(result);
        break;
      case "createOffer": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> constraints = call.argument("constraints");
        peerConnectionCreateOffer(peerConnectionId, new ConstraintsMap(constraints), result);
        break;
      }
      case "createAnswer": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> constraints = call.argument("constraints");
        peerConnectionCreateAnswer(peerConnectionId, new ConstraintsMap(constraints), result);
        break;
      }
      case "mediaStreamGetTracks": {
        String streamId = call.argument("streamId");
        MediaStream stream = getStreamForId(streamId, "");
        Map<String, Object> resultMap = new HashMap<>();
        List<Object> audioTracks = new ArrayList<>();
        List<Object> videoTracks = new ArrayList<>();
        for (AudioTrack track : stream.audioTracks) {
          synchronized (localTracks) {
            localTracks.put(track.id(), new LocalAudioTrack(track));
          }
          Map<String, Object> trackMap = new HashMap<>();
          trackMap.put("enabled", track.enabled());
          trackMap.put("id", track.id());
          trackMap.put("kind", track.kind());
          trackMap.put("label", track.id());
          trackMap.put("readyState", "live");
          trackMap.put("remote", false);
          audioTracks.add(trackMap);
        }
        for (VideoTrack track : stream.videoTracks) {
          synchronized (localTracks) {
            localTracks.put(track.id(), new LocalVideoTrack(track));
          }
          Map<String, Object> trackMap = new HashMap<>();
          trackMap.put("enabled", track.enabled());
          trackMap.put("id", track.id());
          trackMap.put("kind", track.kind());
          trackMap.put("label", track.id());
          trackMap.put("readyState", "live");
          trackMap.put("remote", false);
          videoTracks.add(trackMap);
        }
        resultMap.put("audioTracks", audioTracks);
        resultMap.put("videoTracks", videoTracks);
        result.success(resultMap);
        break;
      }
      case "addStream": {
        String streamId = call.argument("streamId");
        String peerConnectionId = call.argument("peerConnectionId");
        peerConnectionAddStream(streamId, peerConnectionId, result);
        break;
      }
      case "removeStream": {
        String streamId = call.argument("streamId");
        String peerConnectionId = call.argument("peerConnectionId");
        peerConnectionRemoveStream(streamId, peerConnectionId, result);
        break;
      }
      case "setLocalDescription": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> description = call.argument("description");
        peerConnectionSetLocalDescription(new ConstraintsMap(description), peerConnectionId,
                result);
        break;
      }
      case "setRemoteDescription": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> description = call.argument("description");
        peerConnectionSetRemoteDescription(new ConstraintsMap(description), peerConnectionId,
                result);
        break;
      }
      case "sendDtmf": {
        String peerConnectionId = call.argument("peerConnectionId");
        String tone = call.argument("tone");
        int duration = call.argument("duration");
        int gap = call.argument("gap");
        PeerConnection peerConnection = getPeerConnection(peerConnectionId);
        if (peerConnection != null) {
          RtpSender audioSender = null;
          for (RtpSender sender : peerConnection.getSenders()) {

            if (sender != null && sender.track() != null && sender.track().kind().equals("audio")) {
              audioSender = sender;
            }
          }
          if (audioSender != null) {
            DtmfSender dtmfSender = audioSender.dtmf();
            dtmfSender.insertDtmf(tone, duration, gap);
          }
          result.success("success");
        } else {
          resultError("dtmf", "peerConnection is null", result);
        }
        break;
      }
      case "addCandidate": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> candidate = call.argument("candidate");
        peerConnectionAddICECandidate(new ConstraintsMap(candidate), peerConnectionId, result);
        break;
      }
      case "getStats": {
        String peerConnectionId = call.argument("peerConnectionId");
        String trackId = call.argument("trackId");
        peerConnectionGetStats(trackId, peerConnectionId, result);
        break;
      }
      case "createDataChannel": {
        String peerConnectionId = call.argument("peerConnectionId");
        String label = call.argument("label");
        Map<String, Object> dataChannelDict = call.argument("dataChannelDict");
        createDataChannel(peerConnectionId, label, new ConstraintsMap(dataChannelDict), result);
        break;
      }
      case "dataChannelGetBufferedAmount": {
        String peerConnectionId = call.argument("peerConnectionId");
        String dataChannelId = call.argument("dataChannelId");
        dataChannelGetBufferedAmount(peerConnectionId, dataChannelId, result);
        break;
      }
      case "dataChannelSend": {
        String peerConnectionId = call.argument("peerConnectionId");
        String dataChannelId = call.argument("dataChannelId");
        String type = call.argument("type");
        Boolean isBinary = type.equals("binary");
        ByteBuffer byteBuffer;
        if (isBinary) {
          byteBuffer = ByteBuffer.wrap(call.argument("data"));
        } else {
            String data = call.argument("data");
            byteBuffer = ByteBuffer.wrap(data.getBytes(StandardCharsets.UTF_8));
        }
        dataChannelSend(peerConnectionId, dataChannelId, byteBuffer, isBinary);
        result.success(null);
        break;
      }
      case "dataChannelClose": {
        String peerConnectionId = call.argument("peerConnectionId");
        String dataChannelId = call.argument("dataChannelId");
        dataChannelClose(peerConnectionId, dataChannelId);
        result.success(null);
        break;
      }
      case "streamDispose": {
        String streamId = call.argument("streamId");
        streamDispose(streamId);
        result.success(null);
        break;
      }
      case "mediaStreamTrackSetEnable": {
        String trackId = call.argument("trackId");
        Boolean enabled = call.argument("enabled");
        String peerConnectionId = call.argument("peerConnectionId");
        mediaStreamTrackSetEnabled(trackId, enabled, peerConnectionId);
        result.success(null);
        break;
      }
      case "mediaStreamAddTrack": {
        String streamId = call.argument("streamId");
        String trackId = call.argument("trackId");
        mediaStreamAddTrack(streamId, trackId, result);
        for (int i = 0; i < renders.size(); i++) {
          FlutterRTCVideoRenderer renderer = renders.valueAt(i);
          if (renderer.checkMediaStream(streamId, "local")) {
            synchronized (localTracks) {
              LocalTrack track = localTracks.get(trackId);
              if(track != null && track.kind().equals("video")) {
                renderer.setVideoTrack((VideoTrack) track.track);
              }
            }
          }
        }
        break;
      }
      case "mediaStreamRemoveTrack": {
        String streamId = call.argument("streamId");
        String trackId = call.argument("trackId");
        mediaStreamRemoveTrack(streamId, trackId, result);
        removeStreamForRendererById(streamId);
        break;
      }
      case "holdCallAudioKey": {
        // Hollow fork (#154): Dart holds call audio for a call or voice room from
        // its start to its end, across media rebuilds that drop every track.
        String key = call.argument("key");
        if (key != null) {
          appCallAudioKeys.add(key);
          AudioSwitchManager.instance.hold(CallAudioHolders.app(key));
        }
        result.success(null);
        break;
      }
      case "releaseCallAudioKey": {
        String key = call.argument("key");
        if (key != null && appCallAudioKeys.remove(key)) {
          AudioSwitchManager.instance.release(CallAudioHolders.app(key));
        }
        result.success(null);
        break;
      }
      case "trackDispose": {
        String trackId = call.argument("trackId");
        trackDispose(trackId);
        result.success(null);
        break;
      }
      case "restartIce": {
        String peerConnectionId = call.argument("peerConnectionId");
        restartIce(peerConnectionId);
        result.success(null);
        break;
      }
      case "peerConnectionClose": {
        String peerConnectionId = call.argument("peerConnectionId");
        peerConnectionClose(peerConnectionId);
        result.success(null);
        break;
      }
      case "peerConnectionDispose": {
        String peerConnectionId = call.argument("peerConnectionId");
        peerConnectionDispose(peerConnectionId);
        result.success(null);
        break;
      }
      case "createVideoRenderer": {
        TextureRegistry.SurfaceProducer producer = textures.createSurfaceProducer();
        FlutterRTCVideoRenderer render = new FlutterRTCVideoRenderer(producer);
        renders.put(producer.id(), render);

        EventChannel eventChannel =
                new EventChannel(
                        messenger,
                        "FlutterWebRTC/Texture" + producer.id());

        eventChannel.setStreamHandler(render);
        render.setEventChannel(eventChannel);
        render.setId((int) producer.id());

        ConstraintsMap params = new ConstraintsMap();
        params.putInt("textureId", (int) producer.id());
        result.success(params.toMap());
        break;
      }
      case "videoRendererDispose": {
        int textureId = call.argument("textureId");
        FlutterRTCVideoRenderer render = renders.get(textureId);
        if (render == null) {
          resultError("videoRendererDispose", "render [" + textureId + "] not found !", result);
          return;
        }
        render.Dispose();
        renders.delete(textureId);
        result.success(null);
        break;
      }
      case "videoRendererSetSrcObject": {
        int textureId = call.argument("textureId");
        String streamId = call.argument("streamId");
        String ownerTag = call.argument("ownerTag");
        String trackId = call.argument("trackId");
        FlutterRTCVideoRenderer render = renders.get(textureId);
        if (render == null) {
          resultError("videoRendererSetSrcObject", "render [" + textureId + "] not found !", result);
          return;
        }
        MediaStream stream = null;
        if (ownerTag.equals("local")) {
          stream = localStreams.get(streamId);
        } else {
          stream = getStreamForId(streamId, ownerTag);
        }
        if (trackId != null && !trackId.equals("0")){
          MediaStreamTrack track = getTrackForId(trackId, ownerTag);
          if (track instanceof VideoTrack) {
            render.setTrack((VideoTrack) track, streamId, ownerTag);
          } else {
            render.setStream(stream, trackId, ownerTag);
          }
        } else {
          render.setStream(stream, ownerTag);
        }
        result.success(null);
        break;
      }
      case "mediaStreamTrackHasTorch": {
        String trackId = call.argument("trackId");
        cameraUtils.hasTorch(trackId, result);
        break;
      }
      case "mediaStreamTrackSetTorch": {
        String trackId = call.argument("trackId");
        boolean torch = call.argument("torch");
        cameraUtils.setTorch(trackId, torch, result);
        break;
      }
      case "mediaStreamTrackSetZoom": {
        String trackId = call.argument("trackId");
        double zoomLevel = call.argument("zoomLevel");
        cameraUtils.setZoom(trackId, zoomLevel, result);
        break;
      }
      case "mediaStreamTrackSetFocusMode": {
        cameraUtils.setFocusMode(call, result);
        break;
      }
      case "mediaStreamTrackSetFocusPoint":{
        Map<String, Object> focusPoint = call.argument("focusPoint");
        Boolean reset = (Boolean)focusPoint.get("reset");
        Double x = null;
        Double y = null;
        if (reset == null || !reset) {
          x =  (Double)focusPoint.get("x");
          y =  (Double)focusPoint.get("y");
        }
        cameraUtils.setFocusPoint(call, new Point(x, y), result);
        break;
      }
      case "mediaStreamTrackSetExposureMode": {
        cameraUtils.setExposureMode(call, result);
        break;
      }
      case "mediaStreamTrackSetExposurePoint": {
        Map<String, Object> exposurePoint = call.argument("exposurePoint");
        Boolean reset = (Boolean)exposurePoint.get("reset");
        Double x = null;
        Double y = null;
        if (reset == null || !reset) {
          x =  (Double)exposurePoint.get("x");
          y =  (Double)exposurePoint.get("y");
        }
        cameraUtils.setExposurePoint(call, new Point(x, y), result);
        break;
      }
      case "cameraBlurSet": {
        // Hollow fork (#31): anything but a clear "off" keeps the room private.
        Object on = call.argument("on");
        getUserMediaImpl.setCameraBlur(call.argument("trackId"), !Boolean.FALSE.equals(on), result);
        break;
      }
      case "cameraBlurStats":
        getUserMediaImpl.cameraBlurStats(call.argument("trackId"), result);
        break;
      case "mediaStreamTrackSwitchCamera": {
        String trackId = call.argument("trackId");
        getUserMediaImpl.switchCamera(trackId, result);
        break;
      }
      case "setVolume": {
        Number volume = call.argument("volume");
        if (volume == null || volume.doubleValue() < 0) {
          resultError("setVolume", "no valid volume", result);
          break;
        }
        if (receiverSetVolume(call.argument("peerConnectionId"),
            call.argument("receiverId"), call.argument("trackId"),
            volume.doubleValue())) {
          result.success(null);
        } else {
          resultError("setVolume", "receiver not found", result);
        }
        break;
      }
      case "silenceReceivers": {
        // Hollow fork: volume 0 on whole audio sections, landed before the
        // answer (see PeerConnectionObserver.silenceReceivers).
        String peerConnectionId = call.argument("peerConnectionId");
        List<String> mids = call.argument("mids");
        PeerConnectionObserver pco =
            peerConnectionId == null ? null : mPeerConnectionObservers.get(peerConnectionId);
        if (pco == null || mids == null) {
          resultError("silenceReceivers", "audio section not found", result);
          break;
        }
        // Behind every volume still queued, else a raise asked for earlier
        // lands after the silence; then back here, where the lookup is safe.
        runAudioTrackOp("silenceReceivers", () ->
            new Handler(Looper.getMainLooper()).post(() -> {
              if (pco.silenceReceivers(mids)) {
                result.success(null);
              } else {
                resultError("silenceReceivers", "audio section not found", result);
              }
            }));
        break;
      }
      case "setVoiceChain": {
        // Hollow fork: the whole voice chain's settings (one versioned JSON)
        // for the capture post-processor; sent at every capture start and on
        // every change. Answers false when Rust could not parse it.
        String json = call.argument("json");
        if (json == null || json.isEmpty()) {
          resultError("setVoiceChain", "No json provided", result);
          break;
        }
        boolean ok = false;
        if (captureGainProcessor != null) {
          ok = captureGainProcessor.setVoiceChain(json);
        }
        result.success(ok);
        break;
      }
      case "setInputGate": {
        // Hollow fork (#160): the manual input threshold in the capture
        // processor. Off leaves the audio untouched.
        Boolean enabled = call.argument("enabled");
        Number thresholdDb = call.argument("thresholdDb");
        if (enabled != null && captureGainProcessor != null) {
          captureGainProcessor.setInputGate(
              enabled, thresholdDb != null ? thresholdDb.floatValue() : -50.0f);
        }
        result.success(null);
        break;
      }
      case "setCaptureMuted": {
        // Hollow fork: mic mute state for the capture processor: the chain's
        // leveler must not adapt to non-call audio while muted.
        Boolean muted = call.argument("muted");
        if (muted != null && captureGainProcessor != null) {
          captureGainProcessor.setMuted(muted);
        }
        result.success(null);
        break;
      }
      case "setCaptureServoHold": {
        // Hollow fork: share audio active (sending or playing): the chain's
        // adaptation holds so continuous music bleed can't re-calibrate it.
        Boolean hold = call.argument("hold");
        if (hold != null && captureGainProcessor != null) {
          captureGainProcessor.setServoHold(hold);
        }
        result.success(null);
        break;
      }
      case "getCaptureLevel": {
        // Hollow fork: live mic readouts (speaking indicator, threshold bar,
        // delay meter) and the voice chain's state and stats.
        if (captureGainProcessor != null) {
          result.success(captureGainProcessor.captureLevel());
        } else {
          result.success(new java.util.HashMap<String, Object>());
        }
        break;
      }
      case "startScreenAudioPlayer": {
        // Hollow fork: media-path PCM player for received screen-share audio.
        if (screenAudioPlayer == null) {
          screenAudioPlayer = new com.cloudwebrtc.webrtc.audio.ScreenAudioPlayer(context);
        }
        screenAudioPlayer.start();
        // Match the current speaker route so the media track isn't stolen by
        // the legacy speakerphone override (mutes it on the speaker route).
        repinScreenAudioToRoute();
        result.success(null);
        break;
      }
      case "writeScreenAudioPcm": {
        byte[] pcm = call.argument("pcm");
        if (pcm != null && screenAudioPlayer != null) {
          screenAudioPlayer.write(pcm);
        }
        result.success(null);
        break;
      }
      case "stopScreenAudioPlayer": {
        if (screenAudioPlayer != null) {
          screenAudioPlayer.stop();
          screenAudioPlayer = null;
        }
        result.success(null);
        break;
      }
      case "startScreenShareAudioCapture": {
        // Hollow fork: tap other apps' playback during the active screen share
        // (AudioPlaybackCapture, API 29+). PCM chunks stream to Dart over the
        // FlutterWebRTC/ScreenShareAudio EventChannel; Dart encodes in Rust.
        boolean ok = getUserMediaImpl.startScreenShareAudioCapture(chunk ->
            mainHandler.post(() -> {
              EventChannel.EventSink sink = screenShareAudioSink;
              if (sink != null) sink.success(chunk);
            }));
        result.success(ok);
        break;
      }
      case "stopScreenShareAudioCapture": {
        getUserMediaImpl.stopScreenShareAudioCapture();
        result.success(null);
        break;
      }
      case "selectAudioOutput": {
        String deviceId = call.argument("deviceId");
        AudioSwitchManager.instance.selectAudioOutput(AudioDeviceKind.fromTypeName(deviceId));
        repinScreenAudioToRoute();
        result.success(null);
        break;
      }
      case "hollowSelectedAudioOutput": {
        // Hollow fork: which output the call is actually on right now, for the
        // mobile route picker's checkmark. getSources() only lists what EXISTS.
        result.success(AudioSwitchManager.instance.selectedAudioOutputTypeName());
        break;
      }
      case "clearAndroidCommunicationDevice": {
        AudioSwitchManager.instance.clearCommunicationDevice();
        result.success(null);
        break;
      }
      case "setMicrophoneMute":
        boolean mute = call.argument("mute");
        AudioSwitchManager.instance.setMicrophoneMute(mute);
        result.success(null);
        break;
      case "selectAudioInput":
        if (Build.VERSION.SDK_INT > Build.VERSION_CODES.LOLLIPOP_MR1) {
          String deviceId = call.argument("deviceId");
          getUserMediaImpl.setPreferredInputDevice(deviceId);
          result.success(null);
        } else {
          result.notImplemented();
        }
        break;
      case "setAndroidAudioConfiguration": {
        Map<String, Object> configuration = call.argument("configuration");
        AudioSwitchManager.instance.setAudioConfiguration(configuration);
        result.success(null);
        break;
      }
      case "enableSpeakerphone":
        boolean enable = call.argument("enable");
        AudioSwitchManager.instance.enableSpeakerphone(enable);
        repinScreenAudioToRoute();
        result.success(null);
        break;
      case "enableSpeakerphoneButPreferBluetooth":
        AudioSwitchManager.instance.enableSpeakerButPreferBluetooth();
        repinScreenAudioToRoute();
        result.success(null);
        break;
      case "requestCapturePermission": {
        Boolean fullScreenOnlyArg = call.argument("fullScreenOnly");
        boolean fullScreenOnly = fullScreenOnlyArg != null && fullScreenOnlyArg;
        getUserMediaImpl.requestCapturePermission(result, fullScreenOnly);
        break;
      }
      case "getDisplayMedia": {
        Map<String, Object> constraints = call.argument("constraints");
        ConstraintsMap constraintsMap = new ConstraintsMap(constraints);
        getDisplayMedia(constraintsMap, result);
        break;
      }
      case "startRecordToFile":
        //This method can a lot of different exceptions
        //so we should notify plugin user about them
        try {
          String path = call.argument("path");
          VideoTrack videoTrack = null;
          String videoTrackId = call.argument("videoTrackId");
          String peerConnectionId = call.argument("peerConnectionId");
          if (videoTrackId != null) {
            MediaStreamTrack track = getTrackForId(videoTrackId, peerConnectionId);
            if (track instanceof VideoTrack) {
              videoTrack = (VideoTrack) track;
            }
          }
          AudioChannel audioChannel = null;
          if (call.hasArgument("audioChannel")
                  && call.argument("audioChannel") != null) {
            audioChannel = AudioChannel.values()[(Integer) call.argument("audioChannel")];
          }
          Integer recorderId = call.argument("recorderId");
          if (videoTrack != null || audioChannel != null) {
            getUserMediaImpl.startRecordingToFile(path, recorderId, videoTrack, audioChannel);
            result.success(null);
          } else {
            resultError("startRecordToFile", "No tracks", result);
          }
        } catch (Exception e) {
          resultError("startRecordToFile", e.getMessage(), result);
        }
        break;
      case "stopRecordToFile":
        Integer recorderId = call.argument("recorderId");
        String albumName = call.argument("albumName");
        getUserMediaImpl.stopRecording(recorderId, albumName, () -> result.success(null));
        break;
      case "captureFrame": {
        String path = call.argument("path");
        String videoTrackId = call.argument("trackId");
        String peerConnectionId = call.argument("peerConnectionId");
        if (videoTrackId != null) {
          MediaStreamTrack track = getTrackForId(videoTrackId, peerConnectionId);
          if (track instanceof VideoTrack) {
            new FrameCapturer((VideoTrack) track, new File(path), result);
          } else {
            resultError("captureFrame", "It's not video track", result);
          }
        } else {
          resultError("captureFrame", "Track is null", result);
        }
        break;
      }
      case "getLocalDescription": {
        String peerConnectionId = call.argument("peerConnectionId");
        PeerConnection peerConnection = getPeerConnection(peerConnectionId);
        if (peerConnection != null) {
          SessionDescription sdp = peerConnection.getLocalDescription();
          ConstraintsMap params = new ConstraintsMap();
          params.putString("sdp", sdp.description);
          params.putString("type", sdp.type.canonicalForm());
          result.success(params.toMap());
        } else {
          resultError("getLocalDescription", "peerConnection is null", result);
        }
        break;
      }
      case "getRemoteDescription": {
        String peerConnectionId = call.argument("peerConnectionId");
        PeerConnection peerConnection = getPeerConnection(peerConnectionId);
        if (peerConnection != null) {
          SessionDescription sdp = peerConnection.getRemoteDescription();
          if (null == sdp) {
            result.success(null);
          } else {
            ConstraintsMap params = new ConstraintsMap();
            params.putString("sdp", sdp.description);
            params.putString("type", sdp.type.canonicalForm());
            result.success(params.toMap());
          }
        } else {
          resultError("getRemoteDescription", "peerConnection is null", result);
        }
        break;
      }
      case "setConfiguration": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> configuration = call.argument("configuration");
        PeerConnection peerConnection = getPeerConnection(peerConnectionId);
        if (peerConnection != null) {
          peerConnectionSetConfiguration(new ConstraintsMap(configuration), peerConnection);
          result.success(null);
        } else {
          resultError("setConfiguration", "peerConnection is null", result);
        }
        break;
      }
      case "addTrack": {
        String peerConnectionId = call.argument("peerConnectionId");
        String trackId = call.argument("trackId");
        List<String> streamIds = call.argument("streamIds");
        addTrack(peerConnectionId, trackId, streamIds, result);
        break;
      }
      case "removeTrack": {
        String peerConnectionId = call.argument("peerConnectionId");
        String senderId = call.argument("senderId");

        removeTrack(peerConnectionId, senderId, result);
        break;
      }
      case "addTransceiver": {
        String peerConnectionId = call.argument("peerConnectionId");
        Map<String, Object> transceiverInit = call.argument("transceiverInit");
        if (call.hasArgument("trackId")) {
          String trackId = call.argument("trackId");
          addTransceiver(peerConnectionId, trackId, transceiverInit, result);
        } else if (call.hasArgument("mediaType")) {
          String mediaType = call.argument("mediaType");
          addTransceiverOfType(peerConnectionId, mediaType, transceiverInit, result);
        } else {
          resultError("addTransceiver", "Incomplete parameters", result);
        }
        break;
      }
      case "rtpTransceiverSetDirection": {
        String peerConnectionId = call.argument("peerConnectionId");
        String direction = call.argument("direction");
        String transceiverId = call.argument("transceiverId");
        rtpTransceiverSetDirection(peerConnectionId, direction, transceiverId, result);
        break;
      }
      case "rtpTransceiverGetDirection": {
        String peerConnectionId = call.argument("peerConnectionId");
        String transceiverId = call.argument("transceiverId");
        rtpTransceiverGetDirection(peerConnectionId, transceiverId, result);
        break;
      }
      case "rtpTransceiverGetCurrentDirection": {
        String peerConnectionId = call.argument("peerConnectionId");
        String transceiverId = call.argument("transceiverId");
        rtpTransceiverGetCurrentDirection(peerConnectionId, transceiverId, result);
        break;
      }
      case "rtpTransceiverStop": {
        String peerConnectionId = call.argument("peerConnectionId");
        String transceiverId = call.argument("transceiverId");
        rtpTransceiverStop(peerConnectionId, transceiverId, result);
        break;
      }
      case "rtpSenderSetParameters": {
        String peerConnectionId = call.argument("peerConnectionId");
        String rtpSenderId = call.argument("rtpSenderId");
        Map<String, Object> parameters = call.argument("parameters");
        rtpSenderSetParameters(peerConnectionId, rtpSenderId, parameters, result);
        break;
      }
      case "rtpSenderSetFecProtection": {
        String peerConnectionId = call.argument("peerConnectionId");
        String rtpSenderId = call.argument("rtpSenderId");
        Map<String, Object> fecProtection = call.argument("fecProtection");
        PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
        if (pco == null || pco.getPeerConnection() == null) {
          resultError("rtpSenderSetFecProtection", "peerConnection is null", result);
        } else {
          pco.rtpSenderSetFecProtection(rtpSenderId, fecProtection, result);
        }
        break;
      }
      case "rtpSenderGetFecProtection": {
        String peerConnectionId = call.argument("peerConnectionId");
        String rtpSenderId = call.argument("rtpSenderId");
        PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
        if (pco == null || pco.getPeerConnection() == null) {
          resultError("rtpSenderGetFecProtection", "peerConnection is null", result);
        } else {
          pco.rtpSenderGetFecProtection(rtpSenderId, result);
        }
        break;
      }
      case "rtpSenderReplaceTrack": {
        String peerConnectionId = call.argument("peerConnectionId");
        String rtpSenderId = call.argument("rtpSenderId");
        String trackId = call.argument("trackId");
        rtpSenderSetTrack(peerConnectionId, rtpSenderId, trackId, true, result);
        break;
      }
      case "rtpSenderSetTrack": {
        String peerConnectionId = call.argument("peerConnectionId");
        String rtpSenderId = call.argument("rtpSenderId");
        String trackId = call.argument("trackId");
        rtpSenderSetTrack(peerConnectionId, rtpSenderId, trackId, false, result);
        break;
      }
      case "rtpSenderSetStreams": {
        String peerConnectionId = call.argument("peerConnectionId");
        String rtpSenderId = call.argument("rtpSenderId");
        List<String> streamIds = call.argument("streamIds");
        rtpSenderSetStreams(peerConnectionId, rtpSenderId, streamIds, result);
        break;
      }
      case "getSenders": {
        String peerConnectionId = call.argument("peerConnectionId");
        getSenders(peerConnectionId, result);
        break;
      }
      case "getReceivers": {
        String peerConnectionId = call.argument("peerConnectionId");
        getReceivers(peerConnectionId, result);
        break;
      }
      case "getTransceivers": {
        String peerConnectionId = call.argument("peerConnectionId");
        getTransceivers(peerConnectionId, result);
        break;
      }
      case "setPreferredInputDevice": {
        if (Build.VERSION.SDK_INT > Build.VERSION_CODES.LOLLIPOP_MR1) {
          String deviceId = call.argument("deviceId");
          getUserMediaImpl.setPreferredInputDevice(deviceId);
          result.success(null);
        } else {
          result.notImplemented();
        }
        break;
      }
      case "hollowHardwareVp8Encodes": {
        result.success(videoEncoderFactory != null && videoEncoderFactory.hardwareVp8Encodes(
                call.argument("width"), call.argument("height"), call.argument("fps")));
        break;
      }
      case "getRtpSenderCapabilities": {
        String kind = call.argument("kind");
        MediaStreamTrack.MediaType mediaType = MediaStreamTrack.MediaType.MEDIA_TYPE_AUDIO;
        if (kind.equals("video")) {
          mediaType = MediaStreamTrack.MediaType.MEDIA_TYPE_VIDEO;
        }
        RtpCapabilities capabilities = mFactory.getRtpSenderCapabilities(mediaType);
        result.success(capabilitiestoMap(capabilities).toMap());
        break;
      }
      case "getRtpReceiverCapabilities": {
        String kind = call.argument("kind");
        MediaStreamTrack.MediaType mediaType = MediaStreamTrack.MediaType.MEDIA_TYPE_AUDIO;
        if (kind.equals("video")) {
          mediaType = MediaStreamTrack.MediaType.MEDIA_TYPE_VIDEO;
        }
        RtpCapabilities capabilities = mFactory.getRtpReceiverCapabilities(mediaType);
        result.success(capabilitiestoMap(capabilities).toMap());
        break;
      }
      case "setCodecPreferences": {
        String peerConnectionId = call.argument("peerConnectionId");
        List<Map<String, Object>> codecs = call.argument("codecs");
        String transceiverId = call.argument("transceiverId");
        rtpTransceiverSetCodecPreferences(peerConnectionId, transceiverId, codecs, result);
        break;
      }
      case "getSignalingState": {
        String peerConnectionId = call.argument("peerConnectionId");
        PeerConnection pc = getPeerConnection(peerConnectionId);
        if (pc == null) {
          resultError("getSignalingState", "peerConnection is null", result);
        } else {
          ConstraintsMap params = new ConstraintsMap();
          params.putString("state", Utils.signalingStateString(pc.signalingState()));
          result.success(params.toMap());
        }
        break;
      }
      case "getIceGatheringState": {
        String peerConnectionId = call.argument("peerConnectionId");
        PeerConnection pc = getPeerConnection(peerConnectionId);
        if (pc == null) {
          resultError("getIceGatheringState", "peerConnection is null", result);
        } else {
          ConstraintsMap params = new ConstraintsMap();
          params.putString("state", Utils.iceGatheringStateString(pc.iceGatheringState()));
          result.success(params.toMap());
        }
        break;
      }
      case "getIceConnectionState": {
       String peerConnectionId = call.argument("peerConnectionId");
       PeerConnection pc = getPeerConnection(peerConnectionId);
        if (pc == null) {
          resultError("getIceConnectionState", "peerConnection is null", result);
        } else {
          ConstraintsMap params = new ConstraintsMap();
          params.putString("state", Utils.iceConnectionStateString(pc.iceConnectionState()));
          result.success(params.toMap());
        }
        break;
      }
      case "getConnectionState": {
        String peerConnectionId = call.argument("peerConnectionId");
        PeerConnection pc = getPeerConnection(peerConnectionId);
        if (pc == null) {
          resultError("getConnectionState", "peerConnection is null", result);
        } else {
          ConstraintsMap params = new ConstraintsMap();
          params.putString("state", Utils.connectionStateString(pc.connectionState()));
          result.success(params.toMap());
        }
        break;
      }
      case "startLocalRecording": {
        executor.execute(() -> {
          audioDeviceModule.prewarmRecording();
          mainHandler.post(() -> {
            result.success(null);
          });
        });
        break;
      }
      case "stopLocalRecording": {
        executor.execute(() -> {
          audioDeviceModule.requestStopRecording();
          mainHandler.post(() -> {
            result.success(null);
          });
        });
        break;
      }
      case "setMicrophoneMuted": {
        Boolean muted = call.argument("muted");
        if (muted == null) {
          resultError("setMicrophoneMuted", "muted is required", result);
          break;
        }
        if (audioDeviceModule == null) {
          resultError("setMicrophoneMuted", "audioDeviceModule is null", result);
          break;
        }
        audioDeviceModule.setMicrophoneMute(muted);
        microphoneMuted = muted;
        result.success(null);
        break;
      }
      case "isMicrophoneMuted": {
        result.success(microphoneMuted);
        break;
      }
      case "setLogSeverity": {
        //now it's possible to setup logSeverity only via PeerConnectionFactory.initialize method
        //Log.d(TAG, "no implementation for 'setLogSeverity'");
        break;
      }
      default:
        if(frameCryptor.handleMethodCall(call, result)) {
          break;
        } else if(dataPacketCryptor.handleMethodCall(call, result)) {
          break;
        }
        result.notImplemented();
        break;
    }
  }

  private ConstraintsMap capabilitiestoMap(RtpCapabilities capabilities) {
    ConstraintsMap capabilitiesMap = new ConstraintsMap();
    ConstraintsArray codecArr = new ConstraintsArray();
    for(RtpCapabilities.CodecCapability codec : capabilities.codecs){
      ConstraintsMap codecMap = new ConstraintsMap();
      codecMap.putString("mimeType", codec.mimeType);
      codecMap.putInt("clockRate", codec.clockRate);
      if(codec.numChannels != null)
        codecMap.putInt("channels", codec.numChannels);
      List<String> sdpFmtpLineArr = new ArrayList<>();
      for(Map.Entry<String, String> entry : codec.parameters.entrySet()) {
        if(entry.getKey().length() > 0) {
          sdpFmtpLineArr.add(entry.getKey() + "=" + entry.getValue());
        } else {
          sdpFmtpLineArr.add(entry.getValue());
        }
      }
      if(sdpFmtpLineArr.size() > 0)
        codecMap.putString("sdpFmtpLine", String.join(";", sdpFmtpLineArr));
      codecArr.pushMap(codecMap);
    }
    ConstraintsArray headerExtensionsArr = new ConstraintsArray();
    for(RtpCapabilities.HeaderExtensionCapability headerExtension : capabilities.headerExtensions){
      ConstraintsMap headerExtensionMap = new ConstraintsMap();
      headerExtensionMap.putString("uri", headerExtension.getUri());
      headerExtensionMap.putInt("id", headerExtension.getPreferredId());
      headerExtensionMap.putBoolean("encrypted", headerExtension.getPreferredEncrypted());
      headerExtensionsArr.pushMap(headerExtensionMap);
    }
    capabilitiesMap.putArray("codecs", codecArr.toArrayList());
    capabilitiesMap.putArray("headerExtensions", headerExtensionsArr.toArrayList());
    ConstraintsArray fecMechanismsArr = new ConstraintsArray();
    capabilitiesMap.putArray("fecMechanisms", fecMechanismsArr.toArrayList());
    return capabilitiesMap;
  }

  private PeerConnection getPeerConnection(String id) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(id);
    return (pco == null) ? null : pco.getPeerConnection();
  }

  private List<IceServer> createIceServers(ConstraintsArray iceServersArray) {
    final int size = (iceServersArray == null) ? 0 : iceServersArray.size();
    List<IceServer> iceServers = new ArrayList<>(size);
    for (int i = 0; i < size; i++) {
      ConstraintsMap iceServerMap = iceServersArray.getMap(i);
      boolean hasUsernameAndCredential =
              iceServerMap.hasKey("username") && iceServerMap.hasKey("credential");
      if (iceServerMap.hasKey("url")) {
        if (hasUsernameAndCredential) {
          iceServers.add(IceServer.builder(iceServerMap.getString("url"))
                  .setUsername(iceServerMap.getString("username"))
                  .setPassword(iceServerMap.getString("credential")).createIceServer());
        } else {
          iceServers.add(
                  IceServer.builder(iceServerMap.getString("url")).createIceServer());
        }
      } else if (iceServerMap.hasKey("urls")) {
        switch (iceServerMap.getType("urls")) {
          case String:
            if (hasUsernameAndCredential) {
              iceServers.add(IceServer.builder(iceServerMap.getString("urls"))
                      .setUsername(iceServerMap.getString("username"))
                      .setPassword(iceServerMap.getString("credential")).createIceServer());
            } else {
              iceServers.add(IceServer.builder(iceServerMap.getString("urls"))
                      .createIceServer());
            }
            break;
          case Array:
            ConstraintsArray urls = iceServerMap.getArray("urls");
            List<String> urlsList = new ArrayList<>();

            for (int j = 0; j < urls.size(); j++) {
              urlsList.add(urls.getString(j));
            }

            Builder builder = IceServer.builder(urlsList);

            if (hasUsernameAndCredential) {
              builder
                      .setUsername(iceServerMap.getString("username"))
                      .setPassword(iceServerMap.getString("credential"));
            }

            iceServers.add(builder.createIceServer());

            break;
        }
      }
    }
    return iceServers;
  }

  private RTCConfiguration parseRTCConfiguration(ConstraintsMap map) {
    ConstraintsArray iceServersArray = null;
    if (map != null) {
      iceServersArray = map.getArray("iceServers");
    }
    List<IceServer> iceServers = createIceServers(iceServersArray);
    RTCConfiguration conf = new RTCConfiguration(iceServers);

    // Enable SNAP (SCTP INIT in SDP), part of WARP.
    // see https://www.ietf.org/archive/id/draft-hancke-tsvwg-snap-00.html
    if (warpEnabled) {
      conf.enableSctpSnap = true;
    }

    if (map == null) {
      return conf;
    }

    // iceTransportPolicy (public api)
    if (map.hasKey("iceTransportPolicy")
            && map.getType("iceTransportPolicy") == ObjectType.String) {
      final String v = map.getString("iceTransportPolicy");
      if (v != null) {
        switch (v) {
          case "all": // public
            conf.iceTransportsType = IceTransportsType.ALL;
            break;
          case "relay": // public
            conf.iceTransportsType = IceTransportsType.RELAY;
            break;
          case "nohost":
            conf.iceTransportsType = IceTransportsType.NOHOST;
            break;
          case "none":
            conf.iceTransportsType = IceTransportsType.NONE;
            break;
        }
      }
    }

    // bundlePolicy (public api)
    if (map.hasKey("bundlePolicy")
            && map.getType("bundlePolicy") == ObjectType.String) {
      final String v = map.getString("bundlePolicy");
      if (v != null) {
        switch (v) {
          case "balanced": // public
            conf.bundlePolicy = BundlePolicy.BALANCED;
            break;
          case "max-compat": // public
            conf.bundlePolicy = BundlePolicy.MAXCOMPAT;
            break;
          case "max-bundle": // public
            conf.bundlePolicy = BundlePolicy.MAXBUNDLE;
            break;
        }
      }
    }

    if (map.hasKey("enableSctpSnap")
            && map.getType("enableSctpSnap") == ObjectType.Boolean) {
      conf.enableSctpSnap = map.getBoolean("enableSctpSnap");
    }

    // rtcpMuxPolicy (public api)
    if (map.hasKey("rtcpMuxPolicy")
            && map.getType("rtcpMuxPolicy") == ObjectType.String) {
      final String v = map.getString("rtcpMuxPolicy");
      if (v != null) {
        switch (v) {
          case "negotiate": // public
            conf.rtcpMuxPolicy = RtcpMuxPolicy.NEGOTIATE;
            break;
          case "require": // public
            conf.rtcpMuxPolicy = RtcpMuxPolicy.REQUIRE;
            break;
        }
      }
    }

    // FIXME: peerIdentity of type DOMString (public api)
    // FIXME: certificates of type sequence<RTCCertificate> (public api)

    // iceCandidatePoolSize of type unsigned short, defaulting to 0
    if (map.hasKey("iceCandidatePoolSize")
            && map.getType("iceCandidatePoolSize") == ObjectType.Number) {
      final int v = map.getInt("iceCandidatePoolSize");
      if (v > 0) {
        conf.iceCandidatePoolSize = v;
      }
    }

    // sdpSemantics
    if (map.hasKey("sdpSemantics")
            && map.getType("sdpSemantics") == ObjectType.String) {
      final String v = map.getString("sdpSemantics");
      if (v != null) {
        switch (v) {
          case "plan-b":
            conf.sdpSemantics = SdpSemantics.PLAN_B;
            break;
          case "unified-plan":
            conf.sdpSemantics = SdpSemantics.UNIFIED_PLAN;
            break;
        }
      }
    }

    if (map.hasKey("enableDscp")
            && map.getType("enableDscp") == ObjectType.Boolean) {
      conf.enableDscp = map.getBoolean("enableDscp");
    }

    // maxIPv6Networks
    if (map.hasKey("maxIPv6Networks")
            && map.getType("maxIPv6Networks") == ObjectType.Number) {
      conf.maxIPv6Networks = map.getInt("maxIPv6Networks");
    }

    // === below is private api in webrtc ===

    // tcpCandidatePolicy (private api)
    if (map.hasKey("tcpCandidatePolicy")
            && map.getType("tcpCandidatePolicy") == ObjectType.String) {
      final String v = map.getString("tcpCandidatePolicy");
      if (v != null) {
        switch (v) {
          case "enabled":
            conf.tcpCandidatePolicy = TcpCandidatePolicy.ENABLED;
            break;
          case "disabled":
            conf.tcpCandidatePolicy = TcpCandidatePolicy.DISABLED;
            break;
        }
      }
    }

    // candidateNetworkPolicy (private api)
    if (map.hasKey("candidateNetworkPolicy")
            && map.getType("candidateNetworkPolicy") == ObjectType.String) {
      final String v = map.getString("candidateNetworkPolicy");
      if (v != null) {
        switch (v) {
          case "all":
            conf.candidateNetworkPolicy = CandidateNetworkPolicy.ALL;
            break;
          case "low_cost":
            conf.candidateNetworkPolicy = CandidateNetworkPolicy.LOW_COST;
            break;
        }
      }
    }

    // KeyType (private api)
    if (map.hasKey("keyType")
            && map.getType("keyType") == ObjectType.String) {
      final String v = map.getString("keyType");
      if (v != null) {
        switch (v) {
          case "RSA":
            conf.keyType = KeyType.RSA;
            break;
          case "ECDSA":
            conf.keyType = KeyType.ECDSA;
            break;
        }
      }
    }

    // continualGatheringPolicy (private api)
    if (map.hasKey("continualGatheringPolicy")
            && map.getType("continualGatheringPolicy") == ObjectType.String) {
      final String v = map.getString("continualGatheringPolicy");
      if (v != null) {
        switch (v) {
          case "gather_once":
            conf.continualGatheringPolicy = ContinualGatheringPolicy.GATHER_ONCE;
            break;
          case "gather_continually":
            conf.continualGatheringPolicy = ContinualGatheringPolicy.GATHER_CONTINUALLY;
            break;
        }
      }
    }

    // audioJitterBufferMaxPackets (private api)
    if (map.hasKey("audioJitterBufferMaxPackets")
            && map.getType("audioJitterBufferMaxPackets") == ObjectType.Number) {
      final int v = map.getInt("audioJitterBufferMaxPackets");
      if (v > 0) {
        conf.audioJitterBufferMaxPackets = v;
      }
    }

    // iceConnectionReceivingTimeout (private api)
    if (map.hasKey("iceConnectionReceivingTimeout")
            && map.getType("iceConnectionReceivingTimeout") == ObjectType.Number) {
      final int v = map.getInt("iceConnectionReceivingTimeout");
      conf.iceConnectionReceivingTimeout = v;
    }

    // iceBackupCandidatePairPingInterval (private api)
    if (map.hasKey("iceBackupCandidatePairPingInterval")
            && map.getType("iceBackupCandidatePairPingInterval") == ObjectType.Number) {
      final int v = map.getInt("iceBackupCandidatePairPingInterval");
      conf.iceBackupCandidatePairPingInterval = v;
    }

    // audioJitterBufferFastAccelerate (private api)
    if (map.hasKey("audioJitterBufferFastAccelerate")
            && map.getType("audioJitterBufferFastAccelerate") == ObjectType.Boolean) {
      final boolean v = map.getBoolean("audioJitterBufferFastAccelerate");
      conf.audioJitterBufferFastAccelerate = v;
    }

    // pruneTurnPorts (private api)
    if (map.hasKey("pruneTurnPorts")
            && map.getType("pruneTurnPorts") == ObjectType.Boolean) {
      final boolean v = map.getBoolean("pruneTurnPorts");
      conf.pruneTurnPorts = v;
    }

    // presumeWritableWhenFullyRelayed (private api)
    if (map.hasKey("presumeWritableWhenFullyRelayed")
            && map.getType("presumeWritableWhenFullyRelayed") == ObjectType.Boolean) {
      final boolean v = map.getBoolean("presumeWritableWhenFullyRelayed");
      conf.presumeWritableWhenFullyRelayed = v;
    }
    // cryptoOptions
    if (map.hasKey("cryptoOptions")
            && map.getType("cryptoOptions") == ObjectType.Map) {
      final ConstraintsMap cryptoOptions = map.getMap("cryptoOptions");
      conf.cryptoOptions = CryptoOptions.builder()
              .setEnableGcmCryptoSuites(cryptoOptions.hasKey("enableGcmCryptoSuites") && cryptoOptions.getBoolean("enableGcmCryptoSuites"))
              .setRequireFrameEncryption(cryptoOptions.hasKey("requireFrameEncryption") && cryptoOptions.getBoolean("requireFrameEncryption"))
              .setEnableEncryptedRtpHeaderExtensions(cryptoOptions.hasKey("enableEncryptedRtpHeaderExtensions") && cryptoOptions.getBoolean("enableEncryptedRtpHeaderExtensions"))
              .setEnableAes128Sha1_32CryptoCipher(cryptoOptions.hasKey("enableAes128Sha1_32CryptoCipher") && cryptoOptions.getBoolean("enableAes128Sha1_32CryptoCipher"))
              .createCryptoOptions();
    }
    if (map.hasKey("enableCpuOveruseDetection")
            && map.getType("enableCpuOveruseDetection") == ObjectType.Boolean) {
      final boolean v = map.getBoolean("enableCpuOveruseDetection");
      conf.enableCpuOveruseDetection = v;
    }
    return conf;
  }

  public String peerConnectionInit(ConstraintsMap configuration, ConstraintsMap constraints) {
    String peerConnectionId = getNextStreamUUID();
    RTCConfiguration conf = parseRTCConfiguration(configuration);
    PeerConnectionObserver observer = new PeerConnectionObserver(conf, this, messenger, peerConnectionId);
    PeerConnection peerConnection
            = mFactory.createPeerConnection(
            conf,
            parseMediaConstraints(constraints),
            new SafePeerConnectionObserver(observer));
    observer.setPeerConnection(peerConnection);
    mPeerConnectionObservers.put(peerConnectionId, observer);
    return peerConnectionId;
  }

  @Override
  public boolean putLocalStream(String streamId, MediaStream stream) {
    localStreams.put(streamId, stream);
    return true;
  }

  @Override
  public boolean putLocalTrack(String trackId, LocalTrack track) {
    synchronized (localTracks) {
      localTracks.put(trackId, track);
    }
    return true;
  }

  @Override
  public LocalTrack getLocalTrack(String trackId) {
    synchronized (localTracks) {
      return localTracks.get(trackId);
    }
  }

  @Override
  public void onRemoteTrackAdded(
      String peerConnectionId, String streamId, MediaStreamTrack track) {
    if (!(track instanceof VideoTrack)) {
      return;
    }
    final String trackId = track.id();
    mainHandler.post(() -> {
      // The peer connection may have been disposed meanwhile (on this
      // thread), and its tracks with it.
      if (track.isDisposed()) {
        return;
      }
      for (int i = 0; i < renders.size(); i++) {
        FlutterRTCVideoRenderer renderer = renders.valueAt(i);
        if (renderer.checkVideoTrack(trackId, peerConnectionId)) {
          renderer.setTrack((VideoTrack) track, streamId, peerConnectionId);
        }
      }
    });
  }

  public MediaStreamTrack getRemoteTrack(String trackId) {
    for (Entry<String, PeerConnectionObserver> entry : mPeerConnectionObservers.entrySet()) {
      PeerConnectionObserver pco = entry.getValue();
      MediaStreamTrack track = pco.remoteTracks.get(trackId);
      if (track == null) {
        track = pco.getTransceiversTrack(trackId);
      }
      if (track != null) {
        return track;
      }
    }
    return null;
  }

  @Override
  public String getNextStreamUUID() {
    String uuid;

    do {
      uuid = UUID.randomUUID().toString();
    } while (getStreamForId(uuid, "") != null);

    return uuid;
  }

  @Override
  public String getNextTrackUUID() {
    String uuid;

    do {
      uuid = UUID.randomUUID().toString();
    } while (getTrackForId(uuid, null) != null);

    return uuid;
  }

  @Override
  public PeerConnectionFactory getPeerConnectionFactory() {
    return mFactory;
  }

  @Nullable
  public JavaAudioDeviceModule getAudioDeviceModule() {
    return audioDeviceModule;
  }

  @Override
  public PeerConnectionObserver getPeerConnectionObserver(String peerConnectionId) {
    return mPeerConnectionObservers.get(peerConnectionId);
  }

  @Nullable
  @Override
  public Activity getActivity() {
    return activity;
  }

  // Hollow fork: re-pin the screen-audio media track to the active output route
  // whenever the call's route changes. The legacy speakerphone override
  // (audioswitch) otherwise steals the media track's speaker route, muting it.
  private void repinScreenAudioToRoute() {
    if (screenAudioPlayer == null) return;
    boolean speakerOn = false;
    try {
      // The live route by name: while Telecom owns the call (#154) audioswitch's own pick is stale.
      speakerOn = "speaker".equals(AudioSwitchManager.instance.selectedAudioOutputTypeName());
    } catch (Exception e) {
      // audioSwitch not started yet — default to non-speaker (default routing).
    }
    screenAudioPlayer.setPreferredOutput(speakerOn);
  }

  @Nullable
  @Override
  public Context getApplicationContext() {
    return context;
  }

  @Override
  public BinaryMessenger getMessenger() {
    return messenger;
  }

  MediaStream getStreamForId(String id, String peerConnectionId) {
    MediaStream stream = null;
    if (peerConnectionId.length() > 0) {
      PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
      if (pco != null) {
        stream = pco.remoteStreams.get(id);
      }
    } else {
      for (Entry<String, PeerConnectionObserver> entry : mPeerConnectionObservers
              .entrySet()) {
        PeerConnectionObserver pco = entry.getValue();
        stream = pco.remoteStreams.get(id);
        if (stream != null) {
          break;
        }
      }
    }
    if (stream == null) {
      stream = localStreams.get(id);
    }

    return stream;
  }

  public MediaStreamTrack getTrackForId(String trackId, String peerConnectionId) {
    LocalTrack localTrack;
    synchronized (localTracks) {
      localTrack = localTracks.get(trackId);
    }
    MediaStreamTrack mediaStreamTrack = null;
    if (localTrack == null) {
      for (Entry<String, PeerConnectionObserver> entry : mPeerConnectionObservers.entrySet()) {
        if (peerConnectionId != null && entry.getKey().compareTo(peerConnectionId) != 0)
          continue;

        PeerConnectionObserver pco = entry.getValue();
        mediaStreamTrack = pco.remoteTracks.get(trackId);

        if (mediaStreamTrack == null) {
          mediaStreamTrack = pco.getTransceiversTrack(trackId);
        }

        if (mediaStreamTrack != null) {
          break;
        }
      }
    } else {
      mediaStreamTrack = localTrack.track;
    }

    return mediaStreamTrack;
  }


  public void getUserMedia(ConstraintsMap constraints, Result result) {
    String streamId = getNextStreamUUID();
    MediaStream mediaStream = mFactory.createLocalMediaStream(streamId);

    if (mediaStream == null) {
      // XXX The following does not follow the getUserMedia() algorithm
      // specified by
      // https://www.w3.org/TR/mediacapture-streams/#dom-mediadevices-getusermedia
      // with respect to distinguishing the various causes of failure.
      resultError("getUserMediaFailed", "Failed to create new media stream", result);
      return;
    }

    getUserMediaImpl.getUserMedia(constraints, result, mediaStream);
  }

  public void getDisplayMedia(ConstraintsMap constraints, Result result) {
    String streamId = getNextStreamUUID();
    MediaStream mediaStream = mFactory.createLocalMediaStream(streamId);

    if (mediaStream == null) {
      // XXX The following does not follow the getUserMedia() algorithm
      // specified by
      // https://www.w3.org/TR/mediacapture-streams/#dom-mediadevices-getusermedia
      // with respect to distinguishing the various causes of failure.
      resultError("getDisplayMedia", "Failed to create new media stream", result);
      return;
    }

    getUserMediaImpl.getDisplayMedia(constraints, result, mediaStream);
  }

  public void getSources(Result result) {
    ConstraintsArray array = new ConstraintsArray();
    String[] names = new String[Camera.getNumberOfCameras()];

    for (int i = 0; i < Camera.getNumberOfCameras(); ++i) {
      ConstraintsMap info = getCameraInfo(i);
      if (info != null) {
        array.pushMap(info);
      }
    }

    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) {
      ConstraintsMap audio = new ConstraintsMap();
      audio.putString("label", "Audio");
      audio.putString("deviceId", "audio-1");
      audio.putString("kind", "audioinput");
      audio.putString("groupId", "microphone");
      array.pushMap(audio);
    } else {
      android.media.AudioManager audioManager = ((android.media.AudioManager) context
              .getSystemService(Context.AUDIO_SERVICE));
      final AudioDeviceInfo[] devices = audioManager.getDevices(android.media.AudioManager.GET_DEVICES_INPUTS);
      for (int i = 0; i < devices.length; i++) {
        AudioDeviceInfo device = devices[i];
        if (device.getType() == AudioDeviceInfo.TYPE_BUILTIN_MIC || device.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
                device.getType() == AudioDeviceInfo.TYPE_WIRED_HEADSET) {
          ConstraintsMap audio = new ConstraintsMap();
          audio.putString("label", AudioUtils.getAudioDeviceLabel(device));
          audio.putString("deviceId", AudioUtils.getAudioDeviceId(device));
          audio.putString("groupId", AudioUtils.getAudioGroupId(device));
          audio.putString("kind", "audioinput");
          array.pushMap(audio);
        }
      }
    }

    List<? extends AudioDevice> audioOutputs = AudioSwitchManager.instance.availableAudioDevices();

    for (AudioDevice audioOutput : audioOutputs) {
      ConstraintsMap audioOutputMap = new ConstraintsMap();
      audioOutputMap.putString("label", audioOutput.getName());
      audioOutputMap.putString("deviceId", AudioDeviceKind.fromAudioDevice(audioOutput).typeName);
      audioOutputMap.putString("groupId", AudioDeviceKind.fromAudioDevice(audioOutput).typeName);
      audioOutputMap.putString("kind", "audiooutput");
      array.pushMap(audioOutputMap);
    }

    ConstraintsMap map = new ConstraintsMap();
    map.putArray("sources", array.toArrayList());

    result.success(map.toMap());
  }

  private void createLocalMediaStream(Result result) {
    String streamId = getNextStreamUUID();
    MediaStream mediaStream = mFactory.createLocalMediaStream(streamId);
    localStreams.put(streamId, mediaStream);

    if (mediaStream == null) {
      resultError("createLocalMediaStream", "Failed to create new media stream", result);
      return;
    }
    Map<String, Object> resultMap = new HashMap<>();
    resultMap.put("streamId", mediaStream.getId());
    result.success(resultMap);
  }

  public void trackDispose(final String trackId) {
    LocalTrack track;
    synchronized (localTracks) {
      track = localTracks.get(trackId);
    }
    if (track == null) {
      Log.d(TAG, "trackDispose() track is null");
      return;
    }
    removeTrackForRendererById(trackId);
    if (track instanceof LocalVideoTrack) {
      track.setEnabled(false);
      getUserMediaImpl.removeVideoCapturer(trackId);
    } else {
      // Audio: setEnabled(false) is a synchronous signaling-thread hop and
      // at hangup it carries the mic-release HAL teardown — the same stall
      // class as mute (see audioTrackOpExecutor), so it runs off the
      // platform thread. The lambda holds the wrapper; if streamDispose
      // freed the native track before this op ran, nothing is left to
      // disable.
      final LocalTrack audioTrack = track;
      runAudioTrackOp("disposeDisable", () -> {
        try {
          audioTrack.setEnabled(false);
        } catch (IllegalStateException e) {
          Log.d(TAG, "trackDispose(): track already disposed, skipping");
        }
      });
    }
    synchronized (localTracks) {
      localTracks.remove(trackId);
    }
    AudioSwitchManager.instance.release(CallAudioHolders.mic(trackId));
  }

  public void mediaStreamTrackSetEnabled(final String id, final boolean enabled, String peerConnectionId) {
    MediaStreamTrack track = getTrackForId(id, peerConnectionId);

    if (track == null) {
      Log.d(TAG, "mediaStreamTrackSetEnabled() track is null");
      return;
    }
    if (track instanceof AudioTrack) {
      // Off the UI thread — see audioTrackOpExecutor. The enabled() check
      // also moves: it is a blocking proxy hop of its own, and it must see
      // the state AFTER any queued toggle, not before.
      final boolean isLocal;
      synchronized (localTracks) {
        isLocal = localTracks.containsKey(id);
      }
      runAudioTrackOp("setEnabled", () -> {
        if (isLocal) {
          // Teardown guard: trackDispose removes the id from localTracks
          // before the native dispose happens (in streamDispose, next
          // channel message), so a toggle queued for a dying track bails
          // here instead of racing the native free.
          synchronized (localTracks) {
            if (!localTracks.containsKey(id)) {
              return;
            }
          }
        }
        try {
          if (track.enabled() != enabled) {
            track.setEnabled(enabled);
          }
        } catch (IllegalStateException e) {
          // Track disposed while this op was queued (call ended mid-toggle).
          Log.d(TAG, "mediaStreamTrackSetEnabled() track disposed: " + id);
        }
      });
      return;
    }
    if (track.enabled() == enabled) {
      return;
    }
    track.setEnabled(enabled);
  }

  /** Sets the volume of the named connection's received audio, by receiver
   *  id (or track id without one). A track id is whatever the sending peer
   *  wrote, so the lookup never leaves that connection and never reaches a
   *  local track (HOL-SEC-190). False when nothing matched. */
  boolean receiverSetVolume(@Nullable String peerConnectionId, @Nullable String receiverId,
      @Nullable String trackId, final double volume) {
    if (peerConnectionId == null || peerConnectionId.isEmpty()) {
      return false;
    }
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null) {
      return false;
    }
    final List<AudioTrack> tracks = pco.receivedAudioTracks(receiverId, trackId);
    if (tracks.isEmpty()) {
      return false;
    }
    // Same serial executor as setEnabled: the volume set is a signaling
    // -thread hop too, and during the mute churn it queued behind the
    // mic teardown and froze the UI (deafen at 16:28:20, trace_42).
    runAudioTrackOp("setVolume", () -> {
      for (AudioTrack track : tracks) {
        try {
          track.setVolume(volume);
        } catch (Exception e) {
          Log.e(TAG, "setVolume(): error", e);
        }
      }
    });
    return true;
  }

  public void mediaStreamAddTrack(final String streamId, final String trackId, Result result) {
    MediaStream mediaStream = localStreams.get(streamId);
    if (mediaStream != null) {
      MediaStreamTrack track = getTrackForId(trackId, null);//localTracks.get(trackId);
      if (track != null) {
        String kind = track.kind();
        if (kind.equals("audio")) {
          mediaStream.addTrack((AudioTrack) track);
          result.success(null);
        } else if (kind.equals("video")) {
          mediaStream.addTrack((VideoTrack) track);
          result.success(null);
        } else {
          resultError("mediaStreamAddTrack", "mediaStreamAddTrack() track [" + trackId + "] has unsupported type: " + kind, result);
        }
      } else {
        resultError("mediaStreamAddTrack", "mediaStreamAddTrack() track [" + trackId + "] is null", result);
      }
    } else {
      resultError("mediaStreamAddTrack", "mediaStreamAddTrack() stream [" + streamId + "] is null", result);
    }
  }

  public void mediaStreamRemoveTrack(final String streamId, final String trackId, Result result) {
    MediaStream mediaStream = localStreams.get(streamId);
    if (mediaStream != null) {
      LocalTrack track;
      synchronized (localTracks) {
        track = localTracks.get(trackId);
      }
      if (track != null) {
        String kind = track.kind();
        if (kind.equals("audio")) {
          mediaStream.removeTrack((AudioTrack) track.track);
          result.success(null);
        } else if (kind.equals("video")) {
          mediaStream.removeTrack((VideoTrack) track.track);
          result.success(null);
        } else {
          resultError("mediaStreamRemoveTrack", "mediaStreamRemoveTrack() track [" + trackId + "] has unsupported type: " + kind, result);
        }
      } else {
        resultError("mediaStreamRemoveTrack", "mediaStreamRemoveTrack() track [" + trackId + "] is null", result);
      }
    } else {
      resultError("mediaStreamRemoveTrack", "mediaStreamRemoveTrack() stream [" + streamId + "] is null", result);
    }
  }

  public void mediaStreamTrackRelease(final String streamId, final String _trackId) {
    MediaStream stream = localStreams.get(streamId);
    if (stream == null) {
      Log.d(TAG, "mediaStreamTrackRelease() stream is null");
      return;
    }
    LocalTrack track;
    synchronized (localTracks) {
      track = localTracks.get(_trackId);
    }
    if (track == null) {
      Log.d(TAG, "mediaStreamTrackRelease() track is null");
      return;
    }
    track.setEnabled(false); // should we do this?
    synchronized (localTracks) {
      localTracks.remove(_trackId);
    }
    AudioSwitchManager.instance.release(CallAudioHolders.mic(_trackId));
    if (track.kind().equals("audio")) {
      stream.removeTrack((AudioTrack) track.track);
    } else if (track.kind().equals("video")) {
      stream.removeTrack((VideoTrack) track.track);
      getUserMediaImpl.removeVideoCapturer(_trackId);
    }
  }

  public ConstraintsMap getCameraInfo(int index) {
    CameraInfo info = new CameraInfo();

    try {
      Camera.getCameraInfo(index, info);
    } catch (Exception e) {
      Logging.e("CameraEnumerationAndroid", "getCameraInfo failed on index " + index, e);
      return null;
    }
    ConstraintsMap params = new ConstraintsMap();
    String facing = info.facing == 1 ? "front" : "back";
    params.putString("label",
            "Camera " + index + ", Facing " + facing + ", Orientation " + info.orientation);
    params.putString("deviceId", "" + index);
    params.putString("facing", facing);
    params.putString("kind", "videoinput");
    params.putString("groupId", "camera");
    return params;
  }

  private MediaConstraints defaultConstraints() {
    MediaConstraints constraints = new MediaConstraints();
    // TODO video media
    constraints.mandatory.add(new KeyValuePair("OfferToReceiveAudio", "true"));
    constraints.mandatory.add(new KeyValuePair("OfferToReceiveVideo", "true"));
    constraints.optional.add(new KeyValuePair("DtlsSrtpKeyAgreement", "true"));
    return constraints;
  }

  public void peerConnectionSetConfiguration(ConstraintsMap configuration,
                                             PeerConnection peerConnection) {
    if (peerConnection == null) {
      Log.d(TAG, "peerConnectionSetConfiguration() peerConnection is null");
      return;
    }
    peerConnection.setConfiguration(parseRTCConfiguration(configuration));
  }

  public void peerConnectionAddStream(final String streamId, final String id, Result result) {
    MediaStream mediaStream = localStreams.get(streamId);
    if (mediaStream == null) {
      Log.d(TAG, "peerConnectionAddStream() mediaStream is null");
      return;
    }
    PeerConnection peerConnection = getPeerConnection(id);
    if (peerConnection != null) {
      boolean res = peerConnection.addStream(mediaStream);
      Log.d(TAG, "addStream" + result);
      result.success(res);
    } else {
      resultError("peerConnectionAddStream", "peerConnection is null", result);
    }
  }

  public void peerConnectionRemoveStream(final String streamId, final String id, Result result) {
    MediaStream mediaStream = localStreams.get(streamId);
    if (mediaStream == null) {
      Log.d(TAG, "peerConnectionRemoveStream() mediaStream is null");
      return;
    }
    PeerConnection peerConnection = getPeerConnection(id);
    if (peerConnection != null) {
      peerConnection.removeStream(mediaStream);
      result.success(null);
    } else {
      resultError("peerConnectionRemoveStream", "peerConnection is null", result);
    }
  }

  public void peerConnectionCreateOffer(
          String id,
          ConstraintsMap constraints,
          final Result result) {
    PeerConnection peerConnection = getPeerConnection(id);

    if (peerConnection != null) {
      peerConnection.createOffer(new SdpObserver() {
        @Override
        public void onCreateFailure(String s) {
          resultError("peerConnectionCreateOffer", "WEBRTC_CREATE_OFFER_ERROR: " + s, result);
        }

        @Override
        public void onCreateSuccess(final SessionDescription sdp) {
          ConstraintsMap params = new ConstraintsMap();
          params.putString("sdp", sdp.description);
          params.putString("type", sdp.type.canonicalForm());
          result.success(params.toMap());
        }

        @Override
        public void onSetFailure(String s) {
        }

        @Override
        public void onSetSuccess() {
        }
      }, parseMediaConstraints(constraints));
    } else {
      resultError("peerConnectionCreateOffer", "WEBRTC_CREATE_OFFER_ERROR", result);
    }
  }

  public void peerConnectionCreateAnswer(
          String id,
          ConstraintsMap constraints,
          final Result result) {
    PeerConnection peerConnection = getPeerConnection(id);

    if (peerConnection != null) {
      peerConnection.createAnswer(new SdpObserver() {
        @Override
        public void onCreateFailure(String s) {
          resultError("peerConnectionCreateAnswer", "WEBRTC_CREATE_ANSWER_ERROR: " + s, result);
        }

        @Override
        public void onCreateSuccess(final SessionDescription sdp) {
          ConstraintsMap params = new ConstraintsMap();
          params.putString("sdp", sdp.description);
          params.putString("type", sdp.type.canonicalForm());
          result.success(params.toMap());
        }

        @Override
        public void onSetFailure(String s) {
        }

        @Override
        public void onSetSuccess() {
        }
      }, parseMediaConstraints(constraints));
    } else {
      resultError("peerConnectionCreateAnswer", "peerConnection is null", result);
    }
  }

  public void peerConnectionSetLocalDescription(ConstraintsMap sdpMap, final String id,
                                                final Result result) {
    PeerConnection peerConnection = getPeerConnection(id);
    if (peerConnection != null) {
      SessionDescription sdp = new SessionDescription(
              Type.fromCanonicalForm(sdpMap.getString("type")),
              sdpMap.getString("sdp")
      );

      peerConnection.setLocalDescription(new SdpObserver() {
        @Override
        public void onCreateSuccess(final SessionDescription sdp) {
        }

        @Override
        public void onSetSuccess() {
          result.success(null);
        }

        @Override
        public void onCreateFailure(String s) {
        }

        @Override
        public void onSetFailure(String s) {
          resultError("peerConnectionSetLocalDescription", "WEBRTC_SET_LOCAL_DESCRIPTION_ERROR: " + s, result);
        }
      }, sdp);
    } else {
      resultError("peerConnectionSetLocalDescription", "WEBRTC_SET_LOCAL_DESCRIPTION_ERROR: peerConnection is null", result);
    }
  }

  public void peerConnectionSetRemoteDescription(final ConstraintsMap sdpMap, final String id,
                                                 final Result result) {
    PeerConnection peerConnection = getPeerConnection(id);
    if (peerConnection != null) {
      SessionDescription sdp = new SessionDescription(
              Type.fromCanonicalForm(sdpMap.getString("type")),
              sdpMap.getString("sdp")
      );

      peerConnection.setRemoteDescription(new SdpObserver() {
        @Override
        public void onCreateSuccess(final SessionDescription sdp) {
        }

        @Override
        public void onSetSuccess() {
          result.success(null);
        }

        @Override
        public void onCreateFailure(String s) {
        }

        @Override
        public void onSetFailure(String s) {
          resultError("peerConnectionSetRemoteDescription", "WEBRTC_SET_REMOTE_DESCRIPTION_ERROR: " + s, result);
        }
      }, sdp);
    } else {
      resultError("peerConnectionSetRemoteDescription", "WEBRTC_SET_REMOTE_DESCRIPTION_ERROR: peerConnection is null", result);
    }
  }

  public void peerConnectionAddICECandidate(ConstraintsMap candidateMap, final String id,
                                            final Result result) {
    boolean res = false;
    PeerConnection peerConnection = getPeerConnection(id);
    if (peerConnection != null) {
      int sdpMLineIndex = 0;
      if (!candidateMap.isNull("sdpMLineIndex")) {
        sdpMLineIndex = candidateMap.getInt("sdpMLineIndex");
      }
      IceCandidate candidate = new IceCandidate(
          candidateMap.getString("sdpMid"),
          sdpMLineIndex,
          candidateMap.getString("candidate"));
      res = peerConnection.addIceCandidate(candidate);
    } else {
      resultError("peerConnectionAddICECandidate", "peerConnection is null", result);
    }
    result.success(res);
  }

  public void peerConnectionGetStats(String trackId, String id, final Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(id);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("peerConnectionGetStats", "peerConnection is null", result);
    } else {
      if(trackId == null || trackId.isEmpty()) {
        pco.getStats(result);
      } else {
        pco.getStatsForTrack(trackId, result);
      }
    }
  }

  public void restartIce(final String id) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(id);
    if (pco == null || pco.getPeerConnection() == null) {
      Log.d(TAG, "restartIce() peerConnection is null");
    } else {
      pco.restartIce();
    }
  }

  public void peerConnectionClose(final String id) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(id);
    if (pco == null || pco.getPeerConnection() == null) {
      Log.d(TAG, "peerConnectionClose() peerConnection is null");
    } else {
      pco.close();
    }
    AudioSwitchManager.instance.release(CallAudioHolders.peerConnection(id));
  }

  public void peerConnectionDispose(final String id) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(id);
    if (pco != null) {
      if (peerConnectionDispose(pco)) {

        mPeerConnectionObservers.remove(id);
      }
    } else {
      Log.d(TAG, "peerConnectionDispose() peerConnectionObserver is null");
    }
    // Call audio ends with the last call, never with the last connection:
    // data-channel lanes outlive every call.
    AudioSwitchManager.instance.release(CallAudioHolders.peerConnection(id));
    Log.i(TAG, "peerConnectionDispose(): " + mPeerConnectionObservers.size()
        + " peer connection(s) stay open");
  }

  public boolean peerConnectionDispose(final PeerConnectionObserver pco) {
    if (pco.getPeerConnection() == null) {
      Log.d(TAG, "peerConnectionDispose() peerConnection is null");
    } else {
      pco.dispose();
      return true;
    }
    return false;
  }

  public void streamDispose(final String streamId) {
    MediaStream stream = localStreams.get(streamId);
    if (stream != null) {
      streamDispose(stream);
      localStreams.remove(streamId);
      removeStreamForRendererById(streamId);
    } else {
      Log.d(TAG, "streamDispose() mediaStream is null");
    }
  }

  public void streamDispose(final MediaStream stream) {
    List<VideoTrack> videoTracks = stream.videoTracks;
    for (VideoTrack track : videoTracks) {
      try {
        String trackId = track.id();
        synchronized (localTracks) {
          localTracks.remove(trackId);
        }
        getUserMediaImpl.removeVideoCapturer(trackId);
        stream.removeTrack(track);
      } catch (IllegalStateException e) {
        Log.d(TAG, "streamDispose(): video track already disposed, skipping");
      }
    }
    List<AudioTrack> audioTracks = stream.audioTracks;
    for (AudioTrack track : audioTracks) {
      try {
        String trackId = track.id();
        synchronized (localTracks) {
          localTracks.remove(trackId);
        }
        AudioSwitchManager.instance.release(CallAudioHolders.mic(trackId));
        stream.removeTrack(track);
      } catch (IllegalStateException e) {
        Log.d(TAG, "streamDispose(): audio track already disposed, skipping");
      }
    }
  }

  private void removeStreamForRendererById(String streamId) {
    for (int i = 0; i < renders.size(); i++) {
      FlutterRTCVideoRenderer renderer = renders.valueAt(i);
      if (renderer.checkMediaStream(streamId, "local")) {
        renderer.setStream(null, "");
      }
    }
  }

  private void removeTrackForRendererById(String trackId) {
    for (int i = 0; i < renders.size(); i++) {
      FlutterRTCVideoRenderer renderer = renders.valueAt(i);
      if (renderer.checkVideoTrack(trackId, "local")) {
        renderer.setStream(null, null);
      }
    }
  }

  private Severity str2LogSeverity(String severity) {
    switch (severity) {
      case "verbose":
        return Severity.LS_VERBOSE;
      case "info":
        return Severity.LS_INFO;
      case "warning":
        return Severity.LS_WARNING;
      case "error":
        return Severity.LS_ERROR;
      case "none":
      default:
        return Severity.LS_NONE;
    }
  }

  public void createDataChannel(final String peerConnectionId, String label, ConstraintsMap config,
                                Result result) {
    // Forward to PeerConnectionObserver which deals with DataChannels
    // because DataChannel is owned by PeerConnection.
    PeerConnectionObserver pco
            = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      Log.d(TAG, "createDataChannel() peerConnection is null");
    } else {
      pco.createDataChannel(label, config, result);
    }
  }

  public void dataChannelSend(String peerConnectionId, String dataChannelId, ByteBuffer bytebuffer,
                              Boolean isBinary) {
    // Forward to PeerConnectionObserver which deals with DataChannels
    // because DataChannel is owned by PeerConnection.
    PeerConnectionObserver pco
            = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      Log.d(TAG, "dataChannelSend() peerConnection is null");
    } else {
      pco.dataChannelSend(dataChannelId, bytebuffer, isBinary);
    }
  }

  public void dataChannelGetBufferedAmount(String peerConnectionId, String dataChannelId, Result result) {
    PeerConnectionObserver pco
            = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      Log.d(TAG, "dataChannelGetBufferedAmount() peerConnection is null");
      resultError("dataChannelGetBufferedAmount", "peerConnection is null", result);
    } else {
      pco.dataChannelGetBufferedAmount(dataChannelId, result);
    }
  }

  public void dataChannelClose(String peerConnectionId, String dataChannelId) {
    // Forward to PeerConnectionObserver which deals with DataChannels
    // because DataChannel is owned by PeerConnection.
    PeerConnectionObserver pco
            = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      Log.d(TAG, "dataChannelClose() peerConnection is null");
    } else {
      pco.dataChannelClose(dataChannelId);
    }
  }

  public void setActivity(Activity activity) {
    this.activity = activity;
  }

  public void addTrack(String peerConnectionId, String trackId, List<String> streamIds, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    LocalTrack track;
    synchronized (localTracks) {
      track = localTracks.get(trackId);
    }
    if (track == null) {
      resultError("addTrack", "track is null", result);
      return;
    }
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("addTrack", "peerConnection is null", result);
    } else {
      pco.addTrack(track.track, streamIds, result);
    }
  }

  public void removeTrack(String peerConnectionId, String senderId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("removeTrack", "peerConnection is null", result);
    } else {
      pco.removeTrack(senderId, result);
    }
  }

  public void addTransceiver(String peerConnectionId, String trackId, Map<String, Object> transceiverInit,
                             Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    LocalTrack track;
    synchronized (localTracks) {
      track = localTracks.get(trackId);
    }
    if (track == null) {
      resultError("addTransceiver", "track is null", result);
      return;
    }
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("addTransceiver", "peerConnection is null", result);
    } else {
      pco.addTransceiver(track.track, transceiverInit, result);
    }
  }

  public void addTransceiverOfType(String peerConnectionId, String mediaType, Map<String, Object> transceiverInit,
                                   Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("addTransceiverOfType", "peerConnection is null", result);
    } else {
      pco.addTransceiverOfType(mediaType, transceiverInit, result);
    }
  }

  public void rtpTransceiverSetDirection(String peerConnectionId, String direction, String transceiverId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpTransceiverSetDirection", "peerConnection is null", result);
    } else {
      pco.rtpTransceiverSetDirection(direction, transceiverId, result);
    }
  }

  public void rtpTransceiverSetCodecPreferences(String peerConnectionId, String transceiverId, List<Map<String, Object>> codecs, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("setCodecPreferences", "peerConnection is null", result);
    } else {
      pco.rtpTransceiverSetCodecPreferences(transceiverId, codecs, result);
    }
  }

  public void rtpTransceiverGetDirection(String peerConnectionId, String transceiverId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpTransceiverSetDirection", "peerConnection is null", result);
    } else {
      pco.rtpTransceiverGetDirection(transceiverId, result);
    }
  }

  public void rtpTransceiverGetCurrentDirection(String peerConnectionId, String transceiverId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpTransceiverSetDirection", "peerConnection is null", result);
    } else {
      pco.rtpTransceiverGetCurrentDirection(transceiverId, result);
    }
  }

  public void rtpTransceiverStop(String peerConnectionId, String transceiverId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpTransceiverStop", "peerConnection is null", result);
    } else {
      pco.rtpTransceiverStop(transceiverId, result);
    }
  }

  public void rtpSenderSetParameters(String peerConnectionId, String rtpSenderId, Map<String, Object> parameters, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpSenderSetParameters", "peerConnection is null", result);
    } else {
      pco.rtpSenderSetParameters(rtpSenderId, parameters, result);
    }
  }

  public void getSenders(String peerConnectionId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("getSenders", "peerConnection is null", result);
    } else {
      pco.getSenders(result);
    }
  }

  public void getReceivers(String peerConnectionId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("getReceivers", "peerConnection is null", result);
    } else {
      pco.getReceivers(result);
    }
  }

  public void getTransceivers(String peerConnectionId, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("getTransceivers", "peerConnection is null", result);
    } else {
      pco.getTransceivers(result);
    }
  }

  public void rtpSenderSetTrack(String peerConnectionId, String rtpSenderId, String trackId, boolean replace, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpSenderSetTrack", "peerConnection is null", result);
    } else {
      MediaStreamTrack mediaStreamTrack = null;
      LocalTrack track;
      synchronized (localTracks) {
        track = localTracks.get(trackId);
      }
      if (trackId.length() > 0) {
        if (track == null) {
          resultError("rtpSenderSetTrack", "track is null", result);
          return;
        }
      }

      if(track != null) {
        mediaStreamTrack = track.track;
      }
      pco.rtpSenderSetTrack(rtpSenderId, mediaStreamTrack, result, replace);
    }
  }

  public void rtpSenderSetStreams(String peerConnectionId, String rtpSenderId, List<String> streamIds, Result result) {
    PeerConnectionObserver pco = mPeerConnectionObservers.get(peerConnectionId);
    if (pco == null || pco.getPeerConnection() == null) {
      resultError("rtpSenderSetStreams", "peerConnection is null", result);
    } else {
      pco.rtpSenderSetStreams(rtpSenderId, streamIds, result);
    }
  }


  public void reStartCamera() {
    if (null == getUserMediaImpl) {
      return;
    }
    getUserMediaImpl.reStartCamera(new GetUserMediaImpl.IsCameraEnabled() {
      @Override
      public boolean isEnabled(String id) {
        synchronized (localTracks) {
          if (!localTracks.containsKey(id)) {
            return false;
          }
          return localTracks.get(id).enabled();
        }
      }
    });
  }

  @RequiresApi(api = Build.VERSION_CODES.M)
  void requestPermissions(
          final ArrayList<String> permissions,
          final Callback successCallback,
          final Callback errorCallback) {
    PermissionUtils.Callback callback =
            (permissions_, grantResults) -> {
              List<String> grantedPermissions = new ArrayList<>();
              List<String> deniedPermissions = new ArrayList<>();

              for (int i = 0; i < permissions_.length; ++i) {
                String permission = permissions_[i];
                int grantResult = grantResults[i];

                if (grantResult == PackageManager.PERMISSION_GRANTED) {
                  grantedPermissions.add(permission);
                } else {
                  deniedPermissions.add(permission);
                }
              }

              // Success means that all requested permissions were granted.
              for (String p : permissions) {
                if (!grantedPermissions.contains(p)) {
                  // According to step 6 of the getUserMedia() algorithm
                  // "if the result is denied, jump to the step Permission
                  // Failure."
                  errorCallback.invoke(deniedPermissions);
                  return;
                }
              }
              successCallback.invoke(grantedPermissions);
            };

    final Activity activity = getActivity();
    final Context context = getApplicationContext();
    PermissionUtils.requestPermissions(
            context,
            activity,
            permissions.toArray(new String[permissions.size()]), callback);
  }
}
