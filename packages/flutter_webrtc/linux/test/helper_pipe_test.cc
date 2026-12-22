// HelperPipe against a real helper process (share_helper_stub.cc), alone, so it
// also runs on Windows (windows/test/helper_pipe_test.cmd): what is written is
// what arrives, a stop is final and bounded, a deaf helper is killed, and two
// pipes started side by side never hold each other open, a helper gets no
// handle of ours but its own, and none outlives a Hollow that was killed.
//
//   helper_pipe_test <share_helper_stub>
#include "hollow_helper_pipe.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <map>
#include <mutex>
#include <string>
#include <thread>
#include <utility>

#ifdef _WIN32
#include <windows.h>
#else
#include <csignal>
#include <unistd.h>
#endif

using flutter_webrtc_plugin::HelperPipe;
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
    Check(pcm[0] != 0, "a frame that starts late");
    for (size_t i = 0; i < frames; i++) {
      const int left = i + 1 < frames ? pcm[0] : 0;
      Check(pcm[2 * i] == left && pcm[2 * i + 1] == -left,
            "a frame cut in two");
    }
    std::lock_guard<std::mutex> lock(mutex_);
    got_[pcm[0]]++;
  }
  SourceType GetSourceType() const override { return kCustom; }
  int Got(int value) {
    std::lock_guard<std::mutex> lock(mutex_);
    return got_[value];
  }

 private:
  std::mutex mutex_;
  std::map<int, int> got_;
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

  Check(!pipe.Start(helper + ".missing", {}, source), "a missing helper ran");
  Check(StopMs(pipe) < 100, "stopping nothing took time");

  Check(pipe.Start(helper, {"44", "deaf"}, source), "no start");
  Await(source, 44);
  const double took = StopMs(pipe);
  Check(took > 1000 && took < 4000, "a deaf helper was not killed in time");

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
  std::printf("  ok   helper-pipe\n");
  return 0;
}
