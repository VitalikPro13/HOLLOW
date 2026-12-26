#include "flutter_webrtc_base.h"

#include "flutter_capture_gain_processor.h"
#include "flutter_data_channel.h"
#include "flutter_peerconnection.h"
#ifdef _WIN32
#include "flutter_voice_redirect.h"

#include <mmdeviceapi.h>
#endif

#include <algorithm>
#include <vector>

#include "helper.h"
#include "rtc_field_trials.h"

#include <cstdio>
#include <cstdlib>
#include <string>
#include "rtc_logging.h"
#include "task_runner.h"
#ifdef __linux__
#include "../../../linux/hollow_pulse_devices.h"
#endif

namespace flutter_webrtc_plugin {

namespace {

// getenv is a hard error under MSVC's /WX (C4996).
std::string EnvValue(const char* name) {
#ifdef _WIN32
  char* value = nullptr;
  size_t len = 0;
  std::string out;
  if (_dupenv_s(&value, &len, name) == 0 && value) {
    out = value;
    free(value);
  }
  return out;
#else
  const char* value = std::getenv(name);
  return value ? std::string(value) : std::string();
#endif
}

#ifdef _WIN32
// The endpoint id the ADM reports as that speaker's guid.
std::string DefaultCommunicationsSpeakerId() {
  IMMDeviceEnumerator* enumerator = nullptr;
  if (FAILED(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr,
                              CLSCTX_ALL, IID_PPV_ARGS(&enumerator)))) {
    return std::string();
  }
  std::string out;
  IMMDevice* device = nullptr;
  if (SUCCEEDED(enumerator->GetDefaultAudioEndpoint(eRender, eCommunications,
                                                    &device))) {
    LPWSTR id = nullptr;
    if (SUCCEEDED(device->GetId(&id))) {
      const int size =
          WideCharToMultiByte(CP_UTF8, 0, id, -1, nullptr, 0, nullptr, nullptr);
      if (size > 1) {
        out.resize(size - 1);
        WideCharToMultiByte(CP_UTF8, 0, id, -1, out.data(), size, nullptr,
                            nullptr);
      }
      CoTaskMemFree(id);
    }
    device->Release();
  }
  enumerator->Release();
  return out;
}
#endif

void InstallStderrLogSink() {
  libwebrtc::RTCLoggingSeverity severity = libwebrtc::Warning;
  const std::string s = EnvValue("HOLLOW_WEBRTC_LOG");
  if (s == "verbose") severity = libwebrtc::Verbose;
  else if (s == "info") severity = libwebrtc::Info;
  else if (s == "error") severity = libwebrtc::Error;
  else if (s == "none") severity = libwebrtc::None;
  libwebrtc::LibWebRTCLogging::setLogSink(
      severity, [](const libwebrtc::string& message) {
        const std::string text = message.std_string();
        // The frame cryptor logs every key it derives at info level; so does
        // the Dart sink (WebRtcNativeLog.carriesKey).
        if (text.find("derived_key") != std::string::npos ||
            text.find("raw_key") != std::string::npos) {
          return;
        }
        std::fprintf(stderr, "[WEBRTC-NATIVE] %s%s", text.c_str(),
                     (!text.empty() && text.back() == '\n') ? "" : "\n");
      });
}

}  // namespace

const char* kEventChannelName = "FlutterWebRTC.Event";

void HollowAudioOpQueue::Post(const char* op_name, std::function<void()> task) {
  std::unique_lock<std::mutex> lock(mu_);
  if (stop_) {
    return;  // plugin teardown — the drain in Shutdown() already ran
  }
  if (!started_) {
    started_ = true;
    thread_ = std::thread([this]() { Run(); });
  }
  queue_.push_back({op_name, std::chrono::steady_clock::now(), std::move(task)});
  cv_.notify_one();
}

