// HelperPipe against a real helper process (share_helper_stub.cc), alone, so it
// also runs on Windows (windows/test/helper_pipe_test.cmd): what is written is
// what arrives, a stop is final and bounded, a deaf helper is killed, and two
// pipes started side by side never hold each other open, a helper gets no
// handle of ours but its own, and none outlives a Hollow that was killed. One that
// quits by itself says so once, a broken stream costs only the frames it broke, what
// a helper logs arrives by the line, and one that outlives its kill is collected.
// Then ShareFeed between the two: whatever the helpers do, the frames handed on
// are the time that passed, and a helper's own clock is left alone.
//
//   helper_pipe_test <share_helper_stub>
#include "hollow_helper_pipe.h"
#include "hollow_share_feed.h"

#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <map>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#ifdef _WIN32
#include <windows.h>
#else
#include <csignal>
#include <unistd.h>
#endif

using flutter_webrtc_plugin::HelperPipe;
using flutter_webrtc_plugin::ShareFeed;
using Clock = std::chrono::steady_clock;

namespace {

void Check(bool ok, const char* what) {
  if (ok) return;
  std::fprintf(stderr, "FAIL: %s\n", what);
  std::fflush(stderr);
  std::_Exit(1);
}

class Source : public libwebrtc::RTCAudioSource {
 public:
  void CaptureFrame(const void* data, int bits, int rate, size_t channels,
                    size_t frames) override {
    Check(bits == 16 && rate == 48000 && channels == 2 && frames == 480,
          "not 10 ms of 48 kHz stereo");
    const int16_t* pcm = static_cast<const int16_t*>(data);
    // Silence is all zeros: a frame that starts late has something after them.
    for (size_t i = 0; i < frames; i++) {
      const int left = i + 1 < frames ? pcm[0] : 0;
      Check(pcm[2 * i] == left && pcm[2 * i + 1] == -left,
            "a frame cut in two");
    }
    if (hold_ms > 0) {
      std::this_thread::sleep_for(std::chrono::milliseconds(hold_ms.exchange(0)));
    }
    std::lock_guard<std::mutex> lock(mutex_);
    got_[pcm[0]]++;
    total_++;
  }
  int Total() {
    std::lock_guard<std::mutex> lock(mutex_);
    return total_;
  }
  // The next frame is taken this late.
  std::atomic<int> hold_ms{0};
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

using SourceRef = libwebrtc::scoped_refptr<Source>;
SourceRef NewSource() {
  return new libwebrtc::RefCountedObject<Source>();
}

void Await(SourceRef source, int value) {
  const int from = source->Got(value);
  for (int i = 0; i < 5000; i++) {
    if (source->Got(value) >= from + 5) return;
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  Check(false, "no audio");
}

double StopMs(HelperPipe& pipe) {
  const auto from = Clock::now();
  pipe.Stop();
  return std::chrono::duration<double, std::milli>(Clock::now() - from).count();
}

// What the helper wrote about itself: its process id, and whether it got hold
// of a handle that was not its own.
std::pair<long, int> Facts(const std::string& path) {
  for (int i = 0; i < 5000; i++) {
    std::ifstream in(path);
    long pid = 0;
    int extra = -1;
    if (in >> pid >> extra) return {pid, extra};
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  Check(false, "the helper never started");
  return {};
}

#ifdef _WIN32
std::string CarelessHandle() {
  SECURITY_ATTRIBUTES open_to_all = {sizeof(open_to_all), nullptr, TRUE};
  HANDLE read_end, write_end;
  Check(CreatePipe(&read_end, &write_end, &open_to_all, 0) != 0, "no pipe");
  return "handle=" + std::to_string(reinterpret_cast<intptr_t>(read_end));
}
bool Alive(long pid) {
  HANDLE p = OpenProcess(SYNCHRONIZE, FALSE, static_cast<DWORD>(pid));
  if (p == nullptr) return false;
  const bool alive = WaitForSingleObject(p, 0) != WAIT_OBJECT_0;
  CloseHandle(p);
  return alive;
}
void Kill(long pid) {
  HANDLE p = OpenProcess(PROCESS_TERMINATE, FALSE, static_cast<DWORD>(pid));
  if (p == nullptr) return;
  TerminateProcess(p, 1);
  CloseHandle(p);
}
[[noreturn]] void DieNow() {
  TerminateProcess(GetCurrentProcess(), 9);
  std::_Exit(9);
}
#else
std::string CarelessHandle() {
  int ends[2];
  Check(pipe(ends) == 0, "no pipe");
  return "handle=0";
}
[[maybe_unused]] bool Alive(long pid) {
  return kill(static_cast<pid_t>(pid), 0) == 0;
}
[[maybe_unused]] void Kill(long pid) {
  kill(static_cast<pid_t>(pid), SIGKILL);
}
[[noreturn]] void DieNow() {
  kill(getpid(), SIGKILL);
  std::_Exit(9);
}
#endif

void Sleep(int ms) {
  std::this_thread::sleep_for(std::chrono::milliseconds(ms));
}

// Whether the frames handed on since `from` are the time that passed. A busy
// machine may be late with the last few.
void CheckInStep(SourceRef source, Clock::time_point from, const char* when) {
  const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
                      Clock::now() - from).count();
  const long ahead = source->Total() * 10L - static_cast<long>(ms);
  if (ahead >= -60 && ahead <= 60) return;
  std::fprintf(stderr, "%s: the sound is %ld ms ahead after %ld ms\n", when,
               ahead, static_cast<long>(ms));
  Check(false, "the sound's clock left the wall clock");
}

void Feeds(const std::string& helper) {
  auto source = NewSource();
  libwebrtc::scoped_refptr<ShareFeed> feed =
      new libwebrtc::RefCountedObject<ShareFeed>(source);
  const auto from = Clock::now();
  HelperPipe::Events events;
  events.ended = [feed]() mutable { feed->HelperGone(); };
  HelperPipe pipe(std::move(events));
  const auto start = [&](std::vector<std::string> args) {
    Check(pipe.Start(helper, args, feed), "no start");
    Await(source, std::atoi(args[0].c_str()));
  };
  const auto stop = [&] {
    pipe.Stop();
    feed->HelperGone();
  };
  Sleep(300);
  CheckInStep(source, from, "before any helper");
  Check(source->Got(0) >= 20, "no silence before the first helper");

  start({"11", "pace=100"});
  Sleep(400);
  CheckInStep(source, from, "with a helper");
  stop();
  Sleep(700);
  CheckInStep(source, from, "between two sources");
  const int before = source->Got(0);
  const std::string facts = helper + ".feedfacts";
  std::remove(facts.c_str());
  start({"22", facts, "pace=100"});
  Sleep(1500);
  CheckInStep(source, from, "with the new source");
  Check(source->Got(0) - before <= 25, "silence over a helper that delivers");
  Kill(Facts(facts).first);
  Sleep(500);
  CheckInStep(source, from, "after a helper died");
  std::remove(facts.c_str());
  stop();

  // Pauses too short to look like a stall add up.
  for (int i = 0; i < 3; i++) {
    start({"55", "pace=100", "late"});
    Sleep(1200);
    stop();
  }
  CheckInStep(source, from, "after three quick changes");

  // Its 600 ms went out as silence; what it saved up meanwhile must not follow.
  start({"33", "pace=100", "naps"});
  Sleep(2000);
  CheckInStep(source, from, "after a helper that stalled and caught up");
  stop();

  start({"34", "pace=100", "skips"});
  Sleep(2000);
  CheckInStep(source, from, "after a helper that lost a moment");
  stop();

  // A device clock is never ours. Nothing is dropped or added for it, here at 5 %
  // where a real one is a hundred times nearer.
  for (const char* pace : {"pace=95", "pace=105"}) {
    start({"44", pace});
    Sleep(1200);
    const int silent = source->Got(0), at = source->Got(44);
    const auto then = Clock::now();
    Sleep(1500);
    const double rate =
        (source->Got(44) - at) * 10.0 /
        std::chrono::duration<double, std::milli>(Clock::now() - then).count();
    Check(source->Got(0) == silent, "silence between two frames of a helper");
    Check(pace[5] == '9' ? rate > 1.02 : rate < 0.98,
          "a helper's clock was bent to ours");
    stop();
  }

#ifndef _WIN32
  // A computer that slept: nobody is handed the silence of the night.
  {
    const int awake = source->Total();
    const std::string wake =
        "(sleep 3; kill -CONT " + std::to_string(getpid()) + ") &";
    Check(std::system(wake.c_str()) == 0, "no shell");
    raise(SIGSTOP);
    Sleep(100);
    Check(source->Total() - awake < 40, "the silence of a sleep was sent");
  }
#endif

  const auto closing = Clock::now();
  feed->Close();
  Check(Clock::now() - closing < std::chrono::milliseconds(200),
        "the silence held its own end");
  const int late = source->Total();
  int16_t frame[960] = {};
  feed->CaptureFrame(frame, 16, 48000, 2, 480);
  Sleep(50);
  Check(source->Total() == late, "a frame after the end");
  feed->Close();
}

}  // namespace

int main(int argc, char** argv) {
  Check(argc > 1, "usage: helper_pipe_test <share_helper_stub>");
  const std::string helper = argv[1];
  const std::string facts = helper + ".pipefacts";
  if (argc > 2) {
    // A Hollow that dies with a helper stuck on it.
    HelperPipe doomed;
    auto source = NewSource();
    Check(doomed.Start(helper, {"88", facts, "stuck"}, source), "no start");
    Await(source, 88);
    DieNow();
  }

  HelperPipe pipe;
  auto source = NewSource();
  for (int value : {11, 22, 33}) {
    Check(pipe.Start(helper, {std::to_string(value)}, source), "no start");
    Await(source, value);
    Check(StopMs(pipe) < 1000, "a willing helper was slow to go");
    const int late = source->Got(value);
    std::this_thread::sleep_for(std::chrono::milliseconds(50));
    Check(source->Got(value) == late, "sound after the stop");
  }

  // One that ends by itself says so once; a stop, and a helper that never
  // started, say nothing.
  {
    std::atomic<int> ends{0};
    std::mutex mutex;
    std::vector<std::string> lines;
    HelperPipe::Events events;
    events.ended = [&] { ends++; };
    events.log = [&](const std::string& line) {
      std::lock_guard<std::mutex> lock(mutex);
      lines.push_back(line);
    };
    HelperPipe told(std::move(events));
    Check(told.Start(helper, {"13", "says"}, source), "no start");
    Await(source, 13);
    told.Stop();
    Check(!told.Start(helper + ".missing", {}, source), "a missing helper ran");
    Check(ends == 0, "a stop reads as the helper's own end");
    Check(lines.size() == 2 && lines[0] == "[PIPE] first" &&
              lines[1] == std::string(500, 'x'),
          "the helper's log did not arrive by the line");
    Check(told.Start(helper, {"14", "quits"}, source), "no start");
    for (int i = 0; i < 5000 && ends == 0; i++) {
      std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    Check(ends == 1, "a helper that quit went unnoticed");
    told.Stop();
    Check(ends == 1, "one end was told twice");
  }

  // Every fifth frame or so is broken: those are lost, no other one, and Source
  // refuses a frame that is not whole.
  Check(pipe.Start(helper, {"15", "torn"}, source), "no start");
  Await(source, 15);
  Await(source, 15);
  Check(StopMs(pipe) < 1000, "a torn stream held the stop");

  // Our reader 40 ms late, now and then: the pipe takes it, the capture never
  // waits. Another busy process can make one try slow, not five.
  {
    const std::string slow = helper + ".slow";
    double waited = 1000;
    for (int i = 0; i < 5 && waited > 25; i++) {
      std::remove(slow.c_str());
      Check(pipe.Start(helper, {"16", "slow=" + slow}, source), "no start");
      Await(source, 16);
      source->hold_ms = 40;
      Await(source, 16);
      pipe.Stop();
      std::ifstream in(slow);
      Check(static_cast<bool>(in >> waited), "the helper left no figure");
    }
    std::remove(slow.c_str());
    Check(waited <= 25, "a late reader made the capture wait");
  }

  Check(!pipe.Start(helper + ".missing", {}, source), "a missing helper ran");
  Check(StopMs(pipe) < 100, "stopping nothing took time");

  Check(pipe.Start(helper, {"44", "deaf"}, source), "no start");
  Await(source, 44);
  const double took = StopMs(pipe);
  Check(took > 1000 && took < 4000, "a deaf helper was not killed in time");

#if !defined(_WIN32) && defined(HOLLOW_HELPER_KILL_GRACE_MS)
  // Built without a grace: the kill is still on its way as Stop returns.
  for (int i = 0; i < 5; i++) {
    std::remove(facts.c_str());
    Check(pipe.Start(helper, {"17", facts, "stuck"}, source), "no start");
    const long pid = Facts(facts).first;
    pipe.Stop();
    for (int ms = 0; ms < 3000 && Alive(pid); ms++) {
      std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    Check(!Alive(pid), "a killed helper was left as a zombie");
  }
  std::remove(facts.c_str());
  std::printf("  ok   helper-pipe, no kill grace\n");
  return 0;
#endif

  // Started together, stopped apart: each has only its own ends.
  HelperPipe other;
  auto other_source = NewSource();
  for (int i = 0; i < 5; i++) {
    bool ok = false;
    std::thread beside(
        [&] { ok = other.Start(helper, {"66"}, other_source); });
    Check(pipe.Start(helper, {"55"}, source), "no start");
    beside.join();
    Check(ok, "no start beside another");
    Await(source, 55);
    Await(other_source, 66);
    Check(StopMs(pipe) < 1000, "held open by the other helper");
    Await(other_source, 66);
    Check(StopMs(other) < 1000, "held open by the first helper");
  }

  std::remove(facts.c_str());
  Check(pipe.Start(helper, {"12", facts, CarelessHandle()}, source),
        "no start");
  Check(Facts(facts).second == 0, "the helper got a handle that is not its own");
  pipe.Stop();
  std::remove(facts.c_str());

#ifndef __APPLE__  // only Windows and Linux tie a helper's life to ours
  std::string command = "\"" + std::string(argv[0]) + "\" \"" + helper + "\" die";
#ifdef _WIN32
  command = "\"" + command + "\"";  // cmd /c strips the outer pair
#endif
  (void)!std::system(command.c_str());
  const long orphan = Facts(facts).first;
  for (int i = 0; i < 3000 && Alive(orphan); i++) {
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  const bool outlived = Alive(orphan);
  if (outlived) Kill(orphan);  // it would hold this test's output open
  Check(!outlived, "a stuck helper outlived a killed Hollow");
  std::remove(facts.c_str());
#endif

#ifdef _WIN32
  // A helper whose own child keeps its output open must not hold the stop.
  Check(pipe.Start(helper, {"99", "leak"}, source), "no start");
  Await(source, 99);
  Check(StopMs(pipe) < 4000, "a leaked pipe end held the stop");
#endif

  // Destroyed while it runs.
  {
    HelperPipe gone;
    Check(gone.Start(helper, {"77"}, source), "no start");
    Await(source, 77);
  }
  const int late = source->Got(77);
  std::this_thread::sleep_for(std::chrono::milliseconds(50));
  Check(source->Got(77) == late, "sound after the end");
  Feeds(helper);
  std::printf("  ok   helper-pipe\n");
  return 0;
}
