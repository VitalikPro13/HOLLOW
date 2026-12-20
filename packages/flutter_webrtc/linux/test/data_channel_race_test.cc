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
//   logsink   libwebrtc's warnings reach Dart (onLogData) in the app's call
//             order: the log listener's setLogSeverity, then initialize
//
// run_native_tests.sh data-channels builds and runs them under TSan and ASan.

#include <unistd.h>

#include <atomic>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include <flutter/method_result_functions.h>

#include "flutter_webrtc.h"
#include "helper.h"
#include "loopback_capturer.h"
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
  bool set_enabled(bool enable) override { return true; }
  void AddRenderer(
      RTCVideoRenderer<scoped_refptr<RTCVideoFrame>>* renderer) override {}
  void RemoveRenderer(
      RTCVideoRenderer<scoped_refptr<RTCVideoFrame>>* renderer) override {}
  void SetContentHint(ContentHint hint) override {}

 private:
  std::string id_;
};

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
  scoped_refptr<RTCMediaTrack> track() const override { return nullptr; }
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
    return nullptr;
  }
  bool set_parameters(
      const scoped_refptr<RTCRtpParameters> parameters) override {
    return true;
  }
  scoped_refptr<RTCDtmfSender> dtmf_sender() const override { return nullptr; }

  std::string sent;
};

std::atomic<int> connections_alive{0};

class FakePeerConnection : public RTCPeerConnection {
 public:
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
    return std::vector<scoped_refptr<RTCRtpTransceiver>>();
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
  scoped_refptr<RTCVideoDevice> GetVideoDevice() override { return nullptr; }
  scoped_refptr<RTCDesktopDevice> GetDesktopDevice() override {
    return nullptr;
  }
  scoped_refptr<RTCAudioSource> CreateAudioSource(
      const string, RTCAudioSource::SourceType, RTCAudioOptions) override {
    return nullptr;
  }
  scoped_refptr<RTCVideoSource> CreateVideoSource(
      scoped_refptr<RTCVideoCapturer>, const string,
      scoped_refptr<RTCMediaConstraints>) override {
    return nullptr;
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
                                                const string) override {
    return nullptr;
  }
  scoped_refptr<RTCVideoTrack> CreateVideoTrack(scoped_refptr<RTCVideoSource>,
                                                const string) override {
    return nullptr;
  }
  scoped_refptr<RTCMediaStream> CreateStream(const string) override {
    return nullptr;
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
std::unique_ptr<LoopbackCapturer> CreateLoopbackCapturer(const std::string&) {
  return nullptr;
}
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
  bool answered = false;
  std::string error;
  EncodableMap value;
};

class ResultProxy : public MethodResultProxy {
 public:
  explicit ResultProxy(std::shared_ptr<Outcome> outcome)
      : outcome_(std::move(outcome)) {}
  void Success() override { outcome_->answered = true; }
  void Success(const EncodableValue& result) override {
    outcome_->answered = true;
    if (TypeIs<EncodableMap>(result)) {
      outcome_->value = GetValue<EncodableMap>(result);
    }
  }
  void Error(const std::string& code, const std::string& message,
             const EncodableValue& details) override {
    outcome_->answered = true;
    outcome_->error = code;
  }
  void Error(const std::string& code, const std::string& message) override {
    outcome_->answered = true;
    outcome_->error = code;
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

  std::string Connect(FakePeerConnection** connection) {
    const auto made = Call("createPeerConnection",
                           Map({{"configuration", EncodableMap()},
                                {"constraints", EncodableMap()}}));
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
  } else {
    std::fprintf(stderr, "unknown case: %s\n", name.c_str());
    return 2;
  }
  std::printf("  ok   %s\n", name.c_str());
  return 0;
}
