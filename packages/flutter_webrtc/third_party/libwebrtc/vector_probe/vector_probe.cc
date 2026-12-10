// Probes libwebrtc's portable::vector across the library boundary, built the
// way the plugin is (this compiler, ../include, the vendored binary in ../lib):
// vectors libwebrtc returns are freed here, vectors made here are freed in
// libwebrtc (MSVC destroys a by-value argument in the callee), and copies and
// moves on both sides free what they replace. Each array must be freed by the
// library that allocated it, so a wrong-heap free crashes (Windows debug CRT)
// and a skipped one shows up as memory growth. First it checks that a stream
// lists each added track once, as the caller's object, and that a
// portable::string survives self-assignment.
//   vector_probe [rounds]   exit 0 = PASS, 1 = FAIL (leak or wrong content)
// See BUILDING.md for the build lines.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#ifdef _WIN32
#include <windows.h>
#include <crtdbg.h>
#include <psapi.h>
#else
#include <malloc.h>
#endif

#include "libwebrtc.h"
#include "rtc_audio_source.h"
#include "rtc_audio_track.h"
#include "rtc_media_stream.h"
#include "rtc_mediaconstraints.h"
#include "rtc_peerconnection_factory.h"
#include "rtc_rtp_parameters.h"
#include "rtc_rtp_transceiver.h"
#include "rtc_video_source.h"
#include "rtc_video_track.h"

using namespace libwebrtc;

namespace {

int failures = 0;

void Expect(bool ok, const char* what) {
  if (!ok) {
    if (failures++ < 5) std::fprintf(stderr, "FAIL: %s\n", what);
  }
}

// Bytes this process holds on the heap: what libwebrtc's allocator and ours
// have handed out and not taken back.
long long HeapBytes() {
#ifdef _WIN32
  PROCESS_MEMORY_COUNTERS_EX pmc = {};
  GetProcessMemoryInfo(GetCurrentProcess(),
                       reinterpret_cast<PROCESS_MEMORY_COUNTERS*>(&pmc),
                       sizeof(pmc));
  return static_cast<long long>(pmc.PrivateUsage);
#else
  struct mallinfo2 mi = mallinfo2();
  return static_cast<long long>(mi.uordblks + mi.hblkhd);
#endif
}

}  // namespace

