#include "flutter_share_audio.h"

#include <cstdio>
#include <utility>
#include <vector>

#include "flutter_utf8_sanitize.h"
#include "hollow_helper_pipe.h"
#include "hollow_share_feed.h"
#include "rtc_rtp_sender.h"

namespace flutter_webrtc_plugin {

FlutterShareAudio::FlutterShareAudio(FlutterWebRTCBase* base) : base_(base) {}

FlutterShareAudio::~FlutterShareAudio() {
  closing_ = true;
  DisposeAllShareAudioTracks();
  worker_.Shutdown();
}

void FlutterShareAudio::PostSource(const char* op, std::shared_ptr<Share> share,
                                   const EncodableMap& source,
                                   std::function<void(bool started, int run)> done) {
  std::string exe = findString(source, "exe");
  std::vector<std::string> args;
  for (const EncodableValue& arg : findList(source, "args")) {
    if (TypeIs<std::string>(arg)) args.push_back(GetValue<std::string>(arg));
  }
  worker_.Post(op, [this, share = std::move(share), exe = std::move(exe),
                    args = std::move(args), done = std::move(done)]() {
    // The old helper is gone before the new one starts: two never feed one
    // track, and the caller may disarm the voice redirect after the answer.
    if (share->helper) share->helper->Stop();
    share->feed->HelperGone();
    bool started = false;
    if (!exe.empty() && !closing_) {
      const int run = ++share->run;
      const std::string id = share->id;
      HelperPipe::Events events;
      events.ended = [this, id, run, feed = share->feed] {
        feed->HelperGone();
        Say("shareAudioEnded", id, "run", EncodableValue(run));
      };
      events.log = [this, id](const std::string& line) {
        Say("shareAudioLog", id, "line",
            EncodableValue(SanitizeUtf8ForFlutter(line)));
      };
      share->helper = std::make_shared<HelperPipe>(std::move(events));
      started = share->helper->Start(exe, args, share->feed);
    }
    if (!closing_) done(started, share->run);
  });
}

void FlutterShareAudio::PostEnd(std::shared_ptr<Share> share,
                                std::function<void()> done) {
  worker_.Post("shareAudioDispose", [this, share = std::move(share),
                                     done = std::move(done)]() {
    if (share->helper) share->helper->Stop();
    share->feed->Close();
    if (!closing_ && done) done();
  });
}

void FlutterShareAudio::Say(const char* event, const std::string& track_id,
                            const char* key, const EncodableValue& value) {
  if (closing_) return;
  EncodableMap info;
  info[EncodableValue("event")] = EncodableValue(event);
  info[EncodableValue("trackId")] = EncodableValue(track_id);
  info[EncodableValue(key)] = value;
  base_->event_channel()->Success(EncodableValue(info));
}

void FlutterShareAudio::CreateShareAudioTrack(
    const EncodableMap& params, std::unique_ptr<MethodResultProxy> result) {
  // Echo cancelling, gain and noise suppression are for a microphone; on music
  // they pump and eat it.
  RTCAudioOptions options;
  options.echo_cancellation = false;
  options.auto_gain_control = false;
  options.noise_suppression = false;
  options.highpass_filter = false;
  const std::string track_id = base_->GenerateUUID();
  auto share = std::make_shared<Share>();
  share->id = track_id;
  share->source = base_->factory_->CreateAudioSource(
      ("share_audio_" + track_id).c_str(), RTCAudioSource::SourceType::kCustom,
      options);
  if (share->source) {
    share->track =
        base_->factory_->CreateAudioTrack(share->source, track_id.c_str());
  }
  if (!share->track) {
    result->Error("createShareAudioTrackFailed", "no audio track");
    return;
  }
  share->feed = new RefCountedObject<ShareFeed>(share->source);
  shares_[track_id] = share;
  base_->local_tracks_[track_id] = share->track;
  std::shared_ptr<MethodResultProxy> answer(std::move(result));
  PostSource("shareAudioCreate", share, params, [track_id, answer](bool started, int run) {
    EncodableMap map;
    map[EncodableValue("trackId")] = EncodableValue(track_id);
    map[EncodableValue("started")] = EncodableValue(started);
    map[EncodableValue("run")] = EncodableValue(run);
    answer->Success(EncodableValue(map));
  });
}

void FlutterShareAudio::SetShareAudioSource(
    const EncodableMap& params, std::unique_ptr<MethodResultProxy> result) {
  const auto it = shares_.find(findString(params, "trackId"));
  if (it == shares_.end()) {
    result->Error("shareAudioTrackNotFound", "no such share audio track");
    return;
  }
  std::shared_ptr<MethodResultProxy> answer(std::move(result));
  PostSource("shareAudioSource", it->second, findMap(params, "source"),
             [answer](bool started, int run) {
               EncodableMap map;
               map[EncodableValue("started")] = EncodableValue(started);
               map[EncodableValue("run")] = EncodableValue(run);
               answer->Success(EncodableValue(map));
             });
}

bool FlutterShareAudio::SentByAnyConnection(const std::string& track_id) const {
  for (const auto& connection : base_->peerconnections_) {
    auto senders = connection.second->senders();
    for (scoped_refptr<RTCRtpSender> sender : senders.std_vector()) {
      scoped_refptr<RTCMediaTrack> track = sender->track();
      if (track && track->id().std_string() == track_id) return true;
    }
  }
  return false;
}

void FlutterShareAudio::DisposeShareAudioTrack(
    const std::string& track_id, std::unique_ptr<MethodResultProxy> result) {
  const auto it = shares_.find(track_id);
  if (it == shares_.end()) {
    result->Error("shareAudioTrackNotFound", "no such share audio track");
    return;
  }
  const std::shared_ptr<Share> share = it->second;
  const bool sent = SentByAnyConnection(track_id);
  if (sent) {
    std::fprintf(stderr,
                 "[SHARE-AUDIO] track kept: a connection still sends it\n");
  } else {
    shares_.erase(it);
    base_->local_tracks_.erase(track_id);
  }
  std::shared_ptr<MethodResultProxy> answer(std::move(result));
  PostEnd(share, [sent, answer] {
    EncodableMap map;
    map[EncodableValue("disposed")] = EncodableValue(!sent);
    answer->Success(EncodableValue(map));
  });
}

bool FlutterShareAudio::OwnsShareAudioTrack(const std::string& track_id) const {
  return shares_.find(track_id) != shares_.end();
}

void FlutterShareAudio::DisposeAllShareAudioTracks() {
  for (const auto& share : shares_) {
    base_->local_tracks_.erase(share.first);
    PostEnd(share.second, nullptr);
  }
  shares_.clear();
}

}  // namespace flutter_webrtc_plugin