void HollowAudioOpQueue::Run() {
  // [SENTINEL] enqueue->run latency watchdog: the queue keeps a congested
  // signaling thread from freezing the UI, but an op waiting >500 ms is
  // still an anomaly worth ONE line per episode (the latch re-arms once ops
  // run promptly again). KEEP IN SYNC with runAudioTrackOp
  // (MethodCallHandlerImpl.java) and HollowRunAudioTrackOp (darwin).
  bool congested = false;
  for (;;) {
    QueuedOp op;
    {
      std::unique_lock<std::mutex> lock(mu_);
      cv_.wait(lock, [this]() { return stop_ || !queue_.empty(); });
      if (queue_.empty()) {
        return;  // stop_ set and fully drained
      }
      op = std::move(queue_.front());
      queue_.pop_front();
    }
    const long long wait_ms =
        std::chrono::duration_cast<std::chrono::milliseconds>(
            std::chrono::steady_clock::now() - op.enqueued_at)
            .count();
    if (wait_ms > 500) {
      if (!congested) {
        congested = true;
        std::fprintf(stderr,
                     "[SENTINEL] audioTrackOp %s enqueue->run %lldms "
                     "(signaling thread congested)\n",
                     op.name, wait_ms);
      }
    } else if (wait_ms < 100) {
      congested = false;
    }
    op.fn();
  }
}

void HollowAudioOpQueue::Shutdown() {
  {
    std::unique_lock<std::mutex> lock(mu_);
    stop_ = true;
  }
  cv_.notify_all();
  if (thread_.joinable()) {
    thread_.join();
  }
}

HollowAudioOpQueue::~HollowAudioOpQueue() {
  Shutdown();
}

// `WebRTC-ForcePlayoutDelay` renders every frame as soon as it is decoded
// instead of holding it back for the jitter buffer target delay. Opted into
// through the `zeroPlayoutDelay` initialize() option, and read at the same
// moment as `WebRTC-IceHandshakeDtls` below.
const char kFieldTrialForcePlayoutDelayKey[] = "WebRTC-ForcePlayoutDelay";

// `WebRTC-ForcePlayoutDelay` is parametrized rather than a plain "Enabled"
// flag: pin both ends of the playout delay to 0 ms.
const char kFieldTrialZeroPlayoutDelayValue[] = "min_ms:0,max_ms:0";

// Builds a "Key/Value/" field trial entry.
static std::string FieldTrial(const std::string& key,
                              const std::string& value) {
  return key + "/" + value + "/";
}

// Builds a "Key/Enabled/" field trial entry.
static std::string EnabledFieldTrial(const std::string& key) {
  return FieldTrial(key, kRTCFieldTrialEnabledValue);
}

FlutterWebRTCBase::FlutterWebRTCBase(BinaryMessenger* messenger,
                                     TextureRegistrar* textures,
                                     TaskRunner *task_runner)
    : messenger_(messenger), task_runner_(task_runner), textures_(textures) {
  event_channel_ = EventChannelProxy::Create(messenger_, task_runner_, kEventChannelName);
}

