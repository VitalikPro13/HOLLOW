#ifndef FLUTTER_SHARE_AUDIO_HXX
#define FLUTTER_SHARE_AUDIO_HXX

#include <atomic>
#include <functional>
#include <map>
#include <memory>
#include <string>

#include "flutter_common.h"
#include "flutter_webrtc_base.h"

#include "rtc_audio_source.h"
#include "rtc_audio_track.h"

namespace flutter_webrtc_plugin {

class HelperPipe;
class ShareFeed;

// The sound of a screen share as a local audio track. One track lives for the
// whole share; only the helper process behind it changes with the source, and
// the track carries silence while there is none. Its
// table is its own: no screen capture's stop and no stream's dispose reaches
// it. Everything here is called on the platform thread, and helpers start and
// stop on this class's worker, in call order.
class FlutterShareAudio {
 public:
  explicit FlutterShareAudio(FlutterWebRTCBase* base);
  // Ends every helper before it returns.
  ~FlutterShareAudio();

  // {exe, args} -> {trackId, started, run}. The track exists either way; without
  // a helper it is silent until setShareAudioSource gives it one. `run` counts
  // the helpers of a track: the event `shareAudioEnded` {trackId, run} says that
  // one ended although nobody stopped it, and can come before the answer that
  // it started. `shareAudioLog` {trackId, line} is what a helper says.
  void CreateShareAudioTrack(const EncodableMap& params,
                             std::unique_ptr<MethodResultProxy> result);

  // {trackId, source: {exe, args} or null} -> {started, run}. No frame of the
  // old source follows the answer.
  void SetShareAudioSource(const EncodableMap& params,
                           std::unique_ptr<MethodResultProxy> result);

  // {trackId} -> {disposed}. The helper ends in every case. False = an open
  // connection still sends the track: it stays, without sound or silence, to be
  // disposed later.
  void DisposeShareAudioTrack(const std::string& track_id,
                              std::unique_ptr<MethodResultProxy> result);

  bool OwnsShareAudioTrack(const std::string& track_id) const;

  // The Dart side that made the tracks is gone (a hot restart).
  void DisposeAllShareAudioTracks();

 private:
  struct Share {
    scoped_refptr<RTCAudioSource> source;
    scoped_refptr<RTCAudioTrack> track;
    std::string id;
    // Between the helpers and `source`; closed with the share.
    scoped_refptr<ShareFeed> feed;
    // Worker thread only.
    std::shared_ptr<HelperPipe> helper;
    int run = 0;
  };

  // Queues the switch to `source` (an empty exe: silence).
  void PostSource(const char* op, std::shared_ptr<Share> share,
                  const EncodableMap& source,
                  std::function<void(bool started, int run)> done);
  // Queues the end of `share`: its helper, then its silence.
  void PostEnd(std::shared_ptr<Share> share, std::function<void()> done);
  // Any thread.
  void Say(const char* event, const std::string& track_id, const char* key,
           const EncodableValue& value);
  bool SentByAnyConnection(const std::string& track_id) const;

  FlutterWebRTCBase* base_;
  std::map<std::string, std::shared_ptr<Share>> shares_;
  // Set once the engine may be going: a late answer is dropped, not sent.
  std::atomic<bool> closing_{false};
  // LAST member: its end runs what is queued, then joins.
  HollowAudioOpQueue worker_;
};

}  // namespace flutter_webrtc_plugin

#endif  // !FLUTTER_SHARE_AUDIO_HXX
