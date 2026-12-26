// The REAL desktop plugin (every common/cpp source, driven through
// HandleMethodCall) over a fake libwebrtc and a fake Flutter engine that keep
// the real threading: the main thread is Flutter's platform thread, WebRTC
// calls observers on a signaling thread, and closing or freeing a channel
// waits for that thread. Each case is one process:
//
//   churn     a peer opens channels while we send and close on others
//   handler   message handlers are registered on the platform thread only
//   first     what a peer sends before Dart listens arrives, once, in order,
//             and Dart can listen the moment it hears of the channel
//   refused   WebRTC refuses a channel: an error, not a null dereference
//   leftover  channels Dart never closed go with their connection
//   cap       a connection keeps at most 16 channels; Dart never hears of
//             a refused one, and a channel Dart closes makes room
//   disposed  a closed then disposed connection frees its observer, and a
//             channel still on its way to Dart then is closed, not kept
//   streams   a peer adds streams while the platform thread looks tracks up
//   track     a track the peer replaces stays alive while a call uses it
//   silence   silenceReceivers answers once volume 0 is in the engine, and
//             refuses a section it cannot find
//   logsink   libwebrtc's warnings reach Dart (onLogData) in the app's call
//             order: the log listener's setLogSeverity, then initialize
//   sharemute a `hollowShare` connection's received audio is at volume 0
//             before Dart hears of it; any other connection's is left alone
//
// The share-audio tracks (run_native_tests.sh share-audio, with a helper
// process, share_helper_stub.cc, named by SHARE_HELPER):
//
//   shareswitch  two source changes on one track: each stops the old helper
//                before it answers, no frame of an old source follows
//   shareslot    a capture that stops and a stream that is disposed leave
//                the share-audio track and its helper alone
//   shareinuse   a dispose under a sender silences the track and keeps it; a
//                closed connection frees it
//   sharewedged  a helper deaf to its stop is killed, in bounded time
//   sharemissing a helper that cannot start says so and the track stays usable
//   sharequits   a helper that ends by itself is told to Dart with the number of
//                its run, one we stop is not, and its log lines arrive
//   sharegone    the plugin's end and a Dart restart end every helper
//
// The camera's background blur (run_native_tests.sh camera-blur, with
// hollow_core's blur ABI faked by blur_abi_stub.c), on a camera thread:
//
//   blurabsent   without the key there is no filter; the camera's gate answers
//                off and stats, and holds everything once blur is asked for
//   bluron       the filter is made before the capture and every picture that
//                leaves went through it; a second camera has its own
//   bluranswers  only the answer 1 sends; a dead filter stays dead, and off is
//                still the person's to press
//   blurswitch   on and off under running frames: once answered, no picture of
//                the other kind leaves
//   blurhang     a picture that hangs inside is never sent and stalls no call;
//                after a second neither switch is promised any more
//   blurclose    a camera closed or an app ended under a source that still runs
//                sends nothing more, and its filter is freed once, unused
//   blurpause    a switched-off track costs no filter and shows black; it comes
//                back with a mask of its own
//   blurshape    another size or rotation starts over; the filter's size is asked
//                per picture and the true lengths go in
//   blurmissing  no hollow_core, another ABI or a missing symbol: asking for blur
//                opens no camera, switching it on holds everything
//
// run_native_tests.sh data-channels builds and runs them under TSan and ASan.

#include <dlfcn.h>
#include <signal.h>
#include <unistd.h>

#include <atomic>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <chrono>
#include <deque>
#include <fstream>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include <flutter/method_result_functions.h>

#include "blur_abi_stub.h"
#include "flutter_webrtc.h"
#include "helper.h"
#include "rtc_dtls_transport.h"
#include "task_runner.h"
#ifdef __linux__
#include "hollow_pulse_devices.h"
#endif

using namespace libwebrtc;
using flutter_webrtc_plugin::FlutterWebRTC;
using flutter_webrtc_plugin::FlutterWebRTCPlugin;

namespace {

void Check(bool ok, const std::string& what) {
  if (ok) return;
  std::fprintf(stderr, "FAIL: %s\n", what.c_str());
  std::_Exit(1);
}

const std::thread::id kPlatform = std::this_thread::get_id();

// ---- fake libwebrtc ---------------------------------------------------------

class SignalingThread {
 public:
  SignalingThread() : thread_([this] { Loop(); }) { thread_.detach(); }

  bool IsCurrent() const { return std::this_thread::get_id() == thread_id_; }

  void Post(std::function<void()> task) {
    std::lock_guard<std::mutex> lock(mutex_);
    tasks_.push_back(std::move(task));
    changed_.notify_all();
  }

  // Returns once `task` and everything posted before it ran.
  void BlockingCall(std::function<void()> task) {
    if (IsCurrent()) {
      task();
      return;
    }
    bool done = false;
    Post([&] {
      task();
      std::lock_guard<std::mutex> lock(mutex_);
      done = true;
      changed_.notify_all();
    });
    std::unique_lock<std::mutex> lock(mutex_);
    changed_.wait(lock, [&] { return done; });
  }

 private:
  void Loop() {
    thread_id_ = std::this_thread::get_id();
    std::unique_lock<std::mutex> lock(mutex_);
    for (;;) {
      changed_.wait(lock, [this] { return !tasks_.empty(); });
      auto task = std::move(tasks_.front());
      tasks_.pop_front();
      lock.unlock();
      task();
      task = nullptr;
      lock.lock();
    }
  }

  std::mutex mutex_;
  std::condition_variable changed_;
  std::deque<std::function<void()>> tasks_;
  std::atomic<std::thread::id> thread_id_{};
  std::thread thread_;
};

// Never destroyed: it outlives the plugin and every channel.
SignalingThread& Signaling() {
  static auto* thread = new SignalingThread();
  return *thread;
}

std::atomic<int> live_channels{0};

class FakeChannel;

// The transport's end of a channel: it outlives the wrapper and only knows it
// while the wrapper observes.
struct NativeChannel {
  std::string label;
  int id = 0;
  FakeChannel* wrapper = nullptr;  // signaling thread only

  void Receive(const std::string& message);
  void SetState(RTCDataChannelState state);
};

// libwebrtc's RTCDataChannelImpl: Close and the destructor wait for the
// signaling thread.
class FakeChannel : public RTCDataChannel {
 public:
  explicit FakeChannel(std::shared_ptr<NativeChannel> native)
      : native_(std::move(native)) {
    live_channels++;
    Signaling().BlockingCall([this] { native_->wrapper = this; });
  }
  ~FakeChannel() override {
    Detach();
    live_channels--;
  }
  void Send(const uint8_t* data, uint32_t size, bool binary) override {
    Signaling().BlockingCall([] {});
  }
  void Close() override { Detach(); }
  void RegisterObserver(RTCDataChannelObserver* observer) override {
    std::lock_guard<std::mutex> lock(mutex_);
    observer_ = observer;
  }
  void UnregisterObserver() override { RegisterObserver(nullptr); }
  const string label() const override { return native_->label.c_str(); }
  int id() const override { return native_->id; }
  uint64_t buffered_amount() const override { return 0; }
  RTCDataChannelState state() override { return RTCDataChannelOpen; }

  RTCDataChannelObserver* observer() {
    std::lock_guard<std::mutex> lock(mutex_);
    return observer_;
  }

 private:
  void Detach() {
    Signaling().BlockingCall([this] {
      if (native_->wrapper == this) native_->wrapper = nullptr;
    });
  }

  std::shared_ptr<NativeChannel> native_;
  std::mutex mutex_;
  RTCDataChannelObserver* observer_ = nullptr;
};

void NativeChannel::Receive(const std::string& message) {
  if (wrapper && wrapper->observer()) {
    wrapper->observer()->OnMessage(message.data(),
                                   static_cast<int>(message.size()), false);
  }
}

void NativeChannel::SetState(RTCDataChannelState state) {
  if (wrapper && wrapper->observer()) wrapper->observer()->OnStateChange(state);
}

class FakeVideoTrack : public RTCVideoTrack {
 public:
  explicit FakeVideoTrack(std::string id) : id_(std::move(id)) {}
  RTCTrackState state() const override { return kLive; }
  const string kind() const override { return "video"; }
  const string id() const override { return id_.c_str(); }
  bool enabled() const override { return true; }
  bool set_enabled(bool enable) override {
    if (on_enabled) on_enabled(enable);
    return true;
  }
  void AddRenderer(
      RTCVideoRenderer<scoped_refptr<RTCVideoFrame>>* renderer) override {}
  void RemoveRenderer(
      RTCVideoRenderer<scoped_refptr<RTCVideoFrame>>* renderer) override {}
  void SetContentHint(ContentHint hint) override {}

  std::function<void(bool)> on_enabled;

 private:
  std::string id_;
};

// Received audio: what it was told, against what Dart had heard by then.
class FakeAudioTrack : public RTCAudioTrack {
 public:
  explicit FakeAudioTrack(std::string id) : id_(std::move(id)) {}
  RTCTrackState state() const override { return kLive; }
  const string kind() const override { return "audio"; }
  const string id() const override { return id_.c_str(); }
  bool enabled() const override { return true; }
  bool set_enabled(bool enable) override { return true; }
  void SetVolume(double volume) override {
    Signaling().BlockingCall([&] {
      if (on_volume) on_volume();
      volumes.push_back(volume);
    });
  }
  void AddSink(AudioTrackSink*) override {}
  void RemoveSink(AudioTrackSink*) override {}

  std::vector<double> volumes;      // signaling thread only
  std::function<void()> on_volume;  // before a volume is taken

 private:
  std::string id_;
};

class FakeRtcp : public RTCRtcpParameters {
 public:
  uint32_t ssrc() override { return 0; }
  void set_ssrc(uint32_t) override {}
  const string cname() override { return ""; }
  void set_cname(const string) override {}
  bool reduced_size() override { return false; }
  void set_reduced_size(bool) override {}
  bool mux() override { return true; }
  void set_mux(bool) override {}
  bool operator==(scoped_refptr<RTCRtcpParameters>) const override {
    return false;
  }
  bool operator!=(scoped_refptr<RTCRtcpParameters>) const override {
    return true;
  }
};

class FakeParameters : public RTCRtpParameters {
 public:
  const string transaction_id() override { return ""; }
  void set_transaction_id(const string) override {}
  const string mid() override { return ""; }
  void set_mid(const string) override {}
  const vector<scoped_refptr<RTCRtpCodecParameters>> codecs() override {
    return std::vector<scoped_refptr<RTCRtpCodecParameters>>();
  }
  void set_codecs(
      const vector<scoped_refptr<RTCRtpCodecParameters>>) override {}
  const vector<scoped_refptr<RTCRtpExtension>> header_extensions() override {
    return std::vector<scoped_refptr<RTCRtpExtension>>();
  }
  void set_header_extensions(
      const vector<scoped_refptr<RTCRtpExtension>>) override {}
  const vector<scoped_refptr<RTCRtpEncodingParameters>> encodings() override {
    return std::vector<scoped_refptr<RTCRtpEncodingParameters>>();
  }
  void set_encodings(
      const vector<scoped_refptr<RTCRtpEncodingParameters>>) override {}
  scoped_refptr<RTCRtcpParameters> rtcp_parameters() override {
    return new RefCountedObject<FakeRtcp>();
  }
  void set_rtcp_parameters(scoped_refptr<RTCRtcpParameters>) override {}
  RTCDegradationPreference GetDegradationPreference() override {
    return RTCDegradationPreference::BALANCED;
  }
  void SetDegradationPreference(RTCDegradationPreference) override {}
  bool operator==(scoped_refptr<RTCRtpParameters>) const override {
    return false;
  }
  bool operator!=(scoped_refptr<RTCRtpParameters>) const override {
    return true;
  }
  scoped_refptr<RTCRtpFecProtection> fec_protection() override {
    return nullptr;
  }
  void set_fec_protection(scoped_refptr<RTCRtpFecProtection>) override {}
};

class FakeReceiver : public RTCRtpReceiver {
 public:
  explicit FakeReceiver(scoped_refptr<RTCMediaTrack> track) : track_(track) {}
  scoped_refptr<RTCMediaTrack> track() const override { return track_; }
  scoped_refptr<RTCDtlsTransport> dtls_transport() const override {
    return nullptr;
  }
  const vector<string> stream_ids() const override {
    return std::vector<string>();
  }
  vector<scoped_refptr<RTCMediaStream>> streams() const override {
    return std::vector<scoped_refptr<RTCMediaStream>>();
  }
  RTCMediaType media_type() const override { return RTCMediaType::AUDIO; }
  const string id() const override { return "receiver"; }
  scoped_refptr<RTCRtpParameters> parameters() const override {
    return new RefCountedObject<FakeParameters>();
  }
  bool set_parameters(scoped_refptr<RTCRtpParameters>) override {
    return false;
  }
  void SetObserver(RTCRtpReceiverObserver*) override {}
  void SetJitterBufferMinimumDelay(double) override {}