void FlutterWebRTCBase::EnsureWebRTCInitialized(bool enable_warp,
                                                bool zero_playout_delay,
                                                bool enable_flexfec) {
  if (webrtc_initialized_) {
    return;
  }
  webrtc_initialized_ = true;
  warp_enabled_ = enable_warp;

  // WARP (WebRTC Abridged Roundtrip Protocol, draft-uberti-tsvwg-warp) is
  // opted into through the `enableWARP` initialize() option. The part of it
  // that libwebrtc implements is `WebRTC-IceHandshakeDtls`, the DTLS handshake
  // piggybacked on the ICE STUN binding exchange. Field trials are process
  // global and are read when the peer connection factory builds its
  // environment, which is why the factory is created here instead of in the
  // constructor: the options only arrive with the initialize() call.
  std::vector<libwebrtc::string> field_trials;
  if (enable_warp) {
    field_trials.push_back(
        EnabledFieldTrial(kRTCFieldTrialIceHandshakeDtlsKey));
  }
  if (zero_playout_delay) {
    field_trials.push_back(FieldTrial(kFieldTrialForcePlayoutDelayKey,
                                      kFieldTrialZeroPlayoutDelayValue));
  }
  if (enable_flexfec) {
    // FlexFEC (flexfec-03) for video senders, opted into through the
    // `enableFlexFec` initialize() option. Receiving FlexFEC needs no trial.
    field_trials.push_back(EnabledFieldTrial(kRTCFieldTrialFlexFec03Key));
    field_trials.push_back(
        EnabledFieldTrial(kRTCFieldTrialFlexFec03AdvertisedKey));
  }

#ifdef __linux__
  hollow_pulse::InitializeRouting();
#endif
  // libwebrtc's warnings and errors on stderr from the first line: the audio
  // device module initialises inside LibWebRTC::Initialize(), before Dart can
  // install a sink, and a silent failure there is a call with no audio and no
  // explanation anywhere (Linux PulseAudio, 2026-09-09). HOLLOW_WEBRTC_LOG
  // widens it (verbose, info) or silences it (none).
  InstallStderrLogSink();
  if (field_trials.empty()) {
    LibWebRTC::Initialize();
  } else {
    LibWebRTC::InitializeWithFieldTrials(
        libwebrtc::vector<libwebrtc::string>(field_trials));
  }

  factory_ = LibWebRTC::CreateRTCPeerConnectionFactory();
  factory_->Initialize();
  audio_device_ = factory_->GetAudioDevice();
  video_device_ = factory_->GetVideoDevice();
  desktop_device_ = factory_->GetDesktopDevice();
  audio_processing_ = factory_->GetAudioProcessing();
  // Hollow fork: install the post-APM voice chain glue (hollow_core's Rust
  // chain). Process-global: covers DM calls and voice channels alike. Driven
  // live via setVoiceChain.
  if (audio_processing_) {
    capture_gain_processor_ = new FlutterCaptureGainProcessor();
    audio_processing_->SetCapturePostProcessing(capture_gain_processor_);
  }
#ifdef __linux__
  // The engine terminates the audio device module when its last
  // PeerConnection is destroyed and re-initialises it for the next one
  // (ConnectionContext::media_engine_reference_count_), and libwebrtc's
  // PulseAudio module cannot start recording after that cycle: every call
  // that followed a closed connection was silent, with a 10 s stall per
  // stream (2026-09-09). One connection that is never closed keeps the
  // module alive. It has no transport until an offer exists, so it costs
  // nothing on the network.
  anchor_peerconnection_ =
      factory_->Create(configuration_, RTCMediaConstraints::Create());
#endif

  audio_device_->OnDeviceChange([&] {
    EncodableMap info;
    info[EncodableValue("event")] = "onDeviceChange";
    event_channel()->Success(EncodableValue(info), false);
#ifdef _WIN32
    // Arrives on a COM notification thread; the device list may have
    // reordered under the index the default speaker is held by.
    FlutterWebRTCBase* base = this;
    task_runner_->EnqueueTask([base] { base->FollowDefaultPlayoutDevice(); });
#endif
  });
}

FlutterWebRTCBase::~FlutterWebRTCBase() {
  // Drain queued audio ops while the factory/tracks are still alive.
  audio_op_queue_.Shutdown();
  // Cameras may still run below: their gates close and stay.
  for (auto& filter : camera_filters_) {
    FlutterCameraFilter::Retire(std::move(filter.second));
  }
  camera_filters_.clear();
  if (anchor_peerconnection_) {
    factory_->Delete(anchor_peerconnection_);
    anchor_peerconnection_ = nullptr;
  }
  if (webrtc_initialized_) {
    LibWebRTC::Terminate();
  }
  // Deleted after Terminate() so the audio pipeline no longer references it,
  // unless a detached voice handle create still runs: at exit it is left to the OS
  // rather than freed under that thread (no new create can start, they begin
  // on this thread).
  if (capture_gain_processor_) {
    if (!capture_gain_processor_->CreateRunning()) {
      delete capture_gain_processor_;
    }
    capture_gain_processor_ = nullptr;
  }
}

