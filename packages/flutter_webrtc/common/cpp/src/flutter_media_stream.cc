#include "flutter_media_stream.h"

#include <string>
#include <vector>

#include "flutter_utf8_sanitize.h"
#include "hollow_blur_binding.h"
#include "task_runner.h"
#ifdef __linux__
#include "../../../linux/hollow_pulse_devices.h"
#endif

#define DEFAULT_WIDTH 1280
#define DEFAULT_HEIGHT 720
#define DEFAULT_FPS 30

namespace flutter_webrtc_plugin {

namespace {

constexpr char kBlurUnavailable[] = "blur_unavailable";
// Dart's getUserMedia passes on only an error's text, so the text names it too.
constexpr char kNoBlur[] = "blur_unavailable: this camera has no working blur";

#ifdef __linux__
void SelectPulseDevice(FlutterWebRTCBase* base, TaskRunner* runner,
                       const std::string& id, bool input,
                       std::unique_ptr<MethodResultProxy> result) {
  auto reply = std::shared_ptr<MethodResultProxy>(std::move(result));
  base->audio_op_queue().Post("selectPulseDevice", [id, input, reply, runner]() {
    const bool selected = hollow_pulse::SelectDevice(id, input);
    runner->EnqueueTask([selected, reply]() {
      if (selected) reply->Success();
      else reply->Error("AudioDeviceUnavailable", "The selected audio device is unavailable.");
    });
  });
}
#endif

std::string SanitizeDeviceIdFromAudioBuffers(const char* name, const char* guid) {
  const std::string raw = (guid != nullptr && strlen(guid) > 0)
                              ? std::string(guid)
                              : std::string(name != nullptr ? name : "");
  return SanitizeUtf8ForFlutter(raw);
}

std::string SanitizeLabel(const char* name) {
  return SanitizeUtf8ForFlutter(std::string(name != nullptr ? name : ""));
}

std::string SanitizeDeviceIdFromVideoBuffers(const char* name, const char* guid) {
  const std::string raw = (guid != nullptr && strlen(guid) > 0)
                              ? std::string(guid)
                              : std::string(name != nullptr ? name : "");
  return SanitizeUtf8ForFlutter(raw);
}

}  // namespace

FlutterMediaStream::FlutterMediaStream(FlutterWebRTCBase* base) : base_(base) {
}

void FlutterMediaStream::GetUserMedia(
    const EncodableMap& constraints,
    std::unique_ptr<MethodResultProxy> result) {
  // The blur filter comes first: without the one asked for there is no capture,
  // no camera light and no microphone.
  std::unique_ptr<FlutterCameraFilter> filter;
  const EncodableMap video_wish = findMap(constraints, "video");
  auto blur = video_wish.find(EncodableValue("backgroundBlur"));
  if (blur != video_wish.end()) {
    // A wish that cannot be read counts as on.
    const bool on = !TypeIs<bool>(blur->second) || GetValue<bool>(blur->second);
    filter = std::make_unique<FlutterCameraFilter>(hollow_blur::Create(), on);
    if (on && !filter->usable()) {
      result->Error(kBlurUnavailable, kNoBlur);
      return;
    }
  }

  std::string uuid = base_->GenerateUUID();
  scoped_refptr<RTCMediaStream> stream =
      base_->factory_->CreateStream(uuid.c_str());

  EncodableMap params;
  params[EncodableValue("streamId")] = EncodableValue(uuid);

  auto it = constraints.find(EncodableValue("audio"));
  if (it != constraints.end()) {
    EncodableValue audio = it->second;
    if (TypeIs<bool>(audio)) {
      if (true == GetValue<bool>(audio)) {
        GetUserAudio(constraints, stream, params);
      }
    } else if (TypeIs<EncodableMap>(audio)) {
      GetUserAudio(constraints, stream, params);
    } else {
      params[EncodableValue("audioTracks")] = EncodableValue(EncodableList());
    }
  } else {
    params[EncodableValue("audioTracks")] = EncodableValue(EncodableList());
  }

  it = constraints.find(EncodableValue("video"));
  params[EncodableValue("videoTracks")] = EncodableValue(EncodableList());
  if (it != constraints.end()) {
    EncodableValue video = it->second;
    if (TypeIs<bool>(video)) {
      if (true == GetValue<bool>(video)) {
        GetUserVideo(constraints, stream, params, nullptr);
      }
    } else if (TypeIs<EncodableMap>(video)) {
      GetUserVideo(constraints, stream, params, std::move(filter));
    }
  }

  base_->local_streams_[uuid] = stream;
  result->Success(EncodableValue(params));
}

void addDefaultAudioConstraints(
    scoped_refptr<RTCMediaConstraints> audioConstraints) {
  audioConstraints->AddOptionalConstraint("googNoiseSuppression", "true");
  audioConstraints->AddOptionalConstraint("googEchoCancellation", "true");
  audioConstraints->AddOptionalConstraint("echoCancellation", "true");
  audioConstraints->AddOptionalConstraint("googEchoCancellation2", "true");
  audioConstraints->AddOptionalConstraint("googDAEchoCancellation", "true");
}

std::string getSourceIdConstraint(const EncodableMap& mediaConstraints) {
  auto it = mediaConstraints.find(EncodableValue("optional"));
  if (it != mediaConstraints.end() && TypeIs<EncodableList>(it->second)) {
    EncodableList optional = GetValue<EncodableList>(it->second);
    for (size_t i = 0, size = optional.size(); i < size; i++) {
      if (TypeIs<EncodableMap>(optional[i])) {
        EncodableMap option = GetValue<EncodableMap>(optional[i]);
        auto it2 = option.find(EncodableValue("sourceId"));
        if (it2 != option.end() && TypeIs<std::string>(it2->second)) {
          return GetValue<std::string>(it2->second);
        }
      }
    }
  }
  return "";
}

std::string getDeviceIdConstraint(const EncodableMap& mediaConstraints) {
  auto it = mediaConstraints.find(EncodableValue("deviceId"));
  if (it != mediaConstraints.end() && TypeIs<std::string>(it->second)) {
    return GetValue<std::string>(it->second);
  }
  return "";
}

// Read a boolean APM flag from the audio constraint map, honoring both the
// modern ("echoCancellation") and legacy goog-prefixed ("googEchoCancellation")
// keys. Absent -> `fallback` (which is the pre-existing default so behavior is
// unchanged unless Dart explicitly sends the flag). This is what lets
// `getUserMedia({'audio': {'autoGainControl': false, ...}})` actually reach the
// native APM: without it CreateAudioSource() ran with the all-true default
// RTCAudioOptions and the constraint was a silent no-op (upstream PR #2068).
bool getAudioProcessingFlag(const EncodableMap& audioMap,
                            const std::string& key,
                            const std::string& googKey, bool fallback) {
  auto it = audioMap.find(EncodableValue(key));
  if (it != audioMap.end() && TypeIs<bool>(it->second)) {
    return GetValue<bool>(it->second);
  }
  it = audioMap.find(EncodableValue(googKey));
  if (it != audioMap.end() && TypeIs<bool>(it->second)) {
    return GetValue<bool>(it->second);
  }
  return fallback;
}

void FlutterMediaStream::GetUserAudio(const EncodableMap& constraints,
                                      scoped_refptr<RTCMediaStream> stream,
                                      EncodableMap& params) {
  bool enable_audio = false;
  scoped_refptr<RTCMediaConstraints> audioConstraints;
  std::string sourceId;
  std::string deviceId;
  // APM flags passed to CreateAudioSource. Default to the historical all-true
  // (highpass_filter stays at its RTCAudioOptions default) so a plain
  // `audio: true` or a map without these keys behaves exactly as before; only
  // an explicit `autoGainControl: false` (etc.) from Dart changes anything.
  RTCAudioOptions audio_options;
  auto it = constraints.find(EncodableValue("audio"));
  if (it != constraints.end()) {
    EncodableValue audio = it->second;
    if (TypeIs<bool>(audio)) {
      audioConstraints = RTCMediaConstraints::Create();
      addDefaultAudioConstraints(audioConstraints);
      enable_audio = GetValue<bool>(audio);
      sourceId = "";
      deviceId = "";
    }
    if (TypeIs<EncodableMap>(audio)) {
      EncodableMap localMap = GetValue<EncodableMap>(audio);
      sourceId = getSourceIdConstraint(localMap);
      deviceId = getDeviceIdConstraint(localMap);
      audioConstraints = base_->ParseMediaConstraints(localMap);
      // Map the getUserMedia audio-processing constraints onto the native APM
      // config. This is the ONLY runtime path (no libwebrtc rebuild) to turn
      // WebRTC's AGC off while keeping AEC + NS — CreateAudioSource forwards
      // these to AudioProcessing::Config's gain_controller1/echo_canceller/
      // noise_suppression. Absent keys keep the prior default (true).
      audio_options.echo_cancellation = getAudioProcessingFlag(
          localMap, "echoCancellation", "googEchoCancellation",
          audio_options.echo_cancellation);
      audio_options.auto_gain_control = getAudioProcessingFlag(
          localMap, "autoGainControl", "googAutoGainControl",
          audio_options.auto_gain_control);
      audio_options.noise_suppression = getAudioProcessingFlag(
          localMap, "noiseSuppression", "googNoiseSuppression",
          audio_options.noise_suppression);
      enable_audio = true;
    }
  }

  // Selecting audio input device by sourceId and audio output device by
  // deviceId

  if (enable_audio) {
    char strRecordingName[256] = {};
    char strRecordingGuid[256] = {};
    int playout_devices = base_->audio_device_->PlayoutDevices();
    int recording_devices = base_->audio_device_->RecordingDevices();

    for (uint16_t i = 0; i < recording_devices; i++) {
      base_->audio_device_->RecordingDeviceName(i, strRecordingName,
                                                strRecordingGuid);
      if (sourceId != "" &&
          sourceId ==
              SanitizeDeviceIdFromAudioBuffers(strRecordingName,
                                               strRecordingGuid)) {
        base_->audio_device_->SetRecordingDevice(i);
      }
    }

    if (sourceId == "" && recording_devices > 0) {
      base_->audio_device_->RecordingDeviceName(0, strRecordingName,
                                                strRecordingGuid);
      sourceId = SanitizeDeviceIdFromAudioBuffers(strRecordingName,
                                                  strRecordingGuid);
    }

    char strPlayoutName[256] = {};
    char strPlayoutGuid[256] = {};
    for (uint16_t i = 0; i < playout_devices; i++) {
      base_->audio_device_->PlayoutDeviceName(i, strPlayoutName,
                                              strPlayoutGuid);
      if (deviceId != "" &&
          deviceId ==
              SanitizeDeviceIdFromAudioBuffers(strPlayoutName,
                                               strPlayoutGuid)) {
        base_->audio_device_->SetPlayoutDevice(i);
#ifdef _WIN32
        base_->OnPlayoutDeviceChosen();
#endif
      }
    }

    scoped_refptr<RTCAudioSource> source = base_->factory_->CreateAudioSource(
        "audio_input", RTCAudioSource::SourceType::kMicrophone, audio_options);
    std::string uuid = base_->GenerateUUID();
    scoped_refptr<RTCAudioTrack> track =
        base_->factory_->CreateAudioTrack(source, uuid.c_str());

    std::string track_id = track->id().std_string();

    EncodableMap track_info;
    track_info[EncodableValue("id")] = EncodableValue(track->id().std_string());
    track_info[EncodableValue("label")] =
        EncodableValue(track->id().std_string());
    track_info[EncodableValue("kind")] =
        EncodableValue(track->kind().std_string());
    track_info[EncodableValue("enabled")] = EncodableValue(track->enabled());

    EncodableMap settings;
    settings[EncodableValue("deviceId")] =
        EncodableValue(SanitizeUtf8ForFlutter(sourceId));
    settings[EncodableValue("kind")] = EncodableValue("audioinput");
    // Report the ACTUAL applied APM flags (not hardcoded true) so Dart's
    // track.getSettings() reflects a requested autoGainControl:false etc.
    settings[EncodableValue("autoGainControl")] =
        EncodableValue(audio_options.auto_gain_control);
    settings[EncodableValue("echoCancellation")] =
        EncodableValue(audio_options.echo_cancellation);
    settings[EncodableValue("noiseSuppression")] =
        EncodableValue(audio_options.noise_suppression);
    settings[EncodableValue("channelCount")] = EncodableValue(1);
    settings[EncodableValue("latency")] = EncodableValue(0);
    track_info[EncodableValue("settings")] = EncodableValue(settings);

    EncodableList audioTracks;
    audioTracks.push_back(EncodableValue(track_info));
    params[EncodableValue("audioTracks")] = EncodableValue(audioTracks);
    stream->AddTrack(track);

    base_->local_tracks_[track->id().std_string()] = track;
  }
}

std::string getFacingMode(const EncodableMap& mediaConstraints) {
  return mediaConstraints.find(EncodableValue("facingMode")) !=
                 mediaConstraints.end()
             ? GetValue<std::string>(
                   mediaConstraints.find(EncodableValue("facingMode"))->second)
             : "";
}

EncodableValue getConstrainInt(const EncodableMap& constraints,
                               const std::string& key) {
  EncodableValue value;
  auto it = constraints.find(EncodableValue(key));
  if (it != constraints.end()) {
    if (TypeIs<int>(it->second)) {
      return it->second;
    }

    if (TypeIs<EncodableMap>(it->second)) {
      EncodableMap innerMap = GetValue<EncodableMap>(it->second);
      auto it2 = innerMap.find(EncodableValue("ideal"));
      if (it2 != innerMap.end() && TypeIs<int>(it2->second)) {
        return it2->second;
      }
    }
  }

  return EncodableValue();
}

void FlutterMediaStream::GetUserVideo(
    const EncodableMap& constraints,
    scoped_refptr<RTCMediaStream> stream,
    EncodableMap& params,
    std::unique_ptr<FlutterCameraFilter> filter) {
  EncodableMap video_constraints;
  EncodableMap video_mandatory;
  auto it = constraints.find(EncodableValue("video"));
  if (it != constraints.end() && TypeIs<EncodableMap>(it->second)) {
    video_constraints = GetValue<EncodableMap>(it->second);
    if (video_constraints.find(EncodableValue("mandatory")) !=
        video_constraints.end()) {
      video_mandatory = GetValue<EncodableMap>(
          video_constraints.find(EncodableValue("mandatory"))->second);
    }
  }

  std::string facing_mode = getFacingMode(video_constraints);
  // bool isFacing = facing_mode == "" || facing_mode != "environment";
  std::string sourceId = getSourceIdConstraint(video_constraints);

  EncodableValue widthValue = getConstrainInt(video_constraints, "width");

  if (widthValue == EncodableValue())
    widthValue = findEncodableValue(video_mandatory, "minWidth");

  if (widthValue == EncodableValue())
    widthValue = findEncodableValue(video_mandatory, "width");

  EncodableValue heightValue = getConstrainInt(video_constraints, "height");

  if (heightValue == EncodableValue())
    heightValue = findEncodableValue(video_mandatory, "minHeight");

  if (heightValue == EncodableValue())
    heightValue = findEncodableValue(video_mandatory, "height");

  EncodableValue fpsValue = getConstrainInt(video_constraints, "frameRate");

  if (fpsValue == EncodableValue())
    fpsValue = findEncodableValue(video_mandatory, "minFrameRate");

  if (fpsValue == EncodableValue())
    fpsValue = findEncodableValue(video_mandatory, "frameRate");

  scoped_refptr<RTCVideoCapturer> video_capturer;
  char strNameUTF8[256];
  char strGuidUTF8[256];
  int nb_video_devices = base_->video_device_->NumberOfDevices();

  int32_t width = toInt(widthValue, DEFAULT_WIDTH);
  int32_t height = toInt(heightValue, DEFAULT_HEIGHT);
  int32_t fps = toInt(fpsValue, DEFAULT_FPS);

  for (int i = 0; i < nb_video_devices; i++) {
    base_->video_device_->GetDeviceName(i, strNameUTF8, 256, strGuidUTF8, 256);
    if (sourceId != "" &&
        sourceId ==
            SanitizeDeviceIdFromVideoBuffers(strNameUTF8, strGuidUTF8)) {
      video_capturer =
          base_->video_device_->Create(strNameUTF8, i, width, height, fps);
      break;
    }
  }

  if (nb_video_devices == 0)
    return;

  if (!video_capturer.get()) {
    base_->video_device_->GetDeviceName(0, strNameUTF8, 128, strGuidUTF8, 128);
    sourceId = SanitizeDeviceIdFromVideoBuffers(strNameUTF8, strGuidUTF8);
    video_capturer =
        base_->video_device_->Create(strNameUTF8, 0, width, height, fps);
  }

  if (!video_capturer.get())
    return;

  // A camera that will not run in this mode, or is taken by another app, has to
  // read as no camera: a track that never sends a frame leaves the caller with a
  // black picture and no reason to try another mode.
  if (!video_capturer->StartCapture())
    return;

  const char* video_source_label = "video_input";
  scoped_refptr<RTCVideoSource> source = base_->factory_->CreateVideoSource(
      video_capturer, video_source_label,
      base_->ParseMediaConstraints(video_constraints));

  // The filter goes on while the source has no track yet, so nobody could have
  // seen a picture from before it.
  std::string uuid = base_->GenerateUUID();
  base_->video_sources_[uuid] = {source};
  // A camera opened without the key gets a gate too: blur asked for later must
  // be able to hold everything.
  const bool blur_named = filter != nullptr;
  if (!filter) filter = std::make_unique<FlutterCameraFilter>(nullptr, false);
  base_->SetCameraFilter(uuid, std::move(filter));

  scoped_refptr<RTCVideoTrack> track =
      base_->factory_->CreateVideoTrack(source, uuid.c_str());

  EncodableList videoTracks;
  EncodableMap info;
  info[EncodableValue("id")] = EncodableValue(track->id().std_string());
  info[EncodableValue("label")] = EncodableValue(track->id().std_string());
  info[EncodableValue("kind")] = EncodableValue(track->kind().std_string());
  info[EncodableValue("enabled")] = EncodableValue(track->enabled());

  EncodableMap settings;
  settings[EncodableValue("deviceId")] =
      EncodableValue(SanitizeUtf8ForFlutter(sourceId));
  settings[EncodableValue("kind")] = EncodableValue("videoinput");
  settings[EncodableValue("width")] = EncodableValue(width);
  settings[EncodableValue("height")] = EncodableValue(height);
  settings[EncodableValue("frameRate")] = EncodableValue(fps);
  if (blur_named) {
    settings[EncodableValue("backgroundBlur")] =
        EncodableValue(base_->CameraFilterForId(uuid)->on());
  }
  info[EncodableValue("settings")] = EncodableValue(settings);

  videoTracks.push_back(EncodableValue(info));
  params[EncodableValue("videoTracks")] = EncodableValue(videoTracks);

  stream->AddTrack(track);

  base_->local_tracks_[track->id().std_string()] = track;
  base_->video_capturers_[track->id().std_string()] = video_capturer;
}

void FlutterMediaStream::CameraBlurSet(
    const std::string& track_id,
    bool on,
    std::unique_ptr<MethodResultProxy> result) {
  FlutterCameraFilter* filter = base_->CameraFilterForId(track_id);
  if (filter == nullptr || !filter->SetOn(on)) {
    result->Error(kBlurUnavailable, kNoBlur);
    return;
  }
  EncodableMap answer;
  answer[EncodableValue("on")] = EncodableValue(on);
  result->Success(EncodableValue(answer));
}

void FlutterMediaStream::CameraBlurStats(
    const std::string& track_id,
    std::unique_ptr<MethodResultProxy> result) {
  FlutterCameraFilter* filter = base_->CameraFilterForId(track_id);
  if (filter == nullptr) {
    result->Error(kBlurUnavailable, kNoBlur);
    return;
  }
  const FlutterCameraFilter::State now = filter->Snapshot();
  EncodableMap stats;
  stats[EncodableValue("on")] = EncodableValue(now.on);
  stats[EncodableValue("level")] = EncodableValue(static_cast<int>(now.level));
  stats[EncodableValue("trouble")] =
      EncodableValue(static_cast<int>(now.trouble));
  stats[EncodableValue("wants30")] = EncodableValue(now.wants_30 ? 1 : 0);
  stats[EncodableValue("width")] = EncodableValue(now.width);
  stats[EncodableValue("height")] = EncodableValue(now.height);
  stats[EncodableValue("msAverage")] = EncodableValue(now.ms_average);
  stats[EncodableValue("sent")] = EncodableValue(now.sent);
  stats[EncodableValue("held")] = EncodableValue(now.held);
  stats[EncodableValue("msSinceSent")] = EncodableValue(now.ms_since_sent);
  result->Success(EncodableValue(stats));
}

void FlutterMediaStream::GetSources(std::unique_ptr<MethodResultProxy> result) {
  EncodableList sources;

  int nb_audio_devices = base_->audio_device_->RecordingDevices();
  char strNameUTF8[RTCAudioDevice::kAdmMaxDeviceNameSize + 1] = {0};
  char strGuidUTF8[RTCAudioDevice::kAdmMaxGuidSize + 1] = {0};

  for (uint16_t i = 0; i < nb_audio_devices; i++) {
    base_->audio_device_->RecordingDeviceName(i, strNameUTF8, strGuidUTF8);
    std::string device_id =
        SanitizeDeviceIdFromAudioBuffers(strNameUTF8, strGuidUTF8);
    EncodableMap audio;
    audio[EncodableValue("label")] = EncodableValue(SanitizeLabel(strNameUTF8));
    audio[EncodableValue("deviceId")] = EncodableValue(device_id);
    audio[EncodableValue("facing")] = "";
    audio[EncodableValue("kind")] = "audioinput";
    sources.push_back(EncodableValue(audio));
  }

  nb_audio_devices = base_->audio_device_->PlayoutDevices();
  for (uint16_t i = 0; i < nb_audio_devices; i++) {
    base_->audio_device_->PlayoutDeviceName(i, strNameUTF8, strGuidUTF8);
    std::string device_id =
        SanitizeDeviceIdFromAudioBuffers(strNameUTF8, strGuidUTF8);
    EncodableMap audio;
    audio[EncodableValue("label")] = EncodableValue(SanitizeLabel(strNameUTF8));
    audio[EncodableValue("deviceId")] = EncodableValue(device_id);
    audio[EncodableValue("facing")] = "";
    audio[EncodableValue("kind")] = "audiooutput";
    sources.push_back(EncodableValue(audio));
  }

  int nb_video_devices = base_->video_device_->NumberOfDevices();
  for (int i = 0; i < nb_video_devices; i++) {
    base_->video_device_->GetDeviceName(i, strNameUTF8, 128, strGuidUTF8, 128);
    EncodableMap video;
    video[EncodableValue("label")] = EncodableValue(SanitizeLabel(strNameUTF8));
    video[EncodableValue("deviceId")] = EncodableValue(
        SanitizeDeviceIdFromVideoBuffers(strNameUTF8, strGuidUTF8));
    video[EncodableValue("facing")] = i == 1 ? "front" : "back";
    video[EncodableValue("kind")] = "videoinput";
    sources.push_back(EncodableValue(video));
  }
  EncodableMap params;
  params[EncodableValue("sources")] = EncodableValue(sources);
  result->Success(EncodableValue(params));
}

void FlutterMediaStream::SelectAudioOutput(
    const std::string& device_id,
    std::unique_ptr<MethodResultProxy> result) {
#ifdef __linux__
  SelectPulseDevice(base_, base_->task_runner_, device_id, false, std::move(result));
  return;
#endif
  char deviceName[256];
  char deviceGuid[256];
  int playout_devices = base_->audio_device_->PlayoutDevices();
  bool found = false;
  for (uint16_t i = 0; i < playout_devices; i++) {
    base_->audio_device_->PlayoutDeviceName(i, deviceName, deviceGuid);
    std::string cur_device_id =
        SanitizeDeviceIdFromAudioBuffers(deviceName, deviceGuid);
    if (device_id != "" && device_id == cur_device_id) {
      base_->audio_device_->SetPlayoutDevice(i);
#ifdef _WIN32
      base_->OnPlayoutDeviceChosen();
#endif
      found = true;
      break;
    }
  }
  if (!found) {
    result->Error("Bad Arguments",
                  "Not found device id: " + SanitizeUtf8ForFlutter(device_id));
    return;
  }
  result->Success();
}

void FlutterMediaStream::SelectAudioInput(
    const std::string& device_id,
    std::unique_ptr<MethodResultProxy> result) {
#ifdef __linux__
  SelectPulseDevice(base_, base_->task_runner_, device_id, true, std::move(result));
  return;
#endif
  char deviceName[256];
  char deviceGuid[256];
  int playout_devices = base_->audio_device_->RecordingDevices();
  bool found = false;
  for (uint16_t i = 0; i < playout_devices; i++) {
    base_->audio_device_->RecordingDeviceName(i, deviceName, deviceGuid);
    std::string cur_device_id =
        SanitizeDeviceIdFromAudioBuffers(deviceName, deviceGuid);
    if (device_id != "" && device_id == cur_device_id) {
      base_->audio_device_->SetRecordingDevice(i);
      found = true;
      break;
    }
  }
  if (!found) {
    result->Error("Bad Arguments",
                  "Not found device id: " + SanitizeUtf8ForFlutter(device_id));
    return;
  }
  result->Success();
}

void FlutterMediaStream::MediaStreamGetTracks(
    const std::string& stream_id,
    std::unique_ptr<MethodResultProxy> result) {
  scoped_refptr<RTCMediaStream> stream = base_->MediaStreamForId(stream_id);

  if (stream) {
    EncodableMap params;
    EncodableList audioTracks;

    auto audio_tracks = stream->audio_tracks();
    for (auto track : audio_tracks.std_vector()) {
      base_->local_tracks_[track->id().std_string()] = track;
      EncodableMap info;
      info[EncodableValue("id")] = EncodableValue(track->id().std_string());
      info[EncodableValue("label")] = EncodableValue(track->id().std_string());
      info[EncodableValue("kind")] = EncodableValue(track->kind().std_string());
      info[EncodableValue("enabled")] = EncodableValue(track->enabled());
      info[EncodableValue("remote")] = EncodableValue(true);
      info[EncodableValue("readyState")] = "live";
      audioTracks.push_back(EncodableValue(info));
    }
    params[EncodableValue("audioTracks")] = EncodableValue(audioTracks);

    EncodableList videoTracks;
    auto video_tracks = stream->video_tracks();
    for (auto track : video_tracks.std_vector()) {
      base_->local_tracks_[track->id().std_string()] = track;
      EncodableMap info;
      info[EncodableValue("id")] = EncodableValue(track->id().std_string());
      info[EncodableValue("label")] = EncodableValue(track->id().std_string());
      info[EncodableValue("kind")] = EncodableValue(track->kind().std_string());
      info[EncodableValue("enabled")] = EncodableValue(track->enabled());
      info[EncodableValue("remote")] = EncodableValue(true);
      info[EncodableValue("readyState")] = "live";
      videoTracks.push_back(EncodableValue(info));
    }

    params[EncodableValue("videoTracks")] = EncodableValue(videoTracks);

    result->Success(EncodableValue(params));
  } else {
    result->Error("MediaStreamGetTracksFailed",
                  "MediaStreamGetTracks() media stream is null !");
  }
}

void FlutterMediaStream::MediaStreamDispose(
    const std::string& stream_id,
    std::unique_ptr<MethodResultProxy> result) {
  scoped_refptr<RTCMediaStream> stream = base_->MediaStreamForId(stream_id);

  if (!stream) {
    result->Error("MediaStreamDisposeFailed",
                  "stream [" + stream_id + "] not found!");
    return;
  }

  // Same proof as MediaStreamTrackDispose below: even the track-vector
  // getters hop onto the signaling thread, so the whole walk runs on the
  // worker. In the normal flow every track was already stopped
  // (trackDispose) and both vectors are empty. Leftover tracks — a stream
  // disposed without stopping its tracks first — are removed on the worker,
  // and their map entries (platform-thread state) are cleaned up back on
  // the platform thread via task_runner.
  FlutterWebRTCBase* base = base_;
  TaskRunner* task_runner = base_->task_runner_;
  base_->RemoveStreamForId(stream_id);
  base_->audio_op_queue().Post("streamDispose", [base, task_runner, stream]() {
    std::vector<std::string> leftover_ids;
    for (auto track : stream->audio_tracks().std_vector()) {
      leftover_ids.push_back(track->id().std_string());
      stream->RemoveTrack(track);
    }
    for (auto track : stream->video_tracks().std_vector()) {
      leftover_ids.push_back(track->id().std_string());
      stream->RemoveTrack(track);
    }
    if (!leftover_ids.empty() && task_runner != nullptr) {
      task_runner->EnqueueTask([base, leftover_ids]() {
        for (auto& id : leftover_ids) {
          auto vc = base->video_capturers_.find(id);
          if (vc != base->video_capturers_.end()) {
            if (vc->second->CaptureStarted()) {
              vc->second->StopCapture();
            }
            base->video_capturers_.erase(vc);
          }
          base->RemoveMediaTrackForId(id);
        }
      });
    }
  });
  result->Success();
}

void FlutterMediaStream::CreateLocalMediaStream(
    std::unique_ptr<MethodResultProxy> result) {
  std::string uuid = base_->GenerateUUID();
  scoped_refptr<RTCMediaStream> stream =
      base_->factory_->CreateStream(uuid.c_str());

  EncodableMap params;
  params[EncodableValue("streamId")] = EncodableValue(uuid);

  base_->local_streams_[uuid] = stream;
  result->Success(EncodableValue(params));
}

void FlutterMediaStream::MediaStreamTrackSetEnable(
    const std::string& track_id,
    std::unique_ptr<MethodResultProxy> result) {
  result->NotImplemented();
}

void FlutterMediaStream::MediaStreamTrackSwitchCamera(
    const std::string& track_id,
    std::unique_ptr<MethodResultProxy> result) {
  result->NotImplemented();
}

void FlutterMediaStream::MediaStreamTrackDispose(
    const std::string& track_id,
    std::unique_ptr<MethodResultProxy> result) {
  // PROVEN by sentinel (641 ms on the build that offloaded only
  // RemoveTrack): the track-vector GETTERS hop onto the signaling thread
  // too, so for audio the ENTIRE stream walk runs on the worker. The
  // platform thread only snapshots refptrs out of the maps (no libwebrtc
  // calls). Camera tracks are classified WITHOUT touching libwebrtc — by
  // their video_capturers_ entry — and keep the fully synchronous path
  // (capturer lifecycle stays platform-thread work).
  auto vc = base_->video_capturers_.find(track_id);
  if (vc != base_->video_capturers_.end()) {
    for (auto it : base_->local_streams_) {
      auto stream = it.second;
      auto video_tracks = stream->video_tracks();
      for (auto track : video_tracks.std_vector()) {
        if (track->id().std_string() == track_id) {
          stream->RemoveTrack(track);
        }
      }
    }
    auto video_capture = vc->second;
    if (video_capture->CaptureStarted()) {
      video_capture->StopCapture();
    }
    base_->video_capturers_.erase(track_id);
  } else {
    // Audio (or a capturer-less video track, e.g. screen share): the walk
    // and removal run off the platform thread. The lambda's stream refptrs
    // keep every touched object alive until the removals have run.
    std::vector<scoped_refptr<RTCMediaStream>> streams;
    for (auto it : base_->local_streams_) {
      streams.push_back(it.second);
    }
    base_->audio_op_queue().Post("trackDispose", [streams, track_id]() {
      for (auto stream : streams) {
        for (auto track : stream->audio_tracks().std_vector()) {
          if (track->id().std_string() == track_id) {
            stream->RemoveTrack(track);
          }
        }
        for (auto track : stream->video_tracks().std_vector()) {
          if (track->id().std_string() == track_id) {
            stream->RemoveTrack(track);
          }
        }
      }
    });
  }
  base_->RemoveMediaTrackForId(track_id);
  result->Success();
}
}  // namespace flutter_webrtc_plugin