 private:
  scoped_refptr<RTCMediaTrack> track_;
};

// A capture source: the frames it was handed, by sample value.
class FakeAudioSource : public RTCAudioSource {
 public:
  void CaptureFrame(const void* data, int bits, int rate, size_t channels,
                    size_t frames) override {
    Check(bits == 16 && rate == 48000 && channels == 2 && frames == 480,
          "a frame that is not 10 ms of 48 kHz stereo");
    const int16_t* pcm = static_cast<const int16_t*>(data);
    for (size_t i = 0; i < frames; i++) {
      const int left = i + 1 < frames ? pcm[0] : 0;
      Check(pcm[2 * i] == left && pcm[2 * i + 1] == -left,
            "a frame cut in two");
    }
    std::lock_guard<std::mutex> lock(mutex_);
    got_[pcm[0]]++;
    total_++;
  }
  // Everything it was handed, silence included.
  int Total() {
    std::lock_guard<std::mutex> lock(mutex_);
    return total_;
  }
  SourceType GetSourceType() const override { return kCustom; }
  int Got(int value) {
    std::lock_guard<std::mutex> lock(mutex_);
    return got_[value];
  }

 private:
  std::mutex mutex_;
  std::map<int, int> got_;
  int total_ = 0;
};

scoped_refptr<FakeAudioSource> last_audio_source;
bool last_audio_raw = false;  // no echo cancelling, gain or noise suppression

class FakeStream : public RTCMediaStream {
 public:
  FakeStream(std::string id, scoped_refptr<RTCVideoTrack> track)
      : id_(std::move(id)), track_(track) {}
  bool AddTrack(scoped_refptr<RTCAudioTrack> track) override { return false; }
  bool AddTrack(scoped_refptr<RTCVideoTrack> track) override { return false; }
  bool RemoveTrack(scoped_refptr<RTCAudioTrack> track) override {
    return false;
  }
  bool RemoveTrack(scoped_refptr<RTCVideoTrack> track) override {
    return false;
  }
  vector<scoped_refptr<RTCAudioTrack>> audio_tracks() override {
    Signaling().BlockingCall([] {});
    return std::vector<scoped_refptr<RTCAudioTrack>>();
  }
  vector<scoped_refptr<RTCVideoTrack>> video_tracks() override {
    std::vector<scoped_refptr<RTCVideoTrack>> tracks;
    if (track_) tracks.push_back(track_);
    return tracks;
  }
  vector<scoped_refptr<RTCMediaTrack>> tracks() override {
    return std::vector<scoped_refptr<RTCMediaTrack>>();
  }
  scoped_refptr<RTCAudioTrack> FindAudioTrack(const string id) override {
    return nullptr;
  }
  scoped_refptr<RTCVideoTrack> FindVideoTrack(const string id) override {
    return nullptr;
  }
  const string label() override { return id_.c_str(); }
  const string id() override { return id_.c_str(); }

 private:
  std::string id_;
  scoped_refptr<RTCVideoTrack> track_;
};

class FakeSender : public RTCRtpSender {
 public:
  bool set_track(scoped_refptr<RTCMediaTrack> track) override {
    sent = track->id().std_string();
    return true;
  }
  scoped_refptr<RTCMediaTrack> track() const override { return holds; }
  scoped_refptr<RTCDtlsTransport> dtls_transport() const override {
    return nullptr;
  }
  uint32_t ssrc() const override { return 0; }
  RTCMediaType media_type() const override { return RTCMediaType::VIDEO; }
  const string id() const override { return "sender"; }
  const vector<string> stream_ids() const override {
    return std::vector<string>();
  }
  void set_stream_ids(const vector<string> ids) const override {}
  const vector<scoped_refptr<RTCRtpEncodingParameters>> init_send_encodings()
      const override {
    return std::vector<scoped_refptr<RTCRtpEncodingParameters>>();
  }
  scoped_refptr<RTCRtpParameters> parameters() const override {
    return new RefCountedObject<FakeParameters>();
  }
  bool set_parameters(
      const scoped_refptr<RTCRtpParameters> parameters) override {
    return true;
  }
  scoped_refptr<RTCDtmfSender> dtmf_sender() const override { return nullptr; }

  std::string sent;
  scoped_refptr<RTCMediaTrack> holds;
};

class FakeTransceiver : public RTCRtpTransceiver {
 public:
  explicit FakeTransceiver(scoped_refptr<RTCRtpReceiver> receiver,
                           std::string mid = "1")
      : receiver_(receiver), mid_(std::move(mid)) {}
  RTCMediaType media_type() const override { return RTCMediaType::AUDIO; }
  const string mid() const override { return mid_.c_str(); }
  scoped_refptr<RTCRtpSender> sender() const override { return sender_; }
  scoped_refptr<RTCRtpReceiver> receiver() const override { return receiver_; }
  bool Stopped() const override { return false; }
  bool Stopping() const override { return false; }
  RTCRtpTransceiverDirection direction() const override {
    return RTCRtpTransceiverDirection::kRecvOnly;
  }
  const string SetDirectionWithError(RTCRtpTransceiverDirection) override {
    return "";
  }
  RTCRtpTransceiverDirection current_direction() const override {
    return direction();
  }
  RTCRtpTransceiverDirection fired_direction() const override {
    return direction();
  }
  const string StopStandard() override { return ""; }
  void StopInternal() override {}
  void SetCodecPreferences(
      vector<scoped_refptr<RTCRtpCodecCapability>>) override {}
  const string transceiver_id() const override { return "transceiver"; }

 private:
  scoped_refptr<RTCRtpReceiver> receiver_;
  std::string mid_;
  scoped_refptr<RTCRtpSender> sender_ = new RefCountedObject<FakeSender>();
};

std::atomic<int> connections_alive{0};

class FakePeerConnection : public RTCPeerConnection {
 public:
  std::vector<scoped_refptr<RTCRtpTransceiver>> sections;

  FakePeerConnection() { connections_alive++; }
  ~FakePeerConnection() override { connections_alive--; }

  // The far end opens a channel, as libwebrtc reports it. Signaling thread.
  std::shared_ptr<NativeChannel> PeerOpens(const std::string& label, int id) {
    auto native = std::make_shared<NativeChannel>();
    native->label = label;
    native->id = id;
    if (closed_) return native;
    data_channel_ = new RefCountedObject<FakeChannel>(native);
    if (observer) observer->OnDataChannel(data_channel_);
    return native;
  }

  scoped_refptr<RTCDataChannel> CreateDataChannel(
      const string label, RTCDataChannelInit* init) override {
    if (refuse_channels) return nullptr;
    auto native = std::make_shared<NativeChannel>();
    native->label = label.std_string();
    return new RefCountedObject<FakeChannel>(native);
  }
  void Close() override {
    Signaling().BlockingCall([this] {
      if (before_close) before_close();
      closed_ = true;
    });
    data_channel_ = nullptr;
  }
  void RegisterRTCPeerConnectionObserver(
      RTCPeerConnectionObserver* o) override {
    observer = o;
  }
  void DeRegisterRTCPeerConnectionObserver() override { observer = nullptr; }
  vector<scoped_refptr<RTCRtpSender>> senders() override {
    if (before_senders) before_senders();
    std::vector<scoped_refptr<RTCRtpSender>> list;
    list.push_back(sender);
    return list;
  }

  int AddStream(scoped_refptr<RTCMediaStream> stream) override { return 0; }
  int RemoveStream(scoped_refptr<RTCMediaStream> stream) override { return 0; }
  scoped_refptr<RTCMediaStream> CreateLocalMediaStream(
      const string id) override {
    return nullptr;
  }
  void CreateOffer(OnSdpCreateSuccess, OnSdpCreateFailure,
                   scoped_refptr<RTCMediaConstraints>) override {}
  void CreateAnswer(OnSdpCreateSuccess, OnSdpCreateFailure,
                    scoped_refptr<RTCMediaConstraints>) override {}
  void RestartIce() override {}
  void SetLocalDescription(const string, const string, OnSetSdpSuccess,
                           OnSetSdpFailure) override {}
  void SetRemoteDescription(const string, const string, OnSetSdpSuccess,
                            OnSetSdpFailure) override {}
  void GetLocalDescription(OnGetSdpSuccess, OnGetSdpFailure) override {}
  void GetRemoteDescription(OnGetSdpSuccess, OnGetSdpFailure) override {}
  void AddCandidate(const string, int, const string) override {}
  vector<scoped_refptr<RTCMediaStream>> local_streams() override {
    return std::vector<scoped_refptr<RTCMediaStream>>();
  }
  vector<scoped_refptr<RTCMediaStream>> remote_streams() override {
    return std::vector<scoped_refptr<RTCMediaStream>>();
  }
  bool GetStats(scoped_refptr<RTCRtpSender>, OnStatsCollectorSuccess,
                OnStatsCollectorFailure) override {
    return false;
  }
  bool GetStats(scoped_refptr<RTCRtpReceiver>, OnStatsCollectorSuccess,
                OnStatsCollectorFailure) override {
    return false;
  }
  void GetStats(OnStatsCollectorSuccess, OnStatsCollectorFailure) override {}
  scoped_refptr<RTCRtpTransceiver> AddTransceiver(
      scoped_refptr<RTCMediaTrack>,
      scoped_refptr<RTCRtpTransceiverInit>) override {
    return nullptr;
  }
  scoped_refptr<RTCRtpTransceiver> AddTransceiver(
      scoped_refptr<RTCMediaTrack>) override {
    return nullptr;
  }
  scoped_refptr<RTCRtpSender> AddTrack(scoped_refptr<RTCMediaTrack>,
                                       const vector<string>) override {
    return nullptr;
  }
  scoped_refptr<RTCRtpTransceiver> AddTransceiver(RTCMediaType) override {
    return nullptr;
  }
  scoped_refptr<RTCRtpTransceiver> AddTransceiver(
      RTCMediaType, scoped_refptr<RTCRtpTransceiverInit>) override {
    return nullptr;
  }
  bool RemoveTrack(scoped_refptr<RTCRtpSender>) override { return false; }
  vector<scoped_refptr<RTCRtpTransceiver>> transceivers() override {
    return sections;
  }
  vector<scoped_refptr<RTCRtpReceiver>> receivers() override {
    return std::vector<scoped_refptr<RTCRtpReceiver>>();
  }
  RTCSignalingState signaling_state() override {
    return RTCSignalingStateStable;
  }
  RTCIceConnectionState ice_connection_state() override {
    return RTCIceConnectionStateNew;
  }
  RTCIceConnectionState standardized_ice_connection_state() override {
    return RTCIceConnectionStateNew;
  }
  RTCPeerConnectionState peer_connection_state() override {
    return RTCPeerConnectionStateNew;
  }
  RTCIceGatheringState ice_gathering_state() override {
    return RTCIceGatheringStateNew;
  }

  RTCPeerConnectionObserver* observer = nullptr;
  bool refuse_channels = false;
  std::function<void()> before_close;
  std::function<void()> before_senders;
  scoped_refptr<FakeSender> sender = new RefCountedObject<FakeSender>();

