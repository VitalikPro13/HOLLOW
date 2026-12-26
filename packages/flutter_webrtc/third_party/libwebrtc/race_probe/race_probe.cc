// Probes hollow-screencast.patch items 11, 12 and 16, built from the wrapper
// source itself (src/rtc_data_channel_impl.cc, src/rtc_media_stream_impl.cc,
// src/rtc_peerconnection_impl.cc):
//   dc-inflight  item 11: UnregisterObserver must wait out an observer call
//                already running, so the caller may free the observer after
//                it returns. Deterministic; upstream locked a temporary and
//                returned at once.
//   dc-stress N  item 11: observer calls on one thread, Register/Unregister on
//                another. Judged by ThreadSanitizer (race_probe_tsan).
//   stream N     item 12: a stream's OnChanged rebuilds its track lists on one
//                thread (the signaling thread, peer-driven) while another
//                copies them (the plugin's platform thread). Each copy must
//                be one of the lists OnChanged published, never a torn one;
//                ThreadSanitizer (race_probe_tsan) judges the access itself.
//   pc-dc N      item 16: a peer's channels arrive (OnDataChannel, signaling
//                thread) while the platform thread creates its own
//                (CreateDataChannel). Each create must answer the channel it
//                made, and the connection's channel reference must survive.
//   pc-closed    item 16: a closed connection refuses CreateDataChannel.
//   pc-streams N item 16: a peer's streams come and go (OnAddStream and
//                OnRemoveStream) while another thread copies remote_streams().
// The pc- modes run the wrapper's connection over gmock's native connection.
// Exit code 0 = PASS, 1 = FAIL. See BUILDING.md for how to build it.
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "api/data_channel_interface.h"
#include "api/make_ref_counted.h"
#include "api/test/mock_peer_connection_factory_interface.h"
#include "api/test/mock_peerconnectioninterface.h"
#include "include/base/refcountedobject.h"
#include "include/rtc_audio_track.h"
#include "include/rtc_data_channel.h"
#include "include/rtc_mediaconstraints.h"
#include "pc/audio_track.h"
#include "pc/media_stream.h"
#include "src/rtc_data_channel_impl.h"
#include "src/rtc_media_stream_impl.h"
#include "src/rtc_peerconnection_impl.h"
#include "test/gmock.h"

using libwebrtc::RefCountedObject;
using libwebrtc::RTCDataChannelImpl;
using libwebrtc::RTCDataChannelObserver;
using libwebrtc::RTCDataChannelState;

namespace {

[[noreturn]] void Fail(const std::string& why) {
  std::printf("FAIL %s\n", why.c_str());
  std::fflush(stdout);
  std::_Exit(1);
}

// A native channel that only remembers its observer: the probe plays the
// signaling thread by calling the wrapper's DataChannelObserver side itself.
class FakeChannel : public webrtc::DataChannelInterface {
 public:
  FakeChannel() = default;
  explicit FakeChannel(std::string label) : label_(std::move(label)) {}
  void RegisterObserver(webrtc::DataChannelObserver*) override {}
  void UnregisterObserver() override {}
  std::string label() const override { return label_; }
  bool reliable() const override { return true; }
  int id() const override { return 1; }
  DataState state() const override { return kOpen; }
  uint32_t messages_sent() const override { return 0; }
  uint64_t bytes_sent() const override { return 0; }
  uint32_t messages_received() const override { return 0; }
  uint64_t bytes_received() const override { return 0; }
  uint64_t buffered_amount() const override { return 0; }
  void Close() override {}

 private:
  std::string label_ = "probe";
};

class Observer final : public RTCDataChannelObserver {
 public:
  void OnStateChange(RTCDataChannelState) override { calls++; }
  void OnMessage(const char*, int, bool) override {
    if (block) {
      std::unique_lock<std::mutex> lock(m);
      entered = true;
      cv.notify_all();
      cv.wait(lock, [this] { return released; });
      left = true;
    }
    calls++;
  }
#ifndef RACE_PROBE_OLD
  void OnBufferedAmountChange(uint64_t) override { calls++; }
#endif

