#ifndef FLUTTER_WEBRTC_BASE_HXX
#define FLUTTER_WEBRTC_BASE_HXX

#include "flutter_camera_filter.h"
#include "flutter_common.h"

#include <string.h>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <functional>
#include <list>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "libwebrtc.h"

#include "rtc_audio_device.h"
#include "rtc_audio_processing.h"
#include "rtc_desktop_device.h"
#include "rtc_dtmf_sender.h"
#include "rtc_frame_cryptor.h"
#include "rtc_media_stream.h"
#include "rtc_media_track.h"
#include "rtc_mediaconstraints.h"
#include "rtc_peerconnection.h"
#include "rtc_peerconnection_factory.h"
#include "rtc_video_device.h"
#include "rtc_video_processor.h"
#include "rtc_video_source.h"

namespace flutter_webrtc_plugin {

using namespace libwebrtc;

class FlutterVideoRenderer;
class FlutterCaptureGainProcessor;
class FlutterRTCDataChannelObserver;
class FlutterPeerConnectionObserver;
#ifdef _WIN32
class FlutterVoiceRedirect;
#endif

// Hollow fork: serial worker for audio-track ops that are SYNCHRONOUS
// signaling-thread hops (set_enabled, SetVolume, stream->RemoveTrack for
// audio). This build's LiveKit core releases the microphone while all audio
// tracks are disabled/removed, so each of these can carry a full audio-HAL
// teardown (~0.5 s; 662 ms trackDispose hangup stall, sentinel 2026-07-18).
// With Flutter's merged UI/platform thread that blocks rendering — run them
// here instead. Order is preserved (single thread), audible behavior is
// identical. Desktop analog of Java audioTrackOpExecutor / darwin
// HollowAudioTrackOpQueue — KEEP the three in sync.
class HollowAudioOpQueue {
 public:
  ~HollowAudioOpQueue();
  // Queues `task` on the worker (lazily started). `op_name` must be a
  // string literal — it is kept by pointer for the sentinel line.
  void Post(const char* op_name, std::function<void()> task);
  // Drains remaining ops and joins the worker. Idempotent. Must run BEFORE
  // LibWebRTC::Terminate() (~FlutterWebRTCBase calls it explicitly — member
  // destruction alone would run after the Terminate in the dtor body).
  void Shutdown();

 private:
  struct QueuedOp {
    const char* name;
    std::chrono::steady_clock::time_point enqueued_at;
    std::function<void()> fn;
  };
  void Run();
  std::mutex mu_;
  std::condition_variable cv_;
  std::deque<QueuedOp> queue_;
  std::thread thread_;
  bool started_ = false;
  bool stop_ = false;
};

// HOLLOW: each data channel is kept until Dart closes it or the connection is
// disposed, and a peer can open and close them without end, so a connection
// holding this many (ours included) refuses its peer's next one, as darwin and
// Android do. Hollow uses one.
constexpr size_t kMaxDataChannelsPerConnection = 16;

class FlutterWebRTCBase {
 public:
  friend class FlutterMediaStream;
  friend class FlutterPeerConnection;
  friend class FlutterVideoRendererManager;
  friend class FlutterDataChannel;
  friend class FlutterPeerConnectionObserver;
  friend class FlutterScreenCapture;
  friend class FlutterShareAudio;
  friend class FlutterFrameCryptor;
  friend class FlutterDataPacketCryptor;
  enum ParseConstraintType { kMandatory, kOptional };

 public:
  FlutterWebRTCBase(BinaryMessenger* messenger,
                    TextureRegistrar* textures,
                    TaskRunner* task_runner);
  ~FlutterWebRTCBase();

  // Initializes WebRTC and creates the peer connection factory the first time
  // it is needed, applying the process global field trials that the
  // `initialize()` options ask for. Field trials are read when the factory is
  // created, so only the first call decides them; later calls are no-ops.
  void EnsureWebRTCInitialized(bool enable_warp = false,
                               bool zero_playout_delay = false,
                               bool enable_flexfec = false);

  virtual scoped_refptr<RTCAudioProcessing> audio_processing() {
    EnsureWebRTCInitialized();
    return audio_processing_;
  }