 private:
  bool closed_ = false;  // signaling thread only
  scoped_refptr<RTCDataChannel> data_channel_;
};

class FakeAudioDevice : public RTCAudioDevice {
 public:
  int16_t PlayoutDevices() override { return 0; }
  int16_t RecordingDevices() override { return 0; }
  int32_t PlayoutDeviceName(uint16_t, char*, char*) override { return -1; }
  int32_t RecordingDeviceName(uint16_t, char*, char*) override { return -1; }
  int32_t SetPlayoutDevice(uint16_t) override { return 0; }
  int32_t SetRecordingDevice(uint16_t) override { return 0; }
  int32_t OnDeviceChange(OnDeviceChangeCallback) override { return 0; }
  int32_t SetMicrophoneVolume(uint32_t) override { return 0; }
  int32_t MicrophoneVolume(uint32_t&) override { return 0; }
  int32_t SetSpeakerVolume(uint32_t) override { return 0; }
  int32_t SpeakerVolume(uint32_t&) override { return 0; }
};

class FakeConstraints : public RTCMediaConstraints {
 public:
  void AddMandatoryConstraint(const string, const string) override {}
  void AddOptionalConstraint(const string, const string) override {}
};

FakePeerConnection* last_connection = nullptr;

// ---- a camera ---------------------------------------------------------------

constexpr uint8_t kRoom = 200;    // what the lens sees
constexpr uint8_t kBlurred = 7;   // what blur_abi_stub.c makes of it
constexpr uint8_t kBlack = 16;

class FakeFrame : public RTCVideoFrame {
 public:
  FakeFrame(int width, int height, int pad, uint8_t luma,
            VideoRotation rotation = kVideoRotation_0)
      : width_(width), height_(height), pad_(pad), rotation_(rotation),
        // The last row ends with the picture, as a cropped buffer's may.
        y_(size_t(StrideY()) * (height - 1) + width, luma),
        u_(size_t(StrideU()) * ((height + 1) / 2 - 1) + (width + 1) / 2, 128),
        v_(u_) {}
  scoped_refptr<RTCVideoFrame> Copy() override { return this; }
  int width() const override { return width_; }
  int height() const override { return height_; }
  VideoRotation rotation() override { return rotation_; }
  const uint8_t* DataY() const override { return y_.data(); }
  const uint8_t* DataU() const override { return u_.data(); }
  const uint8_t* DataV() const override { return v_.data(); }
  int StrideY() const override { return width_ + pad_; }
  int StrideU() const override { return (width_ + 1) / 2 + pad_; }
  int StrideV() const override { return StrideU(); }
  int ConvertToARGB(Type, uint8_t*, int, int, int) override { return 0; }

 private:
  int width_, height_, pad_;
  VideoRotation rotation_;
  std::vector<uint8_t> y_, u_, v_;
};

struct Sent {
  uint8_t luma = 0;
  int width = 0;
  int height = 0;
  int shot = 0;  // the picture it came from
};

class FakeCapturer;

// libwebrtc's VideoCapturer: a frame passes the processors under their lock,
// then every sink (self view, encoders, recorder) gets the one result. It
// outlives the plugin's entry through a sender.
class FakeCamera {
 public:
  void Add(RTCVideoProcessor* processor) {
    std::lock_guard<std::mutex> lock(mutex_);
    processors_.push_back(processor);
  }
  void Remove(RTCVideoProcessor* processor) {
    std::lock_guard<std::mutex> lock(mutex_);
    for (auto it = processors_.begin(); it != processors_.end(); ++it) {
      if (*it == processor) {
        processors_.erase(it);
        return;
      }
    }
  }
  // One picture, on the calling thread.
  void Deliver(scoped_refptr<RTCVideoFrame> frame) {
    const int shot = ++shots;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      for (auto* processor : processors_) {
        frame = processor->Process(frame);
        if (!frame) return;
      }
    }
    Sent one;
    one.luma = frame->DataY()[0];
    one.width = frame->width();
    one.height = frame->height();
    one.shot = shot;
    for (int row = 0; row < one.height; row += one.height - 1) {
      const uint8_t* y = frame->DataY() + size_t(row) * frame->StrideY();
      Check(y[0] == one.luma && y[one.width - 1] == one.luma,
            "a picture of two kinds");
    }
    std::lock_guard<std::mutex> lock(sent_mutex_);
    sent_.push_back(one);
  }
  // A picture from the camera's own thread, done when this returns.
  void Shoot(int width = 64, int height = 48, int pad = 0,
             RTCVideoFrame::VideoRotation rotation =
                 RTCVideoFrame::kVideoRotation_0) {
    std::thread([&] {
      Deliver(new RefCountedObject<FakeFrame>(width, height, pad, kRoom,
                                              rotation));
    }).join();
  }
  std::vector<Sent> TakeSent() {
    std::lock_guard<std::mutex> lock(sent_mutex_);
    return std::move(sent_);
  }
  std::atomic<int> shots{0};

 private:
  std::mutex mutex_;
  std::vector<RTCVideoProcessor*> processors_;
  std::mutex sent_mutex_;
  std::vector<Sent> sent_;
};

int captures_started = 0;
int captures_running = 0;
bool capture_refused = false;
std::function<void()> on_capture_start;

class FakeCapturer : public RTCVideoCapturer {
 public:
  bool StartCapture() override {
    if (on_capture_start) on_capture_start();
    captures_started++;
    if (capture_refused) return false;
    running_ = true;
    captures_running++;
    return true;
  }
  bool CaptureStarted() override { return running_; }
  void StopCapture() override {
    Check(running_, "a stopped camera was stopped again");
    running_ = false;
    captures_running--;
  }

 private:
  bool running_ = false;
};

class FakeVideoDevice : public RTCVideoDevice {
 public:
  uint32_t NumberOfDevices() override { return 1; }
  int32_t GetDeviceName(uint32_t, char* name, uint32_t, char* id, uint32_t,
                        char*, uint32_t) override {
    std::strcpy(name, "Camera");
    std::strcpy(id, "camera-id");
    return 0;
  }
  scoped_refptr<RTCVideoCapturer> Create(const char*, uint32_t, size_t, size_t,
                                         size_t) override {
    return new RefCountedObject<FakeCapturer>();
  }
};

// Kept past the source, as a sender keeps the real one.
std::shared_ptr<FakeCamera> last_camera;
scoped_refptr<FakeVideoTrack> last_video_track;

class FakeVideoSource : public RTCVideoSource {
 public:
  FakeVideoSource() : camera_(std::make_shared<FakeCamera>()) {
    last_camera = camera_;
  }
  void OnCapturedFrame(scoped_refptr<RTCVideoFrame>) override {}
  SourceType GetSourceType() const override { return SourceType::kCustom; }
  void AddProcessor(RTCVideoProcessor* processor) override {
    camera_->Add(processor);
  }
  void RemoveProcessor(RTCVideoProcessor* processor) override {
    camera_->Remove(processor);
  }

 private:
  std::shared_ptr<FakeCamera> camera_;
};

class FakeFactory : public RTCPeerConnectionFactory {
 public:
  bool Initialize() override { return true; }
  bool Terminate() override { return true; }
  scoped_refptr<RTCPeerConnection> Create(
      const RTCConfiguration&, scoped_refptr<RTCMediaConstraints>) override {
    last_connection = new RefCountedObject<FakePeerConnection>();
    return last_connection;
  }
  void Delete(scoped_refptr<RTCPeerConnection>) override {}
  scoped_refptr<RTCAudioDevice> GetAudioDevice() override {
    return new RefCountedObject<FakeAudioDevice>();
  }
  scoped_refptr<RTCAudioProcessing> GetAudioProcessing() override {
    return nullptr;
  }
  scoped_refptr<RTCVideoDevice> GetVideoDevice() override {
    return new RefCountedObject<FakeVideoDevice>();
  }
  scoped_refptr<RTCDesktopDevice> GetDesktopDevice() override {
    return nullptr;
  }
  scoped_refptr<RTCAudioSource> CreateAudioSource(
      const string, RTCAudioSource::SourceType type,
      RTCAudioOptions options) override {
    Check(type == RTCAudioSource::kCustom, "not a custom source");
    last_audio_raw = !options.echo_cancellation && !options.auto_gain_control &&
                     !options.noise_suppression && !options.highpass_filter;
    last_audio_source = new RefCountedObject<FakeAudioSource>();
    return last_audio_source;
  }
  scoped_refptr<RTCVideoSource> CreateVideoSource(
      scoped_refptr<RTCVideoCapturer>, const string,
      scoped_refptr<RTCMediaConstraints>) override {
    return new RefCountedObject<FakeVideoSource>();
  }
  scoped_refptr<RTCVideoSource> CreateCustomVideoSource(
      string, scoped_refptr<RTCMediaConstraints>) override {
    return nullptr;
  }
  scoped_refptr<RTCVideoSource> CreateDesktopSource(
      scoped_refptr<RTCDesktopCapturer>, const string,
      scoped_refptr<RTCMediaConstraints>) override {
    return nullptr;
  }
  scoped_refptr<RTCAudioTrack> CreateAudioTrack(scoped_refptr<RTCAudioSource>,
                                                const string id) override {
    return new RefCountedObject<FakeAudioTrack>(id.std_string());
  }
  scoped_refptr<RTCVideoTrack> CreateVideoTrack(scoped_refptr<RTCVideoSource>,
                                                const string id) override {
    last_video_track = new RefCountedObject<FakeVideoTrack>(id.std_string());
    return last_video_track;
  }
  scoped_refptr<RTCMediaStream> CreateStream(const string id) override {
    return new RefCountedObject<FakeStream>(id.std_string(), nullptr);
  }
  scoped_refptr<RTCRtpCapabilities> GetRtpSenderCapabilities(
      RTCMediaType) override {
    return nullptr;
  }
  scoped_refptr<RTCRtpCapabilities> GetRtpReceiverCapabilities(
      RTCMediaType) override {
    return nullptr;
  }
};

}  // namespace

// ---- libwebrtc's exported functions -----------------------------------------

namespace libwebrtc {

bool LibWebRTC::Initialize() { return true; }
void LibWebRTC::InitializeWithFieldTrials(vector<string>) {}
void LibWebRTC::Terminate() {}
scoped_refptr<RTCPeerConnectionFactory>
LibWebRTC::CreateRTCPeerConnectionFactory() {
  return new RefCountedObject<FakeFactory>();
}
scoped_refptr<RTCVideoFrame> RTCVideoFrame::Create(
    int width, int height, const uint8_t* data_y, int stride_y,
    const uint8_t* data_u, int stride_u, const uint8_t* data_v, int stride_v) {
  // Reads every byte the real copy reads.
  int sum = 0;
  for (int row = 0; row < height; row++) {
    for (int x = 0; x < width; x++) sum += data_y[row * stride_y + x];
  }
  for (int row = 0; row < (height + 1) / 2; row++) {
    for (int x = 0; x < (width + 1) / 2; x++) {
      Check(data_u[row * stride_u + x] == 128 &&
                data_v[row * stride_v + x] == 128,
            "a colour plane from somewhere else");
    }
  }
  Check(sum == width * height * data_y[0], "a picture put together wrongly");
  return new RefCountedObject<FakeFrame>(width, height, 0, data_y[0]);
}
string Helper::CreateRandomUuid() {
  static std::atomic<int> next{0};
  return ("id" + std::to_string(next++)).c_str();
}
// The wrapper keeps ONE sink: each call replaces the one before.
RTCCallbackLoggerMessageHandler g_log_sink;
int g_log_sinks_set = 0;
void LibWebRTCLogging::setLogSink(RTCLoggingSeverity,
                                  RTCCallbackLoggerMessageHandler handler) {
  g_log_sink = handler;
  g_log_sinks_set++;
}
const char* RTCMediaConstraints::kValueTrue = "true";
const char* RTCMediaConstraints::kValueFalse = "false";
scoped_refptr<RTCMediaConstraints> RTCMediaConstraints::Create() {
  return new RefCountedObject<FakeConstraints>();
}
scoped_refptr<KeyProvider> KeyProvider::Create(KeyProviderOptions*) {
  return nullptr;
}
scoped_refptr<RTCFrameCryptor> FrameCryptorFactory::frameCryptorFromRtpSender(
    scoped_refptr<RTCPeerConnectionFactory>, const string,
    scoped_refptr<RTCRtpSender>, FrameCryptorAlgorithm,
    scoped_refptr<KeyProvider>) {
  return nullptr;
}
scoped_refptr<RTCFrameCryptor> FrameCryptorFactory::frameCryptorFromRtpReceiver(
    scoped_refptr<RTCPeerConnectionFactory>, const string,
    scoped_refptr<RTCRtpReceiver>, FrameCryptorAlgorithm,
    scoped_refptr<KeyProvider>) {
  return nullptr;
}
scoped_refptr<EncryptedPacket> EncryptedPacket::Create(vector<uint8_t>,
                                                       vector<uint8_t>,
                                                       uint8_t) {
  return nullptr;
}
scoped_refptr<RTCDataPacketCryptor> RTCDataPacketCryptor::Create(
    scoped_refptr<KeyProvider>, FrameCryptorAlgorithm) {
  return nullptr;
}
scoped_refptr<RTCIceCandidate> RTCIceCandidate::Create(const string,
                                                       const string, int,
                                                       SdpParseError*) {
  return nullptr;
}
scoped_refptr<RTCSessionDescription> RTCSessionDescription::Create(
    const string, const string, SdpParseError*) {
  return nullptr;
}
scoped_refptr<RTCRtpCodecCapability> RTCRtpCodecCapability::Create() {
  return nullptr;
}
scoped_refptr<RTCRtpEncodingParameters> RTCRtpEncodingParameters::Create() {
  return nullptr;
}
scoped_refptr<RTCRtpFecProtection> RTCRtpFecProtection::Create() {
  return nullptr;
}
scoped_refptr<RTCRtpTransceiverInit> RTCRtpTransceiverInit::Create(
    RTCRtpTransceiverDirection, const vector<string>,
    const vector<scoped_refptr<RTCRtpEncodingParameters>>) {
  return nullptr;
}

}  // namespace libwebrtc

