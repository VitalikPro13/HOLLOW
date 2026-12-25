// Stands in for the capture helper (`--out pcm`, share_pcm_frame.h): left = the
// value asked for, right = minus it and the last pair 0 (so a shifted frame
// shows), until 'Q' or EOF.
//
//   share_helper_stub <value> [facts file] [deaf|stuck] [handle=N]
//
// The facts file gets this process's id and how many of our descriptors past
// stderr it inherited (Windows: whether the pipe handle N came along). `deaf`
// never looks at stdin; `stuck` also stops writing after 200 ms. Only a kill
// ends either. `quits` ends by itself after 100 ms. `torn` breaks the stream every
// few frames, by a byte too many, one too few and half a mark. `says` writes two
// lines to its log. `slow=PATH` leaves there the longest a write waited, in ms.
// `pace=N` writes a frame every N hundredths of 10 ms by the clock, as a capture
// does, instead of as fast as it can; `naps` then sleeps 600 ms after half a
// second and catches up at once, `skips` sleeps as long and goes on from there.
// `late` writes its first frame after 150 ms.
// `leak` (Windows) starts a child of its own that keeps its output
// open for 8 s.
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <windows.h>
#else
#include <fcntl.h>
#include <poll.h>
#include <unistd.h>
#endif

#include "../../test_apps/screen_audio_test/share_pcm_frame.h"

namespace {

#ifdef _WIN32
bool StopAsked() {
  HANDLE in = GetStdHandle(STD_INPUT_HANDLE);
  DWORD avail = 0;
  if (!PeekNamedPipe(in, nullptr, 0, nullptr, &avail, nullptr)) return true;
  return avail > 0;
}
void Pause() { Sleep(2); }
long Pid() { return static_cast<long>(GetCurrentProcessId()); }
int ExtraDescriptors(long long handle) {
  return handle != 0 && GetFileType(reinterpret_cast<HANDLE>(
                            static_cast<intptr_t>(handle))) == FILE_TYPE_PIPE
             ? 1
             : 0;
}
#else
bool StopAsked() {
  struct pollfd in = {0, POLLIN, 0};
  return poll(&in, 1, 0) > 0;
}
void Pause() { usleep(2000); }
long Pid() { return static_cast<long>(getpid()); }
int ExtraDescriptors(long long) {
  int extra = 0;
  for (int fd = 3; fd < 1024; fd++) {
    if (fcntl(fd, F_GETFD) != -1) extra++;
  }
  return extra;
}
#endif

}  // namespace

int main(int argc, char** argv) {
  const int value = argc > 1 ? std::atoi(argv[1]) : 0;
  long long handle = 0;
  for (int i = 2; i < argc; i++) {
    if (std::strncmp(argv[i], "handle=", 7) == 0) {
      handle = std::atoll(argv[i] + 7);
    }
  }
  const int extra = ExtraDescriptors(handle);
  bool deaf = false, stuck = false, quits = false, torn = false, naps = false,
       skips = false;
  int pace = 0;
  const char* slow = nullptr;
  for (int i = 2; i < argc; i++) {
    if (std::strcmp(argv[i], "deaf") == 0) {
      deaf = true;
    } else if (std::strcmp(argv[i], "quits") == 0) {
      quits = true;
    } else if (std::strcmp(argv[i], "naps") == 0) {
      naps = true;
    } else if (std::strcmp(argv[i], "skips") == 0) {
      skips = true;
    } else if (std::strcmp(argv[i], "late") == 0) {
      std::this_thread::sleep_for(std::chrono::milliseconds(150));
    } else if (std::strncmp(argv[i], "pace=", 5) == 0) {
      pace = std::atoi(argv[i] + 5);
    } else if (std::strcmp(argv[i], "torn") == 0) {
      torn = true;
    } else if (std::strcmp(argv[i], "says") == 0) {
      std::fprintf(stderr, "[PIPE] first\r\n%s\nno end", std::string(900, 'x').c_str());
      std::fflush(stderr);
    } else if (std::strncmp(argv[i], "slow=", 5) == 0) {
      slow = argv[i] + 5;
    } else if (std::strcmp(argv[i], "stuck") == 0) {
      stuck = true;
#ifdef _WIN32
    } else if (std::strcmp(argv[i], "leak") == 0) {
      SetHandleInformation(GetStdHandle(STD_OUTPUT_HANDLE), HANDLE_FLAG_INHERIT,
                           HANDLE_FLAG_INHERIT);
      STARTUPINFOA si = {};
      si.cb = sizeof(si);
      PROCESS_INFORMATION pi = {};
      char wait[] = "cmd /c ping -n 9 127.0.0.1";
      if (!CreateProcessA(nullptr, wait, nullptr, nullptr, TRUE,
                          CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi)) {
        return 4;
      }
#endif
    } else if (std::strncmp(argv[i], "handle=", 7) == 0) {
      continue;
    } else if (FILE* facts = std::fopen(argv[i], "w")) {
      std::fprintf(facts, "%ld %d\n", Pid(), extra);
      std::fclose(facts);
    }
  }
#ifdef _WIN32
  _setmode(_fileno(stdout), _O_BINARY);
#endif
  int16_t pcm[share_pcm::kSamples];
  for (int i = 0; i < 480; i++) {
    pcm[2 * i] = static_cast<int16_t>(i < 479 ? value : 0);
    pcm[2 * i + 1] = static_cast<int16_t>(-pcm[2 * i]);
  }
  std::vector<uint8_t> frame(share_pcm::kHead,
                             share_pcm::kHead + sizeof(share_pcm::kHead));
  const auto* bytes = reinterpret_cast<const uint8_t*>(pcm);
  frame.insert(frame.end(), bytes, bytes + sizeof(pcm));
  frame.insert(frame.end(), share_pcm::kTail,
               share_pcm::kTail + sizeof(share_pcm::kTail));
  double slowest = 0;
  auto first = std::chrono::steady_clock::now();
  for (int sent = 0; deaf || stuck || !StopAsked(); sent++) {
    if (pace > 0) {
      if ((naps || skips) && sent == 50) {
        std::this_thread::sleep_for(std::chrono::milliseconds(600));
        if (skips) first += std::chrono::milliseconds(600);
      }
      while (std::chrono::steady_clock::now() - first <
             sent * std::chrono::microseconds(100 * pace)) {
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
      }
    }
    if (stuck && sent >= 100) {
      Pause();
      continue;
    }
    if (quits && sent >= 50) return 5;
    size_t from = 0, size = frame.size();
    if (torn && sent % 5 == 1) std::fputc('x', stdout);
    if (torn && sent % 5 == 3) from = 1;             // no whole mark
    if (torn && sent % 5 == 4) size -= 700;          // cut short
    const auto began = std::chrono::steady_clock::now();
    if (std::fwrite(frame.data() + from, 1, size - from, stdout) != size - from) {
      return 3;
    }
    std::fflush(stdout);
    const std::chrono::duration<double, std::milli> took =
        std::chrono::steady_clock::now() - began;
    if (took.count() > slowest) slowest = took.count();
    if (pace == 0) Pause();
  }
  if (slow != nullptr) {
    if (FILE* out = std::fopen(slow, "w")) {
      std::fprintf(out, "%f 0\n", slowest);
      std::fclose(out);
    }
  }
  return 0;
}