EventChannelProxy* FlutterWebRTCBase::event_channel() {
  return event_channel_ ? event_channel_.get() : nullptr;
}

#ifdef _WIN32
FlutterVoiceRedirect* FlutterWebRTCBase::voice_redirect() {
  if (!voice_redirect_) {
    voice_redirect_ = std::make_unique<FlutterVoiceRedirect>();
  }
  return voice_redirect_.get();
}

void FlutterWebRTCBase::OnMediaEngineStarted() {
  // The engine has just reset the speaker to the communications role, and
  // with it any speaker Dart picked.
  playout_device_chosen_ = false;
  default_playout_index_ = -1;
  FollowDefaultPlayoutDevice();
}

void FlutterWebRTCBase::FollowDefaultPlayoutDevice() {
  if (playout_device_chosen_) {
    return;
  }
  const std::string want = DefaultCommunicationsSpeakerId();
  if (want.empty()) {
    return;
  }
  char name[RTCAudioDevice::kAdmMaxDeviceNameSize + 1] = {0};
  char guid[RTCAudioDevice::kAdmMaxGuidSize + 1] = {0};
  const int count = audio_device_->PlayoutDevices();
  for (int i = 0; i < count; i++) {
    if (audio_device_->PlayoutDeviceName(static_cast<uint16_t>(i), name,
                                         guid) != 0 ||
        want != guid) {
      continue;
    }
    // Re-selecting restarts a running stream, so only a moved index does.
    if (i != default_playout_index_) {
      audio_device_->SetPlayoutDevice(static_cast<uint16_t>(i));
      default_playout_index_ = i;
    }
    return;
  }
}
#endif

std::string FlutterWebRTCBase::GenerateUUID() {
  return libwebrtc::Helper::CreateRandomUuid().std_string();
}

RTCPeerConnection* FlutterWebRTCBase::PeerConnectionForId(
    const std::string& id) {
  auto it = peerconnections_.find(id);

  if (it != peerconnections_.end())
    return (*it).second.get();

  return nullptr;
}

void FlutterWebRTCBase::RemovePeerConnectionForId(const std::string& id) {
  auto it = peerconnections_.find(id);
  if (it != peerconnections_.end())
    peerconnections_.erase(it);
}

scoped_refptr<RTCMediaTrack> FlutterWebRTCBase ::MediaTrackForId(const std::string& id) {
  auto it = local_tracks_.find(id);

  if (it != local_tracks_.end())
    return (*it).second;

  for (auto kv : peerconnection_observers_) {
    auto pco = kv.second.get();
    auto track = pco->MediaTrackForId(id);
    if (track != nullptr)
      return track;
  }

  return nullptr;
}

scoped_refptr<RTCVideoTrack> FlutterWebRTCBase::LocalVideoTrackForId(
    const std::string& id) {
  auto it = local_tracks_.find(id);
  if (it == local_tracks_.end() || !it->second) return nullptr;
  if (it->second->kind().std_string() != "video") return nullptr;
  return static_cast<RTCVideoTrack*>(it->second.get());
}

void FlutterWebRTCBase::RemoveMediaTrackForId(const std::string& id) {
  auto it = local_tracks_.find(id);
  if (it != local_tracks_.end())
    local_tracks_.erase(it);
  RemoveVideoSourceForId(id);
}

bool FlutterWebRTCBase::AddVideoProcessor(const std::string& track_id,
                                          RTCVideoProcessor* processor) {
  auto it = video_sources_.find(track_id);
  if (it == video_sources_.end() || !processor)
    return false;
  auto& processors = it->second.processors;
  if (std::find(processors.begin(), processors.end(), processor) ==
      processors.end()) {
    processors.push_back(processor);
    it->second.source->AddProcessor(processor);
  }
  return true;
}