#ifdef __linux__
namespace flutter_webrtc_plugin {
}  // namespace flutter_webrtc_plugin

namespace hollow_pulse {
void InitializeRouting() {}
bool EnumerateDevices(std::vector<AudioDevice>*, std::vector<AudioDevice>*) {
  return false;
}
bool SelectDevice(const std::string&, bool) { return false; }
}  // namespace hollow_pulse
#endif

namespace {

// ---- fake engine and the Dart side ------------------------------------------

const flutter::StandardMethodCodec& Codec() {
  return flutter::StandardMethodCodec::GetInstance();
}

struct Entry {
  template <typename T>
  Entry(const char* name, T content) : key(name), value(content) {}
  EncodableValue key;
  EncodableValue value;
};

EncodableMap Map(std::initializer_list<Entry> entries) {
  EncodableMap map;
  for (const auto& entry : entries) map[entry.key] = entry.value;
  return map;
}

// The engine's handler table has no lock and belongs to the platform thread.
// Here it has one, so that the cases judge the plugin's own state, and the
// `handler` case counts the calls the real table would not survive.
class FakeMessenger : public flutter::BinaryMessenger {
 public:
  void Send(const std::string& channel, const uint8_t* message, size_t size,
            flutter::BinaryReply reply) const override {
    Check(std::this_thread::get_id() == kPlatform,
          "an event left the platform thread");
    flutter::MethodResultFunctions<EncodableValue> decode(
        [&](const EncodableValue* event) {
          const EncodableMap map = GetValue<EncodableMap>(*event);
          if (findString(map, "event") == "didOpenDataChannel" && on_channel) {
            on_channel(findString(map, "flutterId"));
          }
          events[channel].push_back(map);
        },
        nullptr, nullptr);
    Codec().DecodeAndProcessResponseEnvelope(message, size, &decode);
  }

  void SetMessageHandler(const std::string& channel,
                         flutter::BinaryMessageHandler handler) override {
    if (std::this_thread::get_id() != kPlatform) off_thread++;
    std::lock_guard<std::mutex> lock(mutex_);
    if (handler) {
      handlers_[channel] = std::move(handler);
    } else {
      handlers_.erase(channel);
    }
  }

  // Dart's EventChannel.listen: false is its MissingPluginException.
  bool Listen(const std::string& channel) {
    flutter::BinaryMessageHandler handler;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      auto it = handlers_.find(channel);
      if (it == handlers_.end()) return false;
      handler = it->second;
    }
    auto message = Codec().EncodeMethodCall(
        MethodCall("listen", std::make_unique<EncodableValue>()));
    handler(message->data(), message->size(), [](const uint8_t*, size_t) {});
    return true;
  }

  size_t HandlersOf(const std::string& prefix) {
    std::lock_guard<std::mutex> lock(mutex_);
    size_t count = 0;
    for (const auto& handler : handlers_) {
      if (handler.first.compare(0, prefix.size(), prefix) == 0) count++;
    }
    return count;
  }

  mutable std::map<std::string, std::vector<EncodableMap>> events;
  std::function<void(const std::string& uuid)> on_channel;
  std::atomic<int> off_thread{0};

 private:
  std::mutex mutex_;
  std::map<std::string, flutter::BinaryMessageHandler> handlers_;
};

class FakeTaskRunner : public TaskRunner {
 public:
  void EnqueueTask(TaskClosure task) override {
    std::lock_guard<std::mutex> lock(mutex_);
    tasks_.push_back(std::move(task));
  }
  size_t Waiting() {
    std::lock_guard<std::mutex> lock(mutex_);
    return tasks_.size();
  }
  void Pump() {
    for (;;) {
      TaskClosure task;
      {
        std::lock_guard<std::mutex> lock(mutex_);
        if (tasks_.empty()) return;
        task = std::move(tasks_.front());
        tasks_.pop_front();
      }
      task();
    }
  }

 private:
  std::mutex mutex_;
  std::deque<TaskClosure> tasks_;
};

struct Outcome {
  std::atomic<bool> answered{false};
  Outcome() = default;
  // The answer is written last, so whoever saw it reads the rest whole.
  Outcome(const Outcome& other)
      : answered(other.answered.load()),
        error(other.error),
        message(other.message),
        value(other.value) {}
  std::string error;
  std::string message;
  EncodableMap value;
};

class ResultProxy : public MethodResultProxy {
 public:
  explicit ResultProxy(std::shared_ptr<Outcome> outcome)
      : outcome_(std::move(outcome)) {}
  void Success() override { outcome_->answered = true; }
  void Success(const EncodableValue& result) override {
    if (TypeIs<EncodableMap>(result)) {
      outcome_->value = GetValue<EncodableMap>(result);
    }
    outcome_->answered = true;
  }
  void Error(const std::string& code, const std::string& message,
             const EncodableValue& details) override {
    outcome_->error = code;
    outcome_->answered = true;
  }
  void Error(const std::string& code, const std::string& message) override {
    outcome_->error = code;
    outcome_->message = message;
    outcome_->answered = true;
  }
  void NotImplemented() override { Error("notImplemented", ""); }

 private:
  std::shared_ptr<Outcome> outcome_;
};

class App : public FlutterWebRTCPlugin {
 public:
  App() : plugin(std::make_unique<FlutterWebRTC>(this)) {}
  BinaryMessenger* messenger() override { return &engine; }
  TextureRegistrar* textures() override { return nullptr; }
  TaskRunner* task_runner() override { return &tasks; }

  Outcome Call(const std::string& method, EncodableMap arguments) {
    auto outcome = std::make_shared<Outcome>();
    MethodCall call(method, std::make_unique<EncodableValue>(arguments));
    plugin->HandleMethodCall(*MethodCallProxy::Create(call),
                             std::make_unique<ResultProxy>(outcome));
    Check(outcome->answered, method + " was not answered");
    return *outcome;
  }