  // Hollow fork: post-APM capture makeup gain + limiter. May be null if the
  // platform's audio processing module is unavailable.
  FlutterCaptureGainProcessor* capture_gain_processor() {
    return capture_gain_processor_;
  }

#ifdef _WIN32
  // Hollow fork (Windows): out-of-process renderer for remote call/voice audio,
  // used during entire-screen share so the call voices play from a separate pid
  // that the screen capture excludes (anti-echo) while Hollow's own media is
  // still captured. Lazily constructed on first use.
  FlutterVoiceRedirect* voice_redirect();

  // Windows ducks every other app while a stream is open on the
  // communications ROLE, which is how the media engine opens the speaker
  // each time it starts (#118). The same device opened by index does not
  // duck, so until Dart picks a speaker we hold the default communications
  // speaker by index, re-resolved whenever the device list changes.
  void OnMediaEngineStarted();
  void FollowDefaultPlayoutDevice();
  void OnPlayoutDeviceChosen() { playout_device_chosen_ = true; }
#endif

  virtual scoped_refptr<RTCMediaTrack> MediaTrackForId(const std::string& id);

  // One of OUR local video tracks by id (a capture we made); null for a
  // remote track, an audio track or an unknown id.
  scoped_refptr<RTCVideoTrack> LocalVideoTrackForId(const std::string& id);
  // Runs `processor` on every frame of the local video track `track_id`
  // before the frame is encoded or rendered. This is the desktop counterpart
  // of Android's LocalVideoTrack.addProcessor and Darwin's addProcessing, and
  // works for camera and screen capture tracks. Returns false if `track_id`
  // is not a local video track created by this plugin.
  //
  // Call both methods on the platform thread. The caller owns `processor`.
  // Remove it before the track is disposed and before freeing it, and free it
  // only after RemoveVideoProcessor() returns, since removal waits for a
  // frame that is being processed. If the track is disposed first, the
  // dispose removes any processor still attached and RemoveVideoProcessor()
  // returns false from then on.
  //
  // These are virtual so that other plugins can call them through
  // FlutterWebRTCPluginSharedInstance() (Windows, eLinux) or
  // flutter_webrtc_plugin_get_shared_instance() (Linux) without linking to
  // them.
  virtual bool AddVideoProcessor(const std::string& track_id,
                                 RTCVideoProcessor* processor);

  virtual bool RemoveVideoProcessor(const std::string& track_id,
                                    RTCVideoProcessor* processor);

  // Puts `filter` on the camera behind `track_id`, before any other processor. It
  // stays there for as long as the camera runs.
  void SetCameraFilter(const std::string& track_id,
                       std::unique_ptr<FlutterCameraFilter> filter);

  // The gate every one of OUR cameras has; null for anything else.
  FlutterCameraFilter* CameraFilterForId(const std::string& track_id);

  std::string GenerateUUID();

  RTCPeerConnection* PeerConnectionForId(const std::string& id);

  void RemovePeerConnectionForId(const std::string& id);

  void RemoveMediaTrackForId(const std::string& id);

  FlutterPeerConnectionObserver* PeerConnectionObserversForId(
      const std::string& id);

  void RemovePeerConnectionObserversForId(const std::string& id);

  // Opens a channel the peer created to Dart (`announce` is the connection's
  // event for it), or closes it unannounced when its connection is disposed or
  // already holds kMaxDataChannelsPerConnection.
  void AddRemoteDataChannel(
      const std::string& uuid,
      std::shared_ptr<FlutterRTCDataChannelObserver> observer,
      const EncodableMap& announce);

  // Frees the channels of a connection Dart never closed itself: a peer opens
  // as many as it likes.
  void RemoveDataChannelsOf(const std::string& peerConnectionId);

  scoped_refptr<RTCMediaStream> MediaStreamForId(
      const std::string& id,
      std::string ownerTag = std::string());

  void RemoveStreamForId(const std::string& id);

  bool ParseConstraints(const EncodableMap& constraints,
                        RTCConfiguration* configuration);

  scoped_refptr<RTCMediaConstraints> ParseMediaConstraints(
      const EncodableMap& constraints);

  bool ParseRTCConfiguration(const EncodableMap& map,
                             RTCConfiguration& configuration);

  scoped_refptr<RTCMediaTrack> MediaTracksForId(const std::string& id);

  void RemoveTracksForId(const std::string& id);

  EventChannelProxy* event_channel();