bool FlutterWebRTCBase::RemoveVideoProcessor(const std::string& track_id,
                                             RTCVideoProcessor* processor) {
  auto it = video_sources_.find(track_id);
  if (it == video_sources_.end())
    return false;
  auto& processors = it->second.processors;
  auto found = std::find(processors.begin(), processors.end(), processor);
  if (found == processors.end())
    return false;
  processors.erase(found);
  it->second.source->RemoveProcessor(processor);
  return true;
}

void FlutterWebRTCBase::SetCameraFilter(
    const std::string& track_id,
    std::unique_ptr<FlutterCameraFilter> filter) {
  auto it = video_sources_.find(track_id);
  if (it == video_sources_.end())
    return;
  // Not in the entry's list: RemoveVideoSourceForId must not take it off.
  it->second.source->AddProcessor(filter.get());
  camera_filters_[track_id] = std::move(filter);
}

FlutterCameraFilter* FlutterWebRTCBase::CameraFilterForId(
    const std::string& track_id) {
  auto it = camera_filters_.find(track_id);
  return it == camera_filters_.end() ? nullptr : it->second.get();
}

void FlutterWebRTCBase::RemoveVideoSourceForId(const std::string& track_id) {
  auto filter = camera_filters_.find(track_id);
  if (filter != camera_filters_.end()) {
    FlutterCameraFilter::Retire(std::move(filter->second));
    camera_filters_.erase(filter);
  }
  auto it = video_sources_.find(track_id);
  if (it == video_sources_.end())
    return;
  // The source can outlive this entry through a peer connection sender, so
  // detach the processors here or the source would keep calling them after
  // their owner frees them.
  for (auto processor : it->second.processors)
    it->second.source->RemoveProcessor(processor);
  video_sources_.erase(it);
}

FlutterPeerConnectionObserver* FlutterWebRTCBase::PeerConnectionObserversForId(
    const std::string& id) {
  auto it = peerconnection_observers_.find(id);

  if (it != peerconnection_observers_.end())
    return (*it).second.get();

  return nullptr;
}

void FlutterWebRTCBase::RemovePeerConnectionObserversForId(
    const std::string& id) {
  auto it = peerconnection_observers_.find(id);
  if (it != peerconnection_observers_.end())
    peerconnection_observers_.erase(it);
}

void FlutterWebRTCBase::AddRemoteDataChannel(
    const std::string& uuid,
    std::shared_ptr<FlutterRTCDataChannelObserver> observer,
    const EncodableMap& announce) {
  auto pco = peerconnection_observers_.find(observer->peer_connection_id());
  size_t held = 0;
  for (const auto& kv : data_channel_observers_) {
    if (kv.second->peer_connection_id() == observer->peer_connection_id()) {
      ++held;
    }
  }
  if (pco == peerconnection_observers_.end() ||
      held >= kMaxDataChannelsPerConnection) {
    // Close waits out a running callback, so the observer can go.
    observer->data_channel()->Close();
    return;
  }
  observer->event_channel()->Register();
  data_channel_observers_[uuid] = std::move(observer);
  pco->second->AnnounceDataChannel(announce);
}

void FlutterWebRTCBase::RemoveDataChannelsOf(
    const std::string& peerConnectionId) {
  for (auto it = data_channel_observers_.begin();
       it != data_channel_observers_.end();) {
    if (it->second->peer_connection_id() != peerConnectionId) {
      ++it;
      continue;
    }
    // Close waits out a running callback, so the observer can go.
    it->second->data_channel()->Close();
    it = data_channel_observers_.erase(it);
  }
}