  // A call answered later, from the plugin's worker.
  Outcome CallAndWait(const std::string& method, EncodableMap arguments) {
    auto outcome = std::make_shared<Outcome>();
    MethodCall call(method, std::make_unique<EncodableValue>(arguments));
    plugin->HandleMethodCall(*MethodCallProxy::Create(call),
                             std::make_unique<ResultProxy>(outcome));
    for (int i = 0; i < 5000 && !outcome->answered; i++) {
      tasks.Pump();
      std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    Check(outcome->answered, method + " was not answered");
    return *outcome;
  }

  std::string Connect(FakePeerConnection** connection,
                      EncodableMap constraints = EncodableMap()) {
    const auto made = Call("createPeerConnection",
                           Map({{"configuration", EncodableMap()},
                                {"constraints", constraints}}));
    *connection = last_connection;
    return findString(made.value, "peerConnectionId");
  }

  Outcome CreateChannel(const std::string& pc) {
    return Call("createDataChannel",
                Map({{"peerConnectionId", pc},
                     {"label", "ours"},
                     {"dataChannelDict", Map({{"id", -1},
                                              {"ordered", true},
                                              {"protocol", "sctp"},
                                              {"negotiated", false}})}}));
  }

  Outcome OnChannel(const std::string& method, const std::string& pc,
                    const std::string& channel) {
    return Call(method, Map({{"peerConnectionId", pc},
                             {"dataChannelId", channel},
                             {"type", "text"},
                             {"data", "hello"}}));
  }

  FakeMessenger engine;
  FakeTaskRunner tasks;
  std::unique_ptr<FlutterWebRTC> plugin;
};

std::string PcChannel(const std::string& pc) {
  return "FlutterWebRTC/peerConnectionEvent" + pc;
}

std::string DataChannel(const std::string& pc, const std::string& uuid) {
  return "FlutterWebRTC/dataChannelEvent" + pc + uuid;
}

// ---- cases ------------------------------------------------------------------

void Churn() {
  App app;
  FakePeerConnection* theirs;
  FakePeerConnection* ours;
  const std::string their_pc = app.Connect(&theirs);
  const std::string our_pc = app.Connect(&ours);
  Check(app.engine.Listen(PcChannel(their_pc)), "no connection handler");
  std::vector<std::string> opened;
  app.engine.on_channel = [&](const std::string& uuid) {
    opened.push_back(uuid);
  };
  constexpr int kChannels = 400;
  std::atomic<int> sent{0};
  // Opened and not yet closed by Dart: kept under the cap, so none is refused.
  std::atomic<int> unclosed{0};
  std::thread peer([&] {
    for (int i = 0; i < kChannels; i++) {
      while (unclosed >= 8) std::this_thread::yield();
      unclosed++;
      Signaling().Post([&, i] {
        auto native = theirs->PeerOpens("theirs", i);
        native->Receive("one");
        sent++;
      });
      std::this_thread::yield();
    }
  });
  size_t closed = 0;
  while (closed < kChannels) {
    const auto made = app.CreateChannel(our_pc);
    const std::string uuid = findString(made.value, "flutterId");
    Check(app.OnChannel("dataChannelSend", our_pc, uuid).error.empty(),
          "a send on our channel failed");
    Check(app.OnChannel("dataChannelGetBufferedAmount", our_pc, uuid)
              .error.empty(),
          "no buffered amount");
    app.tasks.Pump();
    for (; closed < opened.size(); closed++) {
      // A copy: a task run in between may grow the vector.
      const std::string peer_uuid = opened[closed];
      Check(app.engine.Listen(DataChannel(their_pc, peer_uuid)),
            "no handler for the peer's channel");
      Check(app.OnChannel("dataChannelSend", their_pc, peer_uuid)
                .error.empty(),
            "a send on the peer's channel failed");
      Check(app.OnChannel("dataChannelClose", their_pc, peer_uuid)
                .error.empty(),
            "closing the peer's channel failed");
      unclosed--;
    }
    Check(app.OnChannel("dataChannelClose", our_pc, uuid).error.empty(),
          "closing our channel failed");
  }
  peer.join();
  Check(sent == kChannels, "the peer opened fewer channels");
}

void Handler() {
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  app.engine.Listen(PcChannel(pc));
  std::string uuid;
  app.engine.on_channel = [&](const std::string& opened) { uuid = opened; };
  Signaling().BlockingCall([&] { connection->PeerOpens("theirs", 1); });
  app.tasks.Pump();
  Check(!uuid.empty(), "Dart never heard of the channel");
  Check(app.engine.HandlersOf(DataChannel(pc, uuid)) == 1, "no handler");
  Check(app.OnChannel("dataChannelClose", pc, uuid).error.empty(),
        "close failed");
  Check(app.engine.HandlersOf(DataChannel(pc, uuid)) == 0,
        "the closed channel kept its handler");
  Check(app.engine.off_thread == 0,
        "a message handler changed off the platform thread");
}

void First(bool listening_early) {
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  if (listening_early) app.engine.Listen(PcChannel(pc));
  std::string uuid;
  app.engine.on_channel = [&](const std::string& opened) {
    uuid = opened;
    Check(app.engine.HandlersOf(DataChannel(pc, uuid)) == 1,
          "Dart hears of a channel it cannot listen to yet");
  };
  std::shared_ptr<NativeChannel> native;
  Signaling().BlockingCall([&] {
    native = connection->PeerOpens("theirs", 1);
    native->SetState(RTCDataChannelOpen);
    native->Receive("one");
    native->Receive("two");
  });
  if (!listening_early) app.engine.Listen(PcChannel(pc));
  app.tasks.Pump();
  Check(!uuid.empty(), "Dart never heard of the channel");
  Signaling().BlockingCall([&] { native->Receive("three"); });
  Check(app.engine.Listen(DataChannel(pc, uuid)), "Dart cannot listen");
  Signaling().BlockingCall([&] { native->Receive("four"); });
  app.tasks.Pump();
  std::string got;
  for (const auto& event : app.engine.events[DataChannel(pc, uuid)]) {
    got += findString(event, "state") + findString(event, "data") + " ";
  }
  Check(got == "open one two three four ", "Dart got: " + got);
}

void Refused() {
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  connection->refuse_channels = true;
  Check(app.CreateChannel(pc).error == "createDataChannelFailed",
        "a refused channel is not an error");
  Check(app.engine.HandlersOf("FlutterWebRTC/dataChannelEvent") == 0,
        "a refused channel left a handler");
  connection->refuse_channels = false;
  Check(app.CreateChannel(pc).error.empty(), "the next channel failed too");
}

void Leftover() {
  const std::string handlers = "FlutterWebRTC/dataChannelEvent";
  App app;
  FakePeerConnection* connection;
  FakePeerConnection* other;
  const std::string pc = app.Connect(&connection);
  const std::string other_pc = app.Connect(&other);
  const std::string kept =
      findString(app.CreateChannel(other_pc).value, "flutterId");
  std::vector<std::shared_ptr<NativeChannel>> natives;
  std::vector<std::string> opened;
  app.engine.Listen(PcChannel(pc));
  app.engine.on_channel = [&](const std::string& uuid) {
    opened.push_back(uuid);
  };
  Signaling().BlockingCall([&] {
    for (int i = 0; i < 3; i++) {
      natives.push_back(connection->PeerOpens("theirs", i));
    }
  });
  app.tasks.Pump();
  Check(opened.size() == 3 && app.engine.HandlersOf(handlers) == 4,
        "the channels did not open");
  // Someone else may hold a channel: its observer must still be detached.
  scoped_refptr<RTCDataChannel> held = app.plugin->DataChannelForId(opened[0]);
  // What Dart does: it knows the last channel only.
  app.OnChannel("dataChannelClose", pc, opened[2]);
  app.Call("peerConnectionClose", Map({{"peerConnectionId", pc}}));
  app.Call("peerConnectionDispose", Map({{"peerConnectionId", pc}}));
  Check(app.engine.HandlersOf(handlers) == 1,
        "a channel outlived its connection");
  Signaling().BlockingCall([&] {
    for (auto& native : natives) native->Receive("late");
  });
  held = nullptr;
  Check(live_channels == 1, "libwebrtc's channels outlived the connection");
  Check(app.OnChannel("dataChannelSend", other_pc, kept).error.empty(),
        "another connection lost its channel");

  // Disposed without a close, with a channel still on its way to Dart.
  std::shared_ptr<NativeChannel> late;
  other->before_close = [&] {
    late = other->PeerOpens("theirs", 9);
    held = late->wrapper;
  };
  app.Call("peerConnectionDispose", Map({{"peerConnectionId", other_pc}}));
  app.tasks.Pump();
  Signaling().BlockingCall([&] { late->Receive("late"); });
  held = nullptr;
  Check(app.engine.HandlersOf(handlers) == 0,
        "a channel arrived after its connection was disposed");
  Check(live_channels == 0, "a channel leaked");
}

void Cap() {
  const std::string handlers = "FlutterWebRTC/dataChannelEvent";
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  const std::string ours = findString(app.CreateChannel(pc).value, "flutterId");
  app.engine.Listen(PcChannel(pc));
  std::vector<std::string> opened;
  app.engine.on_channel = [&](const std::string& uuid) {
    opened.push_back(uuid);
  };
  std::vector<std::shared_ptr<NativeChannel>> natives;
  Signaling().BlockingCall([&] {
    for (int i = 0; i < 41; i++) {
      natives.push_back(connection->PeerOpens("theirs", i));
    }
  });
  app.tasks.Pump();
  Check(opened.size() == 15,
        "a peer that opened 41 channels beside ours left " +
            std::to_string(opened.size()) + " announced");
  Check(app.engine.HandlersOf(handlers) == 16, "a refused channel has a handler");
  size_t detached = 0;
  Signaling().BlockingCall([&] {
    for (size_t i = 15; i < natives.size(); i++) {
      if (natives[i]->wrapper == nullptr) detached++;
    }
  });
  Check(detached == natives.size() - 15, "a refused channel was not closed");
  // Dart closes one: the peer's next channel is let in.
  Check(app.OnChannel("dataChannelClose", pc, opened[0]).error.empty(),
        "close failed");
  Signaling().BlockingCall([&] { connection->PeerOpens("theirs", 99); });
  app.tasks.Pump();
  Check(opened.size() == 16, "a closed channel made no room");
  Check(app.OnChannel("dataChannelSend", pc, ours).error.empty(),
        "our own channel went");
}

void Disposed() {
  App app;
  const int alive = connections_alive;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  app.engine.Listen(PcChannel(pc));
  std::vector<std::string> opened;
  app.engine.on_channel = [&](const std::string& uuid) {
    opened.push_back(uuid);
  };
  // Opened, then closed and disposed before its task runs: the order Dart uses.
  std::shared_ptr<NativeChannel> native;
  Signaling().BlockingCall([&] { native = connection->PeerOpens("theirs", 1); });
  app.Call("peerConnectionClose", Map({{"peerConnectionId", pc}}));
  Check(app.engine.HandlersOf(PcChannel(pc)) == 1,
        "close took the handler Dart still cancels");
  // Someone else may still hold the wrapper: it must name no freed observer.
  scoped_refptr<RTCPeerConnection> held = connection;
  app.Call("peerConnectionDispose", Map({{"peerConnectionId", pc}}));
  Check(app.engine.HandlersOf(PcChannel(pc)) == 0,
        "a disposed connection kept its observer");
  Check(connection->observer == nullptr,
        "the wrapper still points at the freed observer");
  held = nullptr;
  app.tasks.Pump();
  Check(opened.empty(), "Dart heard of a channel of a disposed connection");
  Check(app.engine.HandlersOf("FlutterWebRTC/dataChannelEvent") == 0,
        "a channel arrived after its connection was disposed");
  Signaling().BlockingCall([&] { native->Receive("late"); });
  Check(live_channels == 0, "a channel leaked");
  Check(connections_alive == alive, "the closed connection was never let go");
}

void Streams() {
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  std::atomic<bool> done{false};
  std::thread peer([&] {
    for (int i = 0; i < 400; i++) {
      Signaling().BlockingCall([&, i] {
        connection->observer->OnAddStream(new RefCountedObject<FakeStream>(
            "stream" + std::to_string(i), nullptr));
      });
    }
    done = true;
  });
  while (!done) {
    app.plugin->MediaStreamForId("stream7", pc);
    app.Call("mediaStreamTrackSetEnable",
             Map({{"trackId", "unknown"}, {"enabled", true}}));
    app.tasks.Pump();
  }
  peer.join();
  Check(app.plugin->MediaStreamForId("stream399", pc) != nullptr,
        "the last stream is missing");
}

void Track() {
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  auto add_stream = [&](const std::string& track) {
    Signaling().BlockingCall([&] {
      connection->observer->OnAddStream(new RefCountedObject<FakeStream>(
          "stream", scoped_refptr<RTCVideoTrack>(
                        new RefCountedObject<FakeVideoTrack>(track))));
    });
  };
  for (const char* method : {"rtpSenderReplaceTrack", "rtpSenderSetTrack"}) {
    add_stream("theirs");
    connection->before_senders = [&] { add_stream("replaced"); };
    Check(app.Call(method, Map({{"peerConnectionId", pc},
                                {"trackId", "theirs"},
                                {"rtpSenderId", "sender"}}))
              .error.empty(),
          std::string(method) + " failed");
    Check(connection->sender->sent == "theirs", "another track was sent");
  }
}

}  // namespace

// WebRtcNativeLog.start() listens and sends setLogSeverity on a raw channel
// before any other call; the first WebRTC.invokeMethod then sends initialize
// with the listener's default severity "none".
void LogSink() {
  App app;
  Check(app.engine.Listen("FlutterWebRTC.Event"), "no event channel handler");
  const auto set = app.Call("setLogSeverity", Map({{"severity", "warning"}}));
  Check(set.error.empty(), "setLogSeverity failed");
  app.Call("initialize",
           Map({{"options", Map({{"logSeverity", "none"}})}}));
  FakePeerConnection* pc;
  app.Connect(&pc);
  Check(g_log_sink != nullptr, "no log sink installed");
  g_log_sink("probe warning");
  app.tasks.Pump();
  bool heard = false;
  for (const auto& e : app.engine.events["FlutterWebRTC.Event"]) {
    if (findString(e, "event") == "onLogData" &&
        findString(e, "data") == "probe warning") {
      heard = true;
    }
  }
  Check(heard, "a libwebrtc warning never reached Dart (sinks set: " +
                   std::to_string(g_log_sinks_set) + ")");
}

void ShareMute() {
  App app;
  const auto hear = [&](EncodableMap constraints) {
    FakePeerConnection* connection;
    const std::string pc = app.Connect(&connection, constraints);
    app.engine.Listen(PcChannel(pc));
    scoped_refptr<FakeAudioTrack> track =
        new RefCountedObject<FakeAudioTrack>("theirs");
    app.tasks.Pump();
    track->on_volume = [&] {
      Check(app.tasks.Waiting() == 0, "Dart was told before the mute");
    };
    Signaling().BlockingCall([&] {
      connection->observer->OnTrack(new RefCountedObject<FakeTransceiver>(
          new RefCountedObject<FakeReceiver>(track)));
      // Still inside WebRTC's callback: no event can have run yet.
      const std::vector<double> want =
          findBoolean(constraints, "hollowShare") ? std::vector<double>{0.0}
                                                  : std::vector<double>();
      Check(track->volumes == want,
            findBoolean(constraints, "hollowShare")
                ? "share audio reached Dart before it was muted"
                : "a voice connection's audio was touched");
    });
    app.tasks.Pump();
    Check(app.engine.events[PcChannel(pc)].size() == 1, "no onTrack event");
    // The peer takes its audio away and brings it back.
    Signaling().BlockingCall([&] {
      connection->observer->OnTrack(new RefCountedObject<FakeTransceiver>(
          new RefCountedObject<FakeReceiver>(track)));
      Check(track->volumes.size() ==
                (findBoolean(constraints, "hollowShare") ? 2u : 0u),
            "audio that came back was not muted again");
    });
  };
  hear(Map({{"hollowShare", true}}));
  hear(Map({{"mandatory", EncodableMap()}, {"hollowShare", true}}));
  hear(EncodableMap());
  hear(Map({{"hollowShare", false}}));
  // A share's own picture arrives on the same connection.
  FakePeerConnection* connection;
  app.Connect(&connection, Map({{"hollowShare", true}}));
  Signaling().BlockingCall([&] {
    connection->observer->OnTrack(new RefCountedObject<FakeTransceiver>(
        new RefCountedObject<FakeReceiver>(scoped_refptr<RTCMediaTrack>(
            new RefCountedObject<FakeVideoTrack>("picture")))));
  });
}