int main(int argc, char** argv) {
#ifdef _WIN32
  // A debug CRT reports a wrong-heap free on stderr and aborts, never a dialog.
  _CrtSetReportMode(_CRT_ASSERT, _CRTDBG_MODE_FILE);
  _CrtSetReportFile(_CRT_ASSERT, _CRTDBG_FILE_STDERR);
  _CrtSetReportMode(_CRT_ERROR, _CRTDBG_MODE_FILE);
  _CrtSetReportFile(_CRT_ERROR, _CRTDBG_FILE_STDERR);
  _set_abort_behavior(0, _WRITE_ABORT_MSG | _CALL_REPORTFAULT);
  SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
#endif
  const long rounds = argc > 1 ? std::atol(argv[1]) : 100000;

  if (!LibWebRTC::Initialize()) {
    std::fprintf(stderr, "FAIL: LibWebRTC::Initialize\n");
    return 1;
  }
  scoped_refptr<RTCPeerConnectionFactory> factory =
      LibWebRTC::CreateRTCPeerConnectionFactory();
  if (!factory || !factory->Initialize()) {
    std::fprintf(stderr, "FAIL: factory Initialize\n");
    return 1;
  }
  scoped_refptr<RTCMediaStream> stream = factory->CreateStream("probe");
  scoped_refptr<RTCAudioSource> source =
      factory->CreateAudioSource("probe", RTCAudioSource::SourceType::kCustom);
  scoped_refptr<RTCAudioTrack> track =
      factory->CreateAudioTrack(source, "probe-audio");
  Expect(stream->AddTrack(track), "AddTrack");

  // One AddTrack lists the track once, as the caller's object; adds and
  // removes of other tracks keep the objects already listed.
  {
    Expect(stream->audio_tracks().size() == 1, "one AddTrack, one audio track");
    Expect(stream->audio_tracks()[0].get() == track.get(),
           "the caller's audio track object is the listed one");
    Expect(!stream->AddTrack(track) && stream->audio_tracks().size() == 1,
           "a second AddTrack of the same track lists nothing");
    scoped_refptr<RTCVideoSource> video_source =
        factory->CreateCustomVideoSource("probe-video",
                                         RTCMediaConstraints::Create());
    scoped_refptr<RTCVideoTrack> video1 =
        factory->CreateVideoTrack(video_source, "probe-video-1");
    scoped_refptr<RTCVideoTrack> video2 =
        factory->CreateVideoTrack(video_source, "probe-video-2");
    Expect(stream->AddTrack(video1), "AddTrack video");
    Expect(stream->video_tracks().size() == 1, "one AddTrack, one video track");
    Expect(stream->video_tracks()[0].get() == video1.get(),
           "the caller's video track object is the listed one");
    Expect(stream->audio_tracks()[0].get() == track.get(),
           "a video add keeps the listed audio object");
    Expect(stream->tracks().size() == 2, "tracks() lists audio and video once");
    Expect(stream->AddTrack(video2) && stream->video_tracks().size() == 2,
           "a second video track");
    Expect(stream->video_tracks()[0].get() == video1.get() &&
               stream->video_tracks()[1].get() == video2.get(),
           "both video objects stay listed");
    Expect(stream->RemoveTrack(video1) && stream->video_tracks().size() == 1 &&
               stream->video_tracks()[0].get() == video2.get(),
           "RemoveTrack drops only that track");
    Expect(stream->FindVideoTrack("probe-video-2").get() == video2.get(),
           "FindVideoTrack finds the listed object");
    Expect(stream->RemoveTrack(video2) && stream->video_tracks().size() == 0,
           "RemoveTrack of the last video track");
    for (int i = 0; i < 200; ++i) {
      stream->RemoveTrack(track);
      stream->AddTrack(track);
    }
    Expect(stream->audio_tracks().size() == 1 &&
               stream->audio_tracks()[0].get() == track.get() &&
               stream->FindAudioTrack("probe-audio").get() == track.get(),
           "remove and re-add list the caller's object once");
  }

  {
    string text(std::string(100, 's'));
    string& alias = text;
    text = alias;
    Expect(text.std_string() == std::string(100, 's'),
           "portable::string self-assignment keeps the text");
  }

  // One id fits portable::string's inline buffer, one does not.
  const std::string long_id(100, 'x');
  vector<string> ids(std::vector<string>{string("short"), string(long_id)});
  scoped_refptr<RTCRtpEncodingParameters> enc =
      RTCRtpEncodingParameters::Create();
  vector<scoped_refptr<RTCRtpEncodingParameters>> encs(
      std::vector<scoped_refptr<RTCRtpEncodingParameters>>{enc, enc});
  scoped_refptr<RTCRtpTransceiverInit> init = RTCRtpTransceiverInit::Create(
      RTCRtpTransceiverDirection::kSendRecv, ids, encs);

  std::printf("setup done: %zu audio tracks\n", stream->audio_tracks().size());
  std::fflush(stdout);

  auto round = [&] {
    {
      vector<scoped_refptr<RTCAudioTrack>> audio = stream->audio_tracks();
      Expect(audio.size() == 1, "audio_tracks size");
    }
    {
      vector<scoped_refptr<RTCMediaTrack>> all = stream->tracks();
      Expect(all.size() == stream->audio_tracks().size(), "tracks size");
    }
    {
      const vector<string> got = init->stream_ids();
      Expect(got.size() == 2 && got[1].std_string() == long_id,
             "stream_ids content");
    }
    {
      const vector<scoped_refptr<RTCRtpEncodingParameters>> got =
          init->send_encodings();
      Expect(got.size() == 2, "send_encodings size");
    }
    init->set_stream_ids(ids);
    init->set_send_encodings(encs);
    {
      vector<string> copy = init->stream_ids();
      vector<string> other(std::vector<string>{string("a")});
      other = copy;   // replaces a smaller array
      copy = vector<string>(std::vector<string>{string("b")});  // a larger one
      vector<string> moved;
      moved = other.move();
      Expect(moved.size() == 2 && other.size() == 0, "move");
      moved.clear();
      moved = copy;
    }
  };

  for (int i = 0; i < 2000; ++i) round();
  const long long before = HeapBytes();
  for (long i = 0; i < rounds; ++i) round();
  const long long after = HeapBytes();
  const long long growth = after - before;
  const double per_round = rounds > 0 ? double(growth) / double(rounds) : 0.0;
  std::printf("rounds %ld heap %lld -> %lld growth %lld bytes (%.1f per round)\n",
              rounds, before, after, growth, per_round);
  // Each round makes 8 vectors; a leak of even one array costs 16+ bytes.
  Expect(per_round < 4.0, "heap grows: a vector array leaks");

  init = nullptr;
  enc = nullptr;
  track = nullptr;
  source = nullptr;
  stream = nullptr;
  factory = nullptr;
  LibWebRTC::Terminate();
  std::printf(failures == 0 ? "PASS vector_probe\n" : "FAIL vector_probe\n");
  return failures == 0 ? 0 : 1;
}
