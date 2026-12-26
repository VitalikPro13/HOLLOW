// Probes item 15 against a vendored binary, built the way the plugin is (this
// compiler, ../include, ../lib): the plugin's Windows publish worker calls
// AddTrack/AddTransceiver on its own thread while the platform thread may
// close the connection.
//   publish_probe closed      close first, then every publish call from a
//                             worker thread: each must refuse (null), never
//                             touch the dropped connection
//   publish_probe race [N]    N rounds of a worker publishing while the main
//                             thread closes after a varying delay
// Exit 0 = PASS, 1 = FAIL; a crash is a FAIL too. See BUILDING.md.
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

#ifdef _WIN32
#include <windows.h>
#include <crtdbg.h>
#endif

#include "libwebrtc.h"
#include "rtc_audio_source.h"
#include "rtc_audio_track.h"
#include "rtc_mediaconstraints.h"
#include "rtc_peerconnection.h"
#include "rtc_peerconnection_factory.h"
#include "rtc_rtp_parameters.h"
#include "rtc_rtp_sender.h"
#include "rtc_rtp_transceiver.h"
#include "rtc_types.h"

using namespace libwebrtc;

namespace {

int failures = 0;

void Expect(bool ok, const char* what) {
  if (!ok) {
    if (failures++ < 5) std::fprintf(stderr, "FAIL: %s\n", what);
  }
}

struct Probe {
  scoped_refptr<RTCPeerConnectionFactory> factory;
  scoped_refptr<RTCAudioTrack> track;
  scoped_refptr<RTCRtpTransceiverInit> init;
};

scoped_refptr<RTCPeerConnection> NewConnection(const Probe& p) {
  RTCConfiguration config;
  return p.factory->Create(config, RTCMediaConstraints::Create());
}

// Every publish call the plugin's worker makes; returns how many succeeded.
int PublishAll(const Probe& p, scoped_refptr<RTCPeerConnection> pc) {
  int added = 0;
  std::vector<string> ids{string("probe")};
  if (pc->AddTrack(p.track, vector<string>(ids)).get()) ++added;
  if (pc->AddTransceiver(p.track).get()) ++added;
  if (pc->AddTransceiver(p.track, p.init).get()) ++added;
  if (pc->AddTransceiver(RTCMediaType::AUDIO).get()) ++added;
  if (pc->AddTransceiver(RTCMediaType::VIDEO, p.init).get()) ++added;
  return added;
}

int Closed(const Probe& p) {
  scoped_refptr<RTCPeerConnection> pc = NewConnection(p);
  Expect(pc.get() != nullptr, "create connection");
  if (!pc.get()) return 1;
  // An open connection publishes: the calls below are the ones under test.
  Expect(PublishAll(p, pc) > 0, "an open connection takes a publish");
  pc->Close();
  int added = -1;
  // The worker, started after the platform thread handled the close.
  std::thread worker([&] { added = PublishAll(p, pc); });
  worker.join();
  Expect(added == 0, "a closed connection refuses every publish");
  std::printf("closed: %d of 5 publishes after close\n", added);
  return failures == 0 ? 0 : 1;
}

int Race(const Probe& p, long rounds) {
  long published = 0;
  for (long i = 0; i < rounds; ++i) {
    scoped_refptr<RTCPeerConnection> pc = NewConnection(p);
    if (!pc.get()) {
      Expect(false, "create connection");
      break;
    }
    // The worker owns its reference, as the plugin's does since #2145.
    scoped_refptr<RTCPeerConnection> worker_ref = pc;
    std::thread worker([&p, worker_ref, &published] {
      published += PublishAll(p, worker_ref);
    });
    // 0 to ~2 ms: before the worker starts, during its calls, after them.
    const long delay_us = (i * 97) % 2000;
    std::this_thread::sleep_for(std::chrono::microseconds(delay_us));
    pc->Close();
    pc = nullptr;
    worker.join();
  }
  std::printf("race: %ld rounds, %ld publishes landed\n", rounds, published);
  return failures == 0 ? 0 : 1;
}

}  // namespace

int main(int argc, char** argv) {
#ifdef _WIN32
  _CrtSetReportMode(_CRT_ASSERT, _CRTDBG_MODE_FILE);
  _CrtSetReportFile(_CRT_ASSERT, _CRTDBG_FILE_STDERR);
  _CrtSetReportMode(_CRT_ERROR, _CRTDBG_MODE_FILE);
  _CrtSetReportFile(_CRT_ERROR, _CRTDBG_FILE_STDERR);
  _set_abort_behavior(0, _WRITE_ABORT_MSG | _CALL_REPORTFAULT);
  SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
#endif
  const std::string mode = argc > 1 ? argv[1] : "closed";
  if (!LibWebRTC::Initialize()) {
    std::fprintf(stderr, "FAIL: LibWebRTC::Initialize\n");
    return 1;
  }
  Probe p;
  p.factory = LibWebRTC::CreateRTCPeerConnectionFactory();
  if (!p.factory || !p.factory->Initialize()) {
    std::fprintf(stderr, "FAIL: factory Initialize\n");
    return 1;
  }
  scoped_refptr<RTCAudioSource> source = p.factory->CreateAudioSource(
      "probe", RTCAudioSource::SourceType::kCustom);
  p.track = p.factory->CreateAudioTrack(source, "probe-audio");
  std::vector<string> ids{string("probe")};
  p.init = RTCRtpTransceiverInit::Create(
      RTCRtpTransceiverDirection::kSendOnly, vector<string>(ids),
      vector<scoped_refptr<RTCRtpEncodingParameters>>());

  int rc = 1;
  if (mode == "closed") {
    rc = Closed(p);
  } else if (mode == "race") {
    rc = Race(p, argc > 2 ? std::atol(argv[2]) : 500);
  } else {
    std::fprintf(stderr, "usage: publish_probe closed | race [rounds]\n");
  }
  p.track = nullptr;
  p.init = nullptr;
  source = nullptr;
  p.factory->Terminate();
  p.factory = nullptr;
  LibWebRTC::Terminate();
  std::printf(rc == 0 ? "PASS\n" : "FAIL\n");
  return rc;
}