// The app names a sender once this answers, so the zero must be in the engine
// by then, and a section it cannot find must not pass for a silent one.
void Silence() {
  App app;
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  const auto section = [&](const std::string& mid,
                           scoped_refptr<RTCMediaTrack> track) {
    connection->sections.push_back(new RefCountedObject<FakeTransceiver>(
        new RefCountedObject<FakeReceiver>(track), mid));
  };
  scoped_refptr<FakeAudioTrack> a = new RefCountedObject<FakeAudioTrack>("a");
  scoped_refptr<FakeAudioTrack> b = new RefCountedObject<FakeAudioTrack>("b");
  section("0", a);
  section("1", scoped_refptr<RTCMediaTrack>(
                   new RefCountedObject<FakeVideoTrack>("picture")));
  section("2", b);
  const auto call = [&](std::vector<std::string> mids, const std::string& id) {
    EncodableList list;
    for (const auto& mid : mids) list.push_back(EncodableValue(mid));
    return Map({{"peerConnectionId", id}, {"mids", list}});
  };

  // An engine slow to take it: the answer waits.
  auto outcome = std::make_shared<Outcome>();
  std::atomic<bool> landed{false};
  a->on_volume = [&] {
    std::this_thread::sleep_for(std::chrono::milliseconds(50));
    app.tasks.Pump();
    Check(!outcome->answered, "answered before the volume landed");
    landed = true;
  };
  MethodCall method("silenceReceivers",
                    std::make_unique<EncodableValue>(call({"0"}, pc)));
  app.plugin->HandleMethodCall(*MethodCallProxy::Create(method),
                               std::make_unique<ResultProxy>(outcome));
  Check(!outcome->answered, "answered while the volume was still queued");
  for (int i = 0; i < 5000 && !outcome->answered; i++) {
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
    if (landed) app.tasks.Pump();
  }
  Check(outcome->answered && outcome->error.empty(), "not answered");
  a->on_volume = nullptr;
  Signaling().BlockingCall([&] {
    Check(a->volumes == std::vector<double>{0.0}, "the section kept playing");
    Check(b->volumes.empty(), "a section nobody named was touched");
  });

  Check(app.CallAndWait("silenceReceivers", call({"0", "2"}, pc)).error.empty(),
        "two sections were refused");
  Signaling().BlockingCall([&] {
    Check(a->volumes.size() == 2 && b->volumes == std::vector<double>{0.0},
          "one of two sections kept playing");
  });

  for (const auto& refused :
       {call({"0", "9"}, pc), call({"1"}, pc), call({"0"}, "gone")}) {
    Check(!app.CallAndWait("silenceReceivers", refused).error.empty(),
          "a section that is not there passed for silent");
  }
}

// ---- share-audio tracks -----------------------------------------------------

struct HelperStub {
  int value;
  std::string facts;
  EncodableMap source;
};

HelperStub MakeHelper(int value, bool deaf = false, bool paced = false) {
  const char* exe = std::getenv("SHARE_HELPER");
  Check(exe != nullptr, "SHARE_HELPER is not set");
  HelperStub h;
  h.value = value;
  h.facts = std::string(exe) + ".facts" + std::to_string(getpid()) + "-" +
            std::to_string(value);
  EncodableList args{EncodableValue(std::to_string(value)),
                     EncodableValue(h.facts)};
  if (deaf) args.push_back(EncodableValue("deaf"));
  if (paced) {
    args.push_back(EncodableValue("late"));
    args.push_back(EncodableValue("pace=100"));
  }
  h.source = Map({{"exe", std::string(exe)}, {"args", args}});
  return h;
}