scoped_refptr<RTCMediaStream> FlutterWebRTCBase::MediaStreamForId(
    const std::string& id, std::string ownerTag) {
  if (!ownerTag.empty()) {
    if (ownerTag == "local") {
      auto it = local_streams_.find(id);
      if (it != local_streams_.end()) {
        return (*it).second;
      }
    } else {
      auto pco = peerconnection_observers_.find(ownerTag);
      if (peerconnection_observers_.end() != pco) {
        auto stream = pco->second->MediaStreamForId(id);
        if (stream != nullptr) {
          return stream;
        }
      }
    }
  }

  auto it = local_streams_.find(id);
  if (it != local_streams_.end()) {
    return (*it).second;
  }

  return nullptr;
}

void FlutterWebRTCBase::RemoveStreamForId(const std::string& id) {
  auto it = local_streams_.find(id);
  if (it != local_streams_.end())
    local_streams_.erase(it);
}

bool FlutterWebRTCBase::ParseConstraints(const EncodableMap& constraints,
                                         RTCConfiguration* configuration) {
  memset(&configuration->ice_servers, 0, sizeof(configuration->ice_servers));
  return false;
}

void FlutterWebRTCBase::ParseConstraints(
    const EncodableMap& src,
    scoped_refptr<RTCMediaConstraints> mediaConstraints,
    ParseConstraintType type /*= kMandatory*/) {
  for (auto kv : src) {
    EncodableValue k = kv.first;
    EncodableValue v = kv.second;
    std::string key = GetValue<std::string>(k);
    std::string value;
    if (TypeIs<EncodableList>(v) || TypeIs<EncodableMap>(v)) {
    } else if (TypeIs<std::string>(v)) {
      value = GetValue<std::string>(v);
    } else if (TypeIs<double>(v)) {
      value = std::to_string(GetValue<double>(v));
    } else if (TypeIs<int>(v)) {
      value = std::to_string(GetValue<int>(v));
    } else if (TypeIs<bool>(v)) {
      value = GetValue<bool>(v) ? RTCMediaConstraints::kValueTrue
                                : RTCMediaConstraints::kValueFalse;
    } else {
      continue;
    }
    if (type == kMandatory) {
      mediaConstraints->AddMandatoryConstraint(key.c_str(), value.c_str());
    } else {
      mediaConstraints->AddOptionalConstraint(key.c_str(), value.c_str());
      if (key == "DtlsSrtpKeyAgreement") {
        configuration_.srtp_type = GetValue<bool>(v)
                                       ? MediaSecurityType::kDTLS_SRTP
                                       : MediaSecurityType::kSDES_SRTP;
      }
    }
  }
}

scoped_refptr<RTCMediaConstraints> FlutterWebRTCBase::ParseMediaConstraints(
    const EncodableMap& constraints) {
  scoped_refptr<RTCMediaConstraints> media_constraints =
      RTCMediaConstraints::Create();

  if (constraints.find(EncodableValue("mandatory")) != constraints.end()) {
    auto it = constraints.find(EncodableValue("mandatory"));
    const EncodableMap mandatory = GetValue<EncodableMap>(it->second);
    ParseConstraints(mandatory, media_constraints, kMandatory);
  } else {
    // Log.d(TAG, "mandatory constraints are not a map");
  }

  auto it = constraints.find(EncodableValue("optional"));
  if (it != constraints.end()) {
    const EncodableValue optional = it->second;
    if (TypeIs<EncodableMap>(optional)) {
      ParseConstraints(GetValue<EncodableMap>(optional), media_constraints,
                       kOptional);
    } else if (TypeIs<EncodableList>(optional)) {
      const EncodableList list = GetValue<EncodableList>(optional);
      for (size_t i = 0; i < list.size(); i++) {
        ParseConstraints(GetValue<EncodableMap>(list[i]), media_constraints,
                         kOptional);
      }
    }
  } else {
    // Log.d(TAG, "optional constraints are not an array");
  }

  return media_constraints;
}