  bool block = false;
  std::mutex m;
  std::condition_variable cv;
  bool entered = false;
  bool released = false;
  std::atomic<bool> left{false};
  std::atomic<int> calls{0};
};

webrtc::DataBuffer Message() { return webrtc::DataBuffer(std::string("x")); }

int RunInflight() {
  auto native = webrtc::make_ref_counted<FakeChannel>();
  libwebrtc::scoped_refptr<RTCDataChannelImpl> channel(
      new RefCountedObject<RTCDataChannelImpl>(native));
  webrtc::DataChannelObserver* as_native = channel.get();
  Observer observer;
  observer.block = true;
  channel->RegisterObserver(&observer);

  std::thread signaling([&] { as_native->OnMessage(Message()); });
  {
    std::unique_lock<std::mutex> lock(observer.m);
    observer.cv.wait(lock, [&] { return observer.entered; });
  }
  std::atomic<bool> unregistered{false};
  std::thread platform([&] {
    channel->UnregisterObserver();
    unregistered = true;
  });
  std::this_thread::sleep_for(std::chrono::milliseconds(200));
  const bool returned_early = unregistered.load();
  {
    std::lock_guard<std::mutex> lock(observer.m);
    observer.released = true;
  }
  observer.cv.notify_all();
  signaling.join();
  platform.join();
  if (returned_early) {
    Fail("dc-inflight: UnregisterObserver returned while an observer call ran");
  }
  observer.block = false;
  as_native->OnMessage(Message());
  if (observer.calls.load() != 1) {
    Fail("dc-inflight: an unregistered observer was called");
  }
  std::printf("PASS dc-inflight\n");
  return 0;
}

int RunDcStress(int rounds) {
  auto native = webrtc::make_ref_counted<FakeChannel>();
  libwebrtc::scoped_refptr<RTCDataChannelImpl> channel(
      new RefCountedObject<RTCDataChannelImpl>(native));
  webrtc::DataChannelObserver* as_native = channel.get();
  Observer a, b;
  std::atomic<bool> done{false};
  std::thread signaling([&] {
    while (!done.load()) {
      as_native->OnMessage(Message());
      as_native->OnStateChange();
#ifndef RACE_PROBE_OLD
      as_native->OnBufferedAmountChange(1);
#endif
    }
  });
  for (int i = 0; i < rounds; ++i) {
    channel->RegisterObserver((i & 1) ? &a : &b);
    (void)channel->state();
    if ((i % 7) == 0) channel->UnregisterObserver();
  }
  done = true;
  signaling.join();
  std::printf("PASS dc-stress %d (calls %d)\n", rounds,
              a.calls.load() + b.calls.load());
  return 0;
}

// OnChanged publishes lists of 0, 1, ... kMax tracks named t0..t{n-1}, in
// order; a reader's copy must be one of those lists.
constexpr int kMax = 48;

int RunStream(int rounds) {
  auto native = webrtc::MediaStream::Create("probe");
  std::vector<webrtc::scoped_refptr<webrtc::AudioTrackInterface>> made;
  for (int i = 0; i < kMax; ++i) {
    made.push_back(webrtc::AudioTrack::Create("t" + std::to_string(i),
                                              nullptr));
  }
  libwebrtc::scoped_refptr<libwebrtc::MediaStreamImpl> stream(
      new RefCountedObject<libwebrtc::MediaStreamImpl>(native));
  std::atomic<bool> done{false};
  std::atomic<long> torn{0};
  std::atomic<long> copies{0};
  std::thread platform([&] {
    while (!done.load()) {
      auto tracks = stream->audio_tracks();
      for (size_t i = 0; i < tracks.size(); ++i) {
        if (!tracks[i] ||
            tracks[i]->id().std_string() != "t" + std::to_string(i)) {
          torn++;
          break;
        }
      }
      // OnChanged swaps the video list too (empty here); TSan judges the copy.
      (void)stream->video_tracks();
      (void)stream->tracks();
      copies++;
    }
  });
  // The signaling thread: every AddTrack/RemoveTrack runs OnChanged here.
  for (int r = 0; r < rounds; ++r) {
    for (int i = 0; i < kMax; ++i) native->AddTrack(made[i]);
    for (int i = kMax - 1; i >= 0; --i) native->RemoveTrack(made[i]);
  }
  done = true;
  platform.join();
  if (torn.load() != 0) {
    Fail("stream: " + std::to_string(torn.load()) + " of " +
         std::to_string(copies.load()) + " copies were not a published list");
  }
  std::printf("PASS stream %d (copies %ld)\n", rounds, copies.load());
  return 0;
}

// The wrapper's connection over a gmock native connection whose
// CreateDataChannelOrError hands out a FakeChannel named as asked.
libwebrtc::scoped_refptr<libwebrtc::RTCPeerConnectionImpl> MockedConnection(
    const libwebrtc::RTCConfiguration& config) {
  using ::testing::_;
  using ::testing::NiceMock;
  auto native = webrtc::make_ref_counted<
      NiceMock<webrtc::MockPeerConnectionInterface>>();
  ON_CALL(*native, CreateDataChannelOrError(_, _))
      .WillByDefault([](const std::string& label,
                        const webrtc::DataChannelInit*) {
        return webrtc::RTCErrorOr<
            webrtc::scoped_refptr<webrtc::DataChannelInterface>>(
            webrtc::make_ref_counted<FakeChannel>(label));
      });
  // The factory mock counts its own references (as its Create() does).
  webrtc::scoped_refptr<NiceMock<webrtc::MockPeerConnectionFactoryInterface>>
      factory(new NiceMock<webrtc::MockPeerConnectionFactoryInterface>());
  webrtc::scoped_refptr<webrtc::PeerConnectionInterface> as_native = native;
  ON_CALL(*factory, CreatePeerConnectionOrError(_, _))
      .WillByDefault([as_native](auto&&...) {
        return webrtc::RTCErrorOr<
            webrtc::scoped_refptr<webrtc::PeerConnectionInterface>>(as_native);
      });
  return libwebrtc::scoped_refptr<libwebrtc::RTCPeerConnectionImpl>(
      new RefCountedObject<libwebrtc::RTCPeerConnectionImpl>(
          config, libwebrtc::RTCMediaConstraints::Create(), factory));
}

int RunPcDc(int rounds) {
  libwebrtc::RTCConfiguration config;
  auto pc = MockedConnection(config);
  webrtc::PeerConnectionObserver* as_observer = pc.get();
  std::atomic<bool> done{false};
  std::atomic<long> arrived{0};
  std::thread signaling([&] {
    while (!done.load()) {
      as_observer->OnDataChannel(
          webrtc::make_ref_counted<FakeChannel>("theirs"));
      arrived++;
    }
  });
  long wrong = 0;
  for (int i = 0; i < rounds; ++i) {
    libwebrtc::RTCDataChannelInit init;
    auto mine = pc->CreateDataChannel("mine", &init);
    if (!mine.get() || mine->label().std_string() != "mine") wrong++;
  }
  done = true;
  signaling.join();
  pc->Close();
  if (wrong != 0) {
    Fail("pc-dc: " + std::to_string(wrong) + " of " + std::to_string(rounds) +
         " creates answered a channel they did not make");
  }
  std::printf("PASS pc-dc %d (peer channels %ld)\n", rounds, arrived.load());
  return 0;
}

int RunPcClosed() {
  libwebrtc::RTCConfiguration config;
  auto pc = MockedConnection(config);
  libwebrtc::RTCDataChannelInit init;
  if (!pc->CreateDataChannel("open", &init).get()) {
    Fail("pc-closed: an open connection refused a data channel");
  }
  pc->Close();
  if (pc->CreateDataChannel("late", &init).get()) {
    Fail("pc-closed: a closed connection made a data channel");
  }
  std::printf("PASS pc-closed\n");
  return 0;
}

int RunPcStreams(int rounds) {
  libwebrtc::RTCConfiguration config;
  auto pc = MockedConnection(config);
  webrtc::PeerConnectionObserver* as_observer = pc.get();
  constexpr int kStreams = 32;
  std::vector<webrtc::scoped_refptr<webrtc::MediaStreamInterface>> made;
  for (int i = 0; i < kStreams; ++i) {
    made.push_back(webrtc::MediaStream::Create("s" + std::to_string(i)));
  }
  std::atomic<bool> done{false};
  std::atomic<long> torn{0};
  std::atomic<long> copies{0};
  std::thread platform([&] {
    while (!done.load()) {
      auto streams = pc->remote_streams();
      for (size_t i = 0; i < streams.size(); ++i) {
        if (!streams[i].get() || streams[i]->id().std_string()[0] != 's') {
          torn++;
          break;
        }
      }
      copies++;
    }
  });
  // The signaling thread: a renegotiating peer's streams in and out.
  for (int r = 0; r < rounds; ++r) {
    for (int i = 0; i < kStreams; ++i) as_observer->OnAddStream(made[i]);
    for (int i = kStreams - 1; i >= 0; --i) as_observer->OnRemoveStream(made[i]);
  }
  done = true;
  platform.join();
  const size_t left = pc->remote_streams().size();
  pc->Close();
  if (torn.load() != 0 || left != 0) {
    Fail("pc-streams: " + std::to_string(torn.load()) + " of " +
         std::to_string(copies.load()) + " copies torn, " +
         std::to_string(left) + " streams left");
  }
  std::printf("PASS pc-streams %d (copies %ld)\n", rounds, copies.load());
  return 0;
}

}  // namespace

int main(int argc, char** argv) {
  const std::string mode = argc > 1 ? argv[1] : "";
  const int rounds = argc > 2 ? std::atoi(argv[2]) : 2000;
  if (mode == "dc-inflight") return RunInflight();
  if (mode == "dc-stress") return RunDcStress(rounds);
  if (mode == "stream") return RunStream(rounds);
  if (mode == "pc-dc") return RunPcDc(rounds);
  if (mode == "pc-closed") return RunPcClosed();
  if (mode == "pc-streams") return RunPcStreams(rounds);
  std::printf(
      "usage: race_probe dc-inflight | dc-stress N | stream N | pc-dc N | "
      "pc-closed | pc-streams N\n");
  return 2;
}