// The helper's process id once it wrote it, and the descriptors it inherited.
long PidOf(const HelperStub& h, int* extra = nullptr) {
  for (int i = 0; i < 5000; i++) {
    std::ifstream in(h.facts);
    long pid = 0;
    int fds = -1;
    if (in >> pid >> fds) {
      if (extra) *extra = fds;
      return pid;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  Check(false, "the helper never started");
  return 0;
}

bool Alive(long pid) { return kill(static_cast<pid_t>(pid), 0) == 0; }

void AwaitFrames(int value) {
  const int from = last_audio_source->Got(value);
  for (int i = 0; i < 5000; i++) {
    if (last_audio_source->Got(value) >= from + 5) return;
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  Check(false, "no audio from source " + std::to_string(value));
}

std::string CreateShare(App& app, const HelperStub& h) {
  const auto made = app.CallAndWait("createShareAudioTrack", h.source);
  Check(made.error.empty(), "createShareAudioTrack: " + made.error);
  Check(findBoolean(made.value, "started"), "the helper did not start");
  Check(last_audio_raw, "the share's audio goes through voice processing");
  const std::string id = findString(made.value, "trackId");
  Check(app.plugin->MediaTrackForId(id) != nullptr,
        "the track cannot be added to a connection");
  return id;
}

Outcome SetSource(App& app, const std::string& id, const HelperStub* h) {
  EncodableMap args = Map({{"trackId", id}});
  if (h) args[EncodableValue("source")] = EncodableValue(h->source);
  return app.CallAndWait("setShareAudioSource", args);
}

void ShareSwitch() {
  App app;
  // A descriptor some library left open to every child.
  int careless[2];
  Check(pipe(careless) == 0, "no pipe");
  const HelperStub one = MakeHelper(11), two = MakeHelper(22),
                   three = MakeHelper(33);
  const std::string id = CreateShare(app, one);
  auto source = last_audio_source;
  AwaitFrames(11);
  int extra = -1;
  long old_pid = PidOf(one, &extra);
  Check(extra == 0, "the helper inherited " + std::to_string(extra) +
                        " of our descriptors");
  int old_value = 11;
  for (const HelperStub* next : {&two, &three}) {
    Check(SetSource(app, id, nullptr).error.empty(), "stopping failed");
    Check(!Alive(old_pid), "answered before the old helper was gone");
    const int late = source->Got(old_value);
    std::this_thread::sleep_for(std::chrono::milliseconds(50));
    Check(source->Got(old_value) == late, "the old source still speaks");
    const auto started = SetSource(app, id, next);
    Check(findBoolean(started.value, "started"), "the new helper did not start");
    AwaitFrames(next->value);
    old_pid = PidOf(*next);
    old_value = next->value;
  }
  Check(source.get() == last_audio_source.get(), "a switch made a new track");
  // Straight from one to the other: the old one still goes first.
  const HelperStub four = MakeHelper(44);
  Check(findBoolean(SetSource(app, id, &four).value, "started"), "no start");
  Check(!Alive(old_pid), "two helpers feed one track");
  AwaitFrames(44);
  const long pid = PidOf(four);
  const auto gone =
      app.CallAndWait("disposeShareAudioTrack", Map({{"trackId", id}}));
  Check(findBoolean(gone.value, "disposed"), "not disposed");
  Check(!Alive(pid), "a disposed track kept its helper");
  Check(app.plugin->MediaTrackForId(id) == nullptr, "the track is still there");
  Check(SetSource(app, id, &four).error == "shareAudioTrackNotFound",
        "a disposed track took a source");
  Check(app.CallAndWait("disposeShareAudioTrack", Map({{"trackId", id}}))
                .error == "shareAudioTrackNotFound",
        "a second dispose found the track");
}

// Whatever its source does, the track is handed as much sound as time passed,
// and nothing once it is disposed.
void SharePace() {
  App app;
  const HelperStub one = MakeHelper(11, false, true),
                   two = MakeHelper(22, false, true);
  const auto from = std::chrono::steady_clock::now();
  const std::string id = CreateShare(app, one);
  auto source = last_audio_source;
  const auto in_step = [&](const std::string& when) {
    const long ms = static_cast<long>(
        std::chrono::duration_cast<std::chrono::milliseconds>(
            std::chrono::steady_clock::now() - from).count());
    const long ahead = source->Total() * 10L - ms;
    Check(ahead > -80 && ahead < 80,
          when + ": the sound is " + std::to_string(ahead) + " ms ahead");
  };
  AwaitFrames(11);
  std::this_thread::sleep_for(std::chrono::milliseconds(300));
  in_step("with a helper");
  for (const HelperStub* next : {&two, &one, &two, &one}) {
    std::this_thread::sleep_for(std::chrono::milliseconds(1100));
    Check(findBoolean(SetSource(app, id, next).value, "started"), "no start");
    AwaitFrames(next->value);
  }
  in_step("after quick changes");
  Check(SetSource(app, id, nullptr).error.empty(), "stopping failed");
  std::this_thread::sleep_for(std::chrono::milliseconds(600));
  in_step("between two sources");
  Check(findBoolean(SetSource(app, id, &two).value, "started"), "no start");
  AwaitFrames(22);
  std::this_thread::sleep_for(std::chrono::milliseconds(300));
  in_step("with the new source");
  kill(static_cast<pid_t>(PidOf(two)), SIGKILL);
  std::this_thread::sleep_for(std::chrono::milliseconds(600));
  in_step("after its helper died");
  app.CallAndWait("disposeShareAudioTrack", Map({{"trackId", id}}));
  const int late = source->Total();
  std::this_thread::sleep_for(std::chrono::milliseconds(60));
  Check(source->Total() == late, "a disposed track goes on with silence");
}

void ShareSlot() {
  App app;
  const HelperStub h = MakeHelper(11);
  const std::string id = CreateShare(app, h);
  AwaitFrames(11);
  const long pid = PidOf(h);
  app.plugin->flutter_webrtc_plugin::FlutterScreenCapture::
      CleanupNativeCapturersForStream("some capture");
  const auto stream = app.Call("createLocalMediaStream", EncodableMap());
  app.CallAndWait("streamDispose",
                  Map({{"streamId", findString(stream.value, "streamId")}}));
  app.CallAndWait("trackDispose", Map({{"trackId", "a capture's track"}}));
  app.tasks.Pump();
  AwaitFrames(11);
  Check(Alive(pid) && app.plugin->MediaTrackForId(id) != nullptr,
        "a capture's end took the share audio with it");
  // Dart stopping the track itself is a dispose, never half of one.
  app.CallAndWait("trackDispose", Map({{"trackId", id}}));
  Check(!Alive(pid), "a stopped track kept its helper");
  Check(SetSource(app, id, nullptr).error == "shareAudioTrackNotFound",
        "a stopped track is still held");
}

void ShareInUse() {
  App app;
  const HelperStub h = MakeHelper(11);
  const std::string id = CreateShare(app, h);
  auto source = last_audio_source;
  AwaitFrames(11);
  FakePeerConnection* connection;
  const std::string pc = app.Connect(&connection);
  connection->sender->holds = app.plugin->MediaTrackForId(id);
  const auto refused =
      app.CallAndWait("disposeShareAudioTrack", Map({{"trackId", id}}));
  Check(refused.error.empty() && !findBoolean(refused.value, "disposed"),
        "disposed under a sender");
  Check(app.plugin->MediaTrackForId(id) != nullptr, "the track went anyway");
  const int late = source->Got(11);
  std::this_thread::sleep_for(std::chrono::milliseconds(50));
  Check(source->Got(11) == late && !Alive(PidOf(h)),
        "a refused dispose kept capturing");
  const int total = source->Total();
  std::this_thread::sleep_for(std::chrono::milliseconds(400));
  Check(source->Total() == total, "an ended share goes on with silence");
  app.Call("peerConnectionClose", Map({{"peerConnectionId", pc}}));
  const auto gone =
      app.CallAndWait("disposeShareAudioTrack", Map({{"trackId", id}}));
  Check(findBoolean(gone.value, "disposed"),
        "a closed connection still holds the track");
}

void ShareWedged() {
  App app;
  const HelperStub deaf = MakeHelper(11, true);
  const std::string id = CreateShare(app, deaf);
  AwaitFrames(11);
  const long pid = PidOf(deaf);
  const auto from = std::chrono::steady_clock::now();
  Check(SetSource(app, id, nullptr).error.empty(), "stopping failed");
  const auto took = std::chrono::steady_clock::now() - from;
  Check(!Alive(pid), "a wedged helper lives on");
  Check(took < std::chrono::seconds(4), "a wedged helper held the stop");
}

void ShareMissing() {
  App app;
  const auto made = app.CallAndWait(
      "createShareAudioTrack",
      Map({{"exe", "/nowhere/no_such_helper"}, {"args", EncodableList()}}));
  Check(made.error.empty() && !findBoolean(made.value, "started"),
        "a missing helper reads as started");
  const std::string id = findString(made.value, "trackId");
  const HelperStub h = MakeHelper(11);
  Check(findBoolean(SetSource(app, id, &h).value, "started"), "no start");
  AwaitFrames(11);
  // A helper that dies by itself is silence, and the next one still starts.
  kill(static_cast<pid_t>(PidOf(h)), SIGKILL);
  std::this_thread::sleep_for(std::chrono::milliseconds(50));
  const HelperStub next = MakeHelper(22);
  Check(findBoolean(SetSource(app, id, &next).value, "started"), "no restart");
  AwaitFrames(22);
}

void ShareQuits() {
  App app;
  Check(app.engine.Listen("FlutterWebRTC.Event"), "no event channel handler");
  // Waits for the runs that ended by themselves, as Dart hears of them.
  const auto ended = [&app](const std::string& id, size_t want) {
    std::vector<int> runs;
    for (int i = 0; i < 5000; i++) {
      app.tasks.Pump();
      runs.clear();
      for (const auto& e : app.engine.events["FlutterWebRTC.Event"]) {
        if (findString(e, "event") != "shareAudioEnded") continue;
        Check(findString(e, "trackId") == id, "another track's end");
        runs.push_back(findInt(e, "run"));
      }
      if (runs.size() >= want && want > 0) break;
      std::this_thread::sleep_for(std::chrono::milliseconds(1));
      if (want == 0 && i >= 50) break;
    }
    return runs;
  };
  const HelperStub one = MakeHelper(11);
  const auto made = app.CallAndWait("createShareAudioTrack", one.source);
  const std::string id = findString(made.value, "trackId");
  Check(findInt(made.value, "run") == 1, "the first helper is not run 1");
  AwaitFrames(11);
  HelperStub two = MakeHelper(22);
  auto args = findList(two.source, "args");
  args.push_back(EncodableValue("says"));
  two.source[EncodableValue("args")] = EncodableValue(args);
  Check(findInt(SetSource(app, id, &two).value, "run") == 2, "not run 2");
  AwaitFrames(22);
  Check(ended(id, 0).empty(), "a helper we stopped reads as one that quit");
  bool said = false;
  for (const auto& e : app.engine.events["FlutterWebRTC.Event"]) {
    said |= findString(e, "event") == "shareAudioLog" &&
            findString(e, "trackId") == id &&
            findString(e, "line") == "[PIPE] first";
  }
  Check(said, "what the helper said never reached Dart");
  kill(static_cast<pid_t>(PidOf(two)), SIGKILL);
  Check(ended(id, 1) == std::vector<int>{2}, "Dart never heard that it quit");
  Check(findInt(SetSource(app, id, nullptr).value, "run") == 2,
        "stopping counted as a helper");
  Check(ended(id, 0) == std::vector<int>{2}, "one end was told twice");
}

void ShareGone() {
  long first, second;
  {
    App app;
    const HelperStub one = MakeHelper(11), two = MakeHelper(22);
    CreateShare(app, one);
    first = PidOf(one);
    // A Dart hot restart: the new isolate's first call.
    app.Call("initialize", Map({{"options", EncodableMap()}}));
    for (int i = 0; i < 3000 && Alive(first); i++) {
      std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    Check(!Alive(first), "a helper outlived the Dart that started it");
    CreateShare(app, two);
    second = PidOf(two);
    AwaitFrames(22);
  }
  Check(!Alive(second), "a helper outlived the plugin");
}

// ---- the camera's background blur --------------------------------------------

struct Stub {
  Stub() {
    void* core = dlopen("libhollow_core.so", RTLD_NOW | RTLD_LOCAL);
    Check(core != nullptr, "no stub library");
    set = reinterpret_cast<StubSetFn>(dlsym(core, "stub_set"));
    read = reinterpret_cast<StubSeenFn>(dlsym(core, "stub_seen"));
  }
  StubSeen Seen() const {
    StubSeen now;
    read(&now);
    return now;
  }
  // No call the ABI forbids, whatever the case did.
  void Clean() const {
    const StubSeen now = Seen();
    Check(now.stale == 0, "a freed filter was used again");
    Check(now.bad == 0, "a picture broke the ABI's rules");
    Check(now.freed_busy == 0, "a filter was freed under its picture");
  }
  StubSetFn set;
  StubSeenFn read;
};

struct Camera {
  std::string error;
  std::string message;
  std::string id;
  EncodableMap settings;
  std::shared_ptr<FakeCamera> lens;
};

Camera OpenCamera(App& app, EncodableMap video) {
  last_camera = nullptr;
  const Outcome made = app.Call("getUserMedia", Map({{"constraints",
      Map({{"audio", false}, {"video", video}})}}));
  Camera camera;
  camera.error = made.error;
  camera.message = made.message;
  if (!made.error.empty()) return camera;
  const EncodableList tracks = findList(made.value, "videoTracks");
  if (tracks.empty()) return camera;
  const EncodableMap track = GetValue<EncodableMap>(tracks[0]);
  camera.id = findString(track, "id");
  camera.settings = findMap(track, "settings");
  camera.lens = last_camera;
  return camera;
}

Camera OpenBlur(App& app, bool on) {
  return OpenCamera(app, Map({{"backgroundBlur", on}}));
}

Outcome SetBlur(App& app, const std::string& id, bool on) {
  const Outcome answer =
      app.Call("cameraBlurSet", Map({{"trackId", id}, {"on", on}}));
  if (answer.error.empty()) {
    Check(answer.value.count(EncodableValue("on")) == 1 &&
              findBoolean(answer.value, "on") == on,
          "the answer names the other state");
  }
  return answer;
}

EncodableMap BlurStats(App& app, const std::string& id) {
  const Outcome answer = app.Call("cameraBlurStats", Map({{"trackId", id}}));
  Check(answer.error.empty(), "no stats: " + answer.error);
  for (const char* key : {"level", "trouble", "wants30", "width", "height",
                          "sent", "held", "msSinceSent"}) {
    const auto it = answer.value.find(EncodableValue(key));
    Check(it != answer.value.end() && (TypeIs<int32_t>(it->second) ||
                                       TypeIs<int64_t>(it->second)),
          std::string("stats without a number for ") + key);
  }
  Check(TypeIs<bool>(answer.value.at(EncodableValue("on"))), "stats: on");
  Check(TypeIs<double>(answer.value.at(EncodableValue("msAverage"))),
        "stats: msAverage");
  return answer.value;
}

int64_t Stat(App& app, const std::string& id, const char* key) {
  return findLongInt(BlurStats(app, id), key);
}

void OnlySent(const Camera& camera, size_t count, uint8_t luma,
              const std::string& when) {
  const auto sent = camera.lens->TakeSent();
  for (const Sent& one : sent) {
    Check(one.luma == luma, when + ": luma " + std::to_string(one.luma));
  }
  Check(sent.size() == count, when + ": " + std::to_string(sent.size()) +
                                  " pictures left");
}

void BlurAbsent() {
  Stub stub;
  App app;
  Camera camera = OpenCamera(app, Map({{"frameRate", 30}}));
  Check(stub.Seen().created == 0, "a filter nobody asked for");
  Check(camera.settings.count(EncodableValue("backgroundBlur")) == 0,
        "an answer about blur nobody asked for");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "a camera without the key");
  Check(BlurStats(app, camera.id).at(EncodableValue("on")) ==
                EncodableValue(false) &&
            Stat(app, camera.id, "sent") == 1 &&
            Stat(app, camera.id, "level") == 0,
        "stats of a camera without the key");
  Check(SetBlur(app, camera.id, false).error.empty(), "off without a filter");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "off without a filter");
  // The person asked for blur and this camera cannot: nothing leaves.
  Check(SetBlur(app, camera.id, true).error == "blur_unavailable",
        "on without a filter");
  camera.lens->Shoot();
  OnlySent(camera, 0, 0, "on without a filter");
  Check(Stat(app, camera.id, "held") == 1, "the held picture is not counted");
  Check(SetBlur(app, camera.id, false).error.empty(), "off again");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "off again");

  // `video: true` opens a camera too, with nowhere to name the key.
  const Outcome bare = app.Call("getUserMedia", Map({{"constraints",
      Map({{"audio", false}, {"video", true}})}}));
  const std::string bare_id = findString(
      GetValue<EncodableMap>(findList(bare.value, "videoTracks").at(0)), "id");
  Check(SetBlur(app, bare_id, true).error == "blur_unavailable", "bare: on");
  last_camera->Shoot();
  Check(last_camera->TakeSent().empty(), "bare: a clear picture after ON");
  Check(stub.Seen().created == 0, "a filter nobody asked for");

  Check(SetBlur(app, "nobody", true).error == "blur_unavailable", "no track");
  Check(SetBlur(app, "nobody", false).error == "blur_unavailable", "no track");
  Check(app.Call("cameraBlurStats", Map({{"trackId", "nobody"}})).error ==
            "blur_unavailable", "stats of no track");

  // A wish nobody can read is a wish for blur.
  Camera odd = OpenCamera(app, Map({{"backgroundBlur", "no"}}));
  Check(findBoolean(odd.settings, "backgroundBlur"), "an odd wish read as off");
  odd.lens->Shoot();
  OnlySent(odd, 1, kBlurred, "an odd wish");
  SetBlur(app, odd.id, false);
  Check(app.Call("cameraBlurSet", Map({{"trackId", odd.id}, {"on", 0}}))
            .error.empty(), "an odd switch");
  odd.lens->Shoot();
  OnlySent(odd, 1, kBlurred, "an odd switch");
}

void BlurOn() {
  Stub stub;
  App app;
  int made_before = -1;
  on_capture_start = [&] { made_before = stub.Seen().created; };
  Camera camera = OpenBlur(app, true);
  Check(made_before == 1, "the capture started before its filter existed");
  Check(findBoolean(camera.settings, "backgroundBlur"), "the answer says off");
  Check(BlurStats(app, camera.id).at(EncodableValue("on")) ==
            EncodableValue(true), "stats say off");
  Check(Stat(app, camera.id, "msSinceSent") == -1, "sent before the first");
  for (int i = 0; i < 5; i++) camera.lens->Shoot();
  OnlySent(camera, 5, kBlurred, "blur on");
  Check(Stat(app, camera.id, "sent") == 5 && Stat(app, camera.id, "held") == 0,
        "wrong counts");
  Check(Stat(app, camera.id, "width") == 64 &&
            Stat(app, camera.id, "height") == 48, "wrong size");
  Check(Stat(app, camera.id, "level") == 2 &&
            Stat(app, camera.id, "trouble") == 1 &&
            Stat(app, camera.id, "wants30") == 1, "the filter's own stats");
  Check(BlurStats(app, camera.id).at(EncodableValue("msAverage")) ==
            EncodableValue(4.5), "the filter's own time");
  const int64_t since = Stat(app, camera.id, "msSinceSent");
  Check(since >= 0 && since < 5000, "msSinceSent");

  // A second camera, off, does not share the first one's filter or switch.
  Camera other = OpenBlur(app, false);
  Check(made_before == 2, "the second capture started before its filter");
  Check(other.settings.count(EncodableValue("backgroundBlur")) == 1 &&
            !findBoolean(other.settings, "backgroundBlur"), "off says on");
  other.lens->Shoot();
  camera.lens->Shoot();
  OnlySent(other, 1, kRoom, "the second camera");
  OnlySent(camera, 1, kBlurred, "the first camera beside it");
  app.Call("trackDispose", Map({{"trackId", other.id}}));
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlurred, "the first camera after the second closed");
  Check(stub.Seen().freed == 1, "the closed camera kept its filter");

  // No camera: no track, and no filter left behind.
  capture_refused = true;
  Camera none = OpenBlur(app, true);
  Check(none.error.empty() && none.id.empty(), "a camera that did not start");
  Check(stub.Seen().created == 3 && stub.Seen().freed == 2,
        "a filter without a camera stayed");
  stub.Clean();
}