bool FlutterWebRTCBase::CreateIceServers(const EncodableList& iceServersArray,
                                         IceServer* ice_servers) {
  // HOLLOW: the native array holds kMaxIceServerSize entries, and TURN URIs
  // come from the relay; any past it are dropped, never written beyond it.
  size_t size = iceServersArray.size();
  if (size > static_cast<size_t>(kMaxIceServerSize)) {
    size = kMaxIceServerSize;
  }
  for (size_t i = 0; i < size; i++) {
    IceServer& ice_server = ice_servers[i];
    EncodableMap iceServerMap = GetValue<EncodableMap>(iceServersArray[i]);

    if (iceServerMap.find(EncodableValue("username")) != iceServerMap.end()) {
      ice_server.username = GetValue<std::string>(
          iceServerMap.find(EncodableValue("username"))->second);
    }
    if (iceServerMap.find(EncodableValue("credential")) != iceServerMap.end()) {
      ice_server.password = GetValue<std::string>(
          iceServerMap.find(EncodableValue("credential"))->second);
    }

    auto it = iceServerMap.find(EncodableValue("url"));
    if (it != iceServerMap.end() && TypeIs<std::string>(it->second)) {
      ice_server.uri = GetValue<std::string>(it->second);
    }
    it = iceServerMap.find(EncodableValue("urls"));
    if (it != iceServerMap.end()) {
      if (TypeIs<std::string>(it->second)) {
        ice_server.uri = GetValue<std::string>(it->second);
      }
      if (TypeIs<EncodableList>(it->second)) {
        const EncodableList urls = GetValue<EncodableList>(it->second);
        for (auto url : urls) {
          if (TypeIs<EncodableMap>(url)) {
            const EncodableMap map = GetValue<EncodableMap>(url);
            std::string value;
            auto it2 = map.find(EncodableValue("url"));
            if (it2 != map.end()) {
              ice_server.uri = GetValue<std::string>(it2->second);
            }
          } else if (TypeIs<std::string>(url)) {
            ice_server.uri = GetValue<std::string>(url);
          }
        }
      }
    }
  }
  return size > 0;
}

bool FlutterWebRTCBase::ParseRTCConfiguration(const EncodableMap& map,
                                              RTCConfiguration& conf) {
  // Enable SNAP (SCTP INIT in SDP), part of WARP.
  // see https://www.ietf.org/archive/id/draft-hancke-tsvwg-snap-00.html
  if (warp_enabled_) {
    conf.enable_sctp_snap = true;
  }

  auto it = map.find(EncodableValue("iceServers"));
  if (it != map.end()) {
    const EncodableList iceServersArray = GetValue<EncodableList>(it->second);
    CreateIceServers(iceServersArray, conf.ice_servers);
  }
  // iceTransportPolicy (public API)
  it = map.find(EncodableValue("iceTransportPolicy"));
  if (it != map.end() && TypeIs<std::string>(it->second)) {
    std::string v = GetValue<std::string>(it->second);
    if (v == "all")  // public
      conf.type = IceTransportsType::kAll;
    else if (v == "relay")
      conf.type = IceTransportsType::kRelay;
    else if (v == "nohost")
      conf.type = IceTransportsType::kNoHost;
    else if (v == "none")
      conf.type = IceTransportsType::kNone;
  }

  // bundlePolicy (public api)
  it = map.find(EncodableValue("bundlePolicy"));
  if (it != map.end() && TypeIs<std::string>(it->second)) {
    std::string v = GetValue<std::string>(it->second);
    if (v == "balanced")  // public
      conf.bundle_policy = kBundlePolicyBalanced;
    else if (v == "max-compat")  // public
      conf.bundle_policy = kBundlePolicyMaxCompat;
    else if (v == "max-bundle")  // public
      conf.bundle_policy = kBundlePolicyMaxBundle;
  }

  // rtcpMuxPolicy (public api)
  it = map.find(EncodableValue("rtcpMuxPolicy"));
  if (it != map.end() && TypeIs<std::string>(it->second)) {
    std::string v = GetValue<std::string>(it->second);
    if (v == "negotiate")  // public
      conf.rtcp_mux_policy = RtcpMuxPolicy::kRtcpMuxPolicyNegotiate;
    else if (v == "require")  // public
      conf.rtcp_mux_policy = RtcpMuxPolicy::kRtcpMuxPolicyRequire;
  }

  // FIXME: peerIdentity of type DOMString (public API)
  // FIXME: certificates of type sequence<RTCCertificate> (public API)
  // iceCandidatePoolSize of type unsigned short, defaulting to 0
  it = map.find(EncodableValue("iceCandidatePoolSize"));
  if (it != map.end()) {
    conf.ice_candidate_pool_size = GetValue<int>(it->second);
  }

  // sdpSemantics (public api)
  it = map.find(EncodableValue("sdpSemantics"));
  if (it != map.end() && TypeIs<std::string>(it->second)) {
    std::string v = GetValue<std::string>(it->second);
    if (v == "plan-b")  // public
      conf.sdp_semantics = SdpSemantics::kPlanB;
    else if (v == "unified-plan")  // public
      conf.sdp_semantics = SdpSemantics::kUnifiedPlan;
  } else {
    conf.sdp_semantics = SdpSemantics::kUnifiedPlan;
  }

  it = map.find(EncodableValue("enableDscp"));
  if (it != map.end() && TypeIs<bool>(it->second)) {
    conf.enable_dscp = GetValue<bool>(it->second);
  }

  // maxIPv6Networks
  it = map.find(EncodableValue("maxIPv6Networks"));
  if (it != map.end()) {
    conf.max_ipv6_networks = GetValue<int>(it->second);
  }
  return true;
}