  libwebrtc::scoped_refptr<libwebrtc::RTCRtpSender> GetRtpSenderById(
      RTCPeerConnection* pc,
      std::string id);

  libwebrtc::scoped_refptr<libwebrtc::RTCRtpReceiver> GetRtpReceiverById(
      RTCPeerConnection* pc,
      std::string id);

  libwebrtc::scoped_refptr<libwebrtc::KeyProvider> GetKeyProviderForId(
      const std::string& keyProviderId);

  HollowAudioOpQueue& audio_op_queue() { return audio_op_queue_; }

 private:
  void ParseConstraints(const EncodableMap& src,
                        scoped_refptr<RTCMediaConstraints> mediaConstraints,
                        ParseConstraintType type = kMandatory);

  bool CreateIceServers(const EncodableList& iceServersArray,
                        IceServer* ice_servers);

  // Detaches the processors of a local video track and forgets its source.
  void RemoveVideoSourceForId(const std::string& track_id);

  struct LocalVideoSource {
    scoped_refptr<RTCVideoSource> source;
    std::vector<RTCVideoProcessor*> processors;
  };

 protected:
  bool webrtc_initialized_ = false;
  // Whether `enableWARP` was requested; peer connections created afterwards
  // default to DSCP marking. See EnsureWebRTCInitialized().
  bool warp_enabled_ = false;
  scoped_refptr<RTCPeerConnectionFactory> factory_;
  // Linux only: never closed, so the media engine's reference count never
  // reaches zero (see the constructor).
  scoped_refptr<RTCPeerConnection> anchor_peerconnection_;
  scoped_refptr<RTCAudioDevice> audio_device_;
  scoped_refptr<RTCVideoDevice> video_device_;
  scoped_refptr<RTCDesktopDevice> desktop_device_;
  scoped_refptr<RTCAudioProcessing> audio_processing_;
  // Owned raw pointer (CustomProcessing's destructor is protected, so it
  // can't be deleted through the base interface; we delete the concrete type
  // in ~FlutterWebRTCBase). Held alive for the lifetime of the audio pipeline.
  FlutterCaptureGainProcessor* capture_gain_processor_ = nullptr;
#ifdef _WIN32
  // Owned; lazily created. Its dtor (which tears down the child process + writer
  // thread) runs from ~FlutterWebRTCBase, where the type is complete.
  std::unique_ptr<FlutterVoiceRedirect> voice_redirect_;
  bool playout_device_chosen_ = false;
  int default_playout_index_ = -1;
#endif
  RTCConfiguration configuration_;

  // HOLLOW: these maps belong to the platform thread and have no lock. A
  // WebRTC callback that must change one posts to task_runner_; a lock could
  // deadlock, since freeing an entry waits for WebRTC's signaling thread.
  std::map<std::string, scoped_refptr<libwebrtc::KeyProvider>> key_providers_;
  std::map<std::string, scoped_refptr<RTCPeerConnection>> peerconnections_;
  std::map<std::string, scoped_refptr<RTCMediaStream>> local_streams_;
  std::map<std::string, scoped_refptr<RTCMediaTrack>> local_tracks_;
  std::map<std::string, scoped_refptr<RTCVideoCapturer>> video_capturers_;
  // Sources of the local video tracks in `local_tracks_`, keyed by track id.
  std::map<std::string, LocalVideoSource> video_sources_;
  // Blur filters by the camera's track id, never by the track object.
  std::map<std::string, std::unique_ptr<FlutterCameraFilter>> camera_filters_;
  std::map<int64_t, std::shared_ptr<FlutterVideoRenderer>> renders_;
  std::map<std::string, std::shared_ptr<FlutterRTCDataChannelObserver>>
      data_channel_observers_;
  std::map<std::string, std::shared_ptr<FlutterPeerConnectionObserver>>
      peerconnection_observers_;

 protected:
  BinaryMessenger* messenger_;
  TaskRunner* task_runner_;
  TextureRegistrar* textures_;
  std::unique_ptr<EventChannelProxy> event_channel_;
  // LAST member: destroyed first, so the worker drains and joins while the
  // factory/tracks above are still alive.
  HollowAudioOpQueue audio_op_queue_;
};

}  // namespace flutter_webrtc_plugin

#endif  // !FLUTTER_WEBRTC_BASE_HXX