void BlurAnswers() {
  Stub stub;
  App app;
  Camera camera = OpenBlur(app, true);
  int held = 0;
  for (int answer : {0, 2, -1, -2, -4, 255}) {
    stub.set("answer", answer);
    camera.lens->Shoot();
    OnlySent(camera, 0, 0, "answer " + std::to_string(answer));
    Check(Stat(app, camera.id, "held") == ++held, "a held picture not counted");
  }
  stub.set("answer", 1);
  stub.set("refuse_size", 1);
  camera.lens->Shoot();
  OnlySent(camera, 0, 0, "a refused size");
  stub.set("refuse_size", 0);
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlurred, "a filter that recovered");

  stub.set("answer", -3);
  camera.lens->Shoot();
  stub.set("answer", 1);
  camera.lens->Shoot();
  OnlySent(camera, 0, 0, "a dead filter");
  Check(SetBlur(app, camera.id, true).error == "blur_unavailable",
        "a dead filter was switched on");
  camera.lens->Shoot();
  OnlySent(camera, 0, 0, "a dead filter switched on");
  Check(BlurStats(app, camera.id).at(EncodableValue("on")) ==
            EncodableValue(true), "a dead filter switched itself off");
  Check(SetBlur(app, camera.id, false).error.empty(), "off is the person's");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "a dead filter switched off");
  Check(SetBlur(app, camera.id, true).error == "blur_unavailable",
        "a dead filter came back");
  camera.lens->Shoot();
  OnlySent(camera, 0, 0, "a dead filter switched on again");
  stub.Clean();
}

void BlurSwitch() {
  Stub stub;
  App app;
  Camera camera = OpenBlur(app, true);
  std::atomic<bool> stop{false};
  std::thread lens([&] {
    while (!stop) {
      camera.lens->Deliver(
          new RefCountedObject<FakeFrame>(64, 48, 0, kRoom));
    }
  });
  bool on = true;
  for (int i = 0; i < 300; i++) {
    const bool was = on;
    on = !on;
    const int resets = stub.Seen().resets;
    Check(SetBlur(app, camera.id, on).error.empty(), "a refused switch");
    // Pictures up to this one may have been on their way.
    const int shot = camera.lens->shots;
    if (on && !was) {
      Check(stub.Seen().resets == resets + 1, "switched on with an old mask");
    }
    while (camera.lens->shots < shot + 3) std::this_thread::yield();
    int judged = 0;
    for (const Sent& one : camera.lens->TakeSent()) {
      if (one.shot <= shot) continue;
      judged++;
      Check(one.luma == (on ? kBlurred : kRoom),
            on ? "a clear picture after ON was answered"
               : "a blurred picture after OFF was answered");
    }
    Check(judged > 0, "nothing left the camera");
  }
  // Pressing on twice is no reason to forget the mask.
  if (!on) SetBlur(app, camera.id, true);
  const int resets = stub.Seen().resets;
  SetBlur(app, camera.id, true);
  Check(stub.Seen().resets == resets, "on twice reset the mask");
  stop = true;
  lens.join();
  stub.Clean();
}

void BlurHang() {
  Stub stub;
  App app;
  Camera camera = OpenBlur(app, true);
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlurred, "before the hang");
  stub.set("hang", 1);
  std::thread lens([&] {
    camera.lens->Deliver(new RefCountedObject<FakeFrame>(64, 48, 0, kRoom));
  });
  while (stub.Seen().inside == 0) std::this_thread::yield();
  std::this_thread::sleep_for(std::chrono::milliseconds(20));
  // Every call answers although the picture never comes out.
  Check(Stat(app, camera.id, "msSinceSent") >= 20, "a hang looks alive");
  Check(SetBlur(app, camera.id, true).error.empty(), "on during a hang");
  std::this_thread::sleep_for(std::chrono::milliseconds(1100));
  Check(SetBlur(app, camera.id, true).error == "blur_unavailable",
        "a hung filter says it works");
  Check(SetBlur(app, camera.id, false).error == "blur_unavailable",
        "off with a stuck camera looks fine");
  Check(BlurStats(app, camera.id).at(EncodableValue("on")) ==
            EncodableValue(true), "a refused off switched blur off");
  OnlySent(camera, 0, 0, "a hanging filter");
  stub.set("hang", 0);
  lens.join();
  camera.lens->TakeSent();
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlurred, "after the hang");

  // Off before a second has passed is granted, and stays granted.
  stub.set("hang", 1);
  lens = std::thread([&] {
    camera.lens->Deliver(new RefCountedObject<FakeFrame>(64, 48, 0, kRoom));
  });
  while (stub.Seen().inside == 0) std::this_thread::yield();
  Check(SetBlur(app, camera.id, false).error.empty(), "off during a hang");
  std::this_thread::sleep_for(std::chrono::milliseconds(1100));
  Check(SetBlur(app, camera.id, false).error.empty(), "off when it is off");
  stub.set("hang", 0);
  lens.join();
  OnlySent(camera, 0, 0, "a blurred picture after OFF was answered");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "off after the hang");
  stub.Clean();
}

void BlurClose() {
  Stub stub;
  std::shared_ptr<FakeCamera> kept;
  {
    App app;
    Camera camera = OpenBlur(app, true);
    camera.lens->Shoot();
    app.Call("trackDispose", Map({{"trackId", camera.id}}));
    Check(captures_running == 0, "the camera still runs");
    Check(stub.Seen().freed == 1, "the filter was not freed");
    camera.lens->TakeSent();
    // A sender still holds the source, and a late picture comes.
    camera.lens->Shoot();
    OnlySent(camera, 0, 0, "after the camera closed");

    // Closed while a picture is inside: the picture ends first.
    camera = OpenBlur(app, true);
    stub.set("hang", 1);
    std::thread lens([&] {
      camera.lens->Deliver(new RefCountedObject<FakeFrame>(64, 48, 0, kRoom));
    });
    while (stub.Seen().inside == 0) std::this_thread::yield();
    app.Call("trackDispose", Map({{"trackId", camera.id}}));
    Check(stub.Seen().freed == 1, "freed under a picture");
    stub.set("hang", 0);
    lens.join();
    Check(stub.Seen().freed == 2, "the last picture did not free the filter");
    camera.lens->Shoot();
    OnlySent(camera, 0, 0, "after closing under a picture");

    // With blur off only the closed gate holds a late clear picture.
    camera = OpenBlur(app, false);
    camera.lens->Shoot();
    OnlySent(camera, 1, kRoom, "off");
    app.Call("trackDispose", Map({{"trackId", camera.id}}));
    camera.lens->Shoot();
    OnlySent(camera, 0, 0, "a clear picture after the camera closed");

    camera = OpenBlur(app, true);
    kept = camera.lens;
  }
  Check(stub.Seen().freed == 4, "the plugin's end kept a filter");
  kept->Shoot();
  Check(kept->TakeSent().empty(), "a picture after the plugin's end");
  stub.Clean();
}

void BlurPause() {
  Stub stub;
  App app;
  Camera camera = OpenBlur(app, true);
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlurred, "before the pause");
  const auto enable = [&](bool on) {
    app.Call("mediaStreamTrackSetEnable",
             Map({{"trackId", camera.id}, {"enabled", on}}));
  };
  // The camera is filtered again before anybody can see it.
  last_video_track->on_enabled = [&](bool on) {
    const int before = stub.Seen().processed;
    camera.lens->Shoot();
    Check(stub.Seen().processed == before + 1,
          on ? "shown before it was filtered" : "hidden after the filter");
  };
  enable(false);
  camera.lens->TakeSent();
  const int processed = stub.Seen().processed;
  for (int i = 0; i < 3; i++) camera.lens->Shoot(66, 50);
  OnlySent(camera, 3, kBlack, "a switched-off camera");
  Check(stub.Seen().processed == processed, "a switched-off camera is filtered");
  Check(Stat(app, camera.id, "msSinceSent") < 5000, "a pause looks broken");
  enable(true);
  Check(stub.Seen().fresh == 1, "back with the old mask");
  OnlySent(camera, 1, kBlurred, "back again");

  // With blur off nothing changes: libwebrtc blackens a disabled track itself.
  SetBlur(app, camera.id, false);
  last_video_track->on_enabled = nullptr;
  enable(false);
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "off and paused");
  SetBlur(app, camera.id, true);
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlack, "on while paused");
  enable(true);
  camera.lens->Shoot();
  OnlySent(camera, 1, kBlurred, "on after the pause");
  stub.Clean();
}

void BlurShape() {
  Stub stub;
  App app;
  Camera camera = OpenBlur(app, true);
  camera.lens->Shoot(64, 48, 13);
  camera.lens->Shoot(64, 48);
  Check(stub.Seen().resets == 0, "the same shape started over");
  camera.lens->Shoot(33, 17, 5);
  Check(stub.Seen().resets == 1 && stub.Seen().fresh == 1, "another size");
  camera.lens->Shoot(33, 17, 0, RTCVideoFrame::kVideoRotation_90);
  Check(stub.Seen().resets == 2 && stub.Seen().rotation == 90 &&
            stub.Seen().fresh == 1, "another rotation");
  OnlySent(camera, 4, kBlurred, "shapes");
  stub.set("half", 1);
  camera.lens->Shoot(64, 48);
  const auto sent = camera.lens->TakeSent();
  Check(sent.size() == 1 && sent[0].width == 32 && sent[0].height == 24,
        "the filter's size was not used");
  Check(Stat(app, camera.id, "width") == 32 &&
            Stat(app, camera.id, "height") == 24, "stats name the old size");
  stub.set("half", 0);
  camera.lens->Shoot(64, 48);
  Check(camera.lens->TakeSent().at(0).width == 64, "an old size was reused");
  stub.Clean();
}

void BlurMissing() {
  App app;
  const Camera refused = OpenBlur(app, true);
  Check(refused.error == "blur_unavailable", "blur without a core");
  // Dart sees the text only.
  Check(refused.message.rfind("blur_unavailable", 0) == 0,
        "the text does not name the error");
  Check(captures_started == 0, "a camera light without blur");
  // Asked for off: the camera works, and says what it is.
  Camera camera = OpenBlur(app, false);
  Check(camera.settings.count(EncodableValue("backgroundBlur")) == 1 &&
            !findBoolean(camera.settings, "backgroundBlur"), "claims a filter");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "off without a core");
  Check(SetBlur(app, camera.id, true).error == "blur_unavailable",
        "on without a core");
  camera.lens->Shoot();
  OnlySent(camera, 0, 0, "on without a core");
  Check(Stat(app, camera.id, "level") == 0 && Stat(app, camera.id, "held") == 1,
        "stats without a core");
  Check(SetBlur(app, camera.id, false).error.empty(), "off without a core");
  camera.lens->Shoot();
  OnlySent(camera, 1, kRoom, "off again without a core");
  // An app without the filter opens every other camera.
  Check(!OpenCamera(app, EncodableMap()).id.empty(), "no camera at all");
}

int main(int argc, char** argv) {
  const std::string name = argc > 1 ? argv[1] : "";
  alarm(60);  // a deadlock between the two threads dies here
  if (name == "churn") {
    Churn();
  } else if (name == "handler") {
    Handler();
  } else if (name == "first") {
    First(true);
    First(false);
  } else if (name == "refused") {
    Refused();
  } else if (name == "leftover") {
    Leftover();
  } else if (name == "cap") {
    Cap();
  } else if (name == "disposed") {
    Disposed();
  } else if (name == "streams") {
    Streams();
  } else if (name == "track") {
    Track();
  } else if (name == "logsink") {
    LogSink();
  } else if (name == "sharemute") {
    ShareMute();
  } else if (name == "silence") {
    Silence();
  } else if (name == "shareswitch") {
    ShareSwitch();
  } else if (name == "sharepace") {
    SharePace();
  } else if (name == "shareslot") {
    ShareSlot();
  } else if (name == "shareinuse") {
    ShareInUse();
  } else if (name == "sharewedged") {
    ShareWedged();
  } else if (name == "sharemissing") {
    ShareMissing();
  } else if (name == "sharequits") {
    ShareQuits();
  } else if (name == "sharegone") {
    ShareGone();
  } else if (name == "blurabsent") {
    BlurAbsent();
  } else if (name == "bluron") {
    BlurOn();
  } else if (name == "bluranswers") {
    BlurAnswers();
  } else if (name == "blurswitch") {
    BlurSwitch();
  } else if (name == "blurhang") {
    BlurHang();
  } else if (name == "blurclose") {
    BlurClose();
  } else if (name == "blurpause") {
    BlurPause();
  } else if (name == "blurshape") {
    BlurShape();
  } else if (name == "blurmissing") {
    BlurMissing();
  } else {
    std::fprintf(stderr, "unknown case: %s\n", name.c_str());
    return 2;
  }
  std::printf("  ok   %s\n", name.c_str());
  return 0;
}