scoped_refptr<RTCMediaTrack> FlutterWebRTCBase::MediaTracksForId(
    const std::string& id) {
  auto it = local_tracks_.find(id);
  if (it != local_tracks_.end()) {
    return (*it).second;
  }

  for (auto it2 : peerconnection_observers_) {
    auto pco = it2.second;
    auto t = pco->MediaTrackForId(id);
    if (t != nullptr) {
      return t;
    }
  }

  return nullptr;
}

void FlutterWebRTCBase::RemoveTracksForId(const std::string& id) {
  auto it = local_tracks_.find(id);
  if (it != local_tracks_.end())
    local_tracks_.erase(it);
  RemoveVideoSourceForId(id);
}

libwebrtc::scoped_refptr<libwebrtc::RTCRtpSender>
FlutterWebRTCBase::GetRtpSenderById(RTCPeerConnection* pc, std::string id) {
  libwebrtc::scoped_refptr<libwebrtc::RTCRtpSender> result;
  auto senders = pc->senders();
  for (scoped_refptr<RTCRtpSender> item : senders.std_vector()) {
    std::string itemId = item->id().std_string();
    if (nullptr == result.get() && 0 == id.compare(itemId)) {
      result = item;
    }
  }
  return result;
}

libwebrtc::scoped_refptr<libwebrtc::RTCRtpReceiver>
FlutterWebRTCBase::GetRtpReceiverById(RTCPeerConnection* pc,
                                          std::string id) {
  libwebrtc::scoped_refptr<libwebrtc::RTCRtpReceiver> result;
  auto receivers = pc->receivers();
  for (scoped_refptr<RTCRtpReceiver> item : receivers.std_vector()) {
    std::string itemId = item->id().std_string();
    if (nullptr == result.get() && 0 == id.compare(itemId)) {
      result = item;
    }
  }
  return result;
}

libwebrtc::scoped_refptr<libwebrtc::KeyProvider> FlutterWebRTCBase::GetKeyProviderForId(
      const std::string& keyProviderId) {
  auto it = key_providers_.find(keyProviderId);
  if (it != key_providers_.end()) {
    return it->second;
  }
  return nullptr;
}

}  // namespace flutter_webrtc_plugin
