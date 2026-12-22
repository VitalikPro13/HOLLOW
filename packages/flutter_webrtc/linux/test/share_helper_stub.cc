// Stands in for the capture helper (`--out pcm`): 10 ms frames of s16 48 kHz
// stereo on stdout, left = the value asked for, right = minus it and the last
// pair 0 (so a shifted frame shows), until 'Q' or EOF.
//
//   share_helper_stub <value> [facts file] [deaf|stuck] [handle=N]
//
// The facts file gets this process's id and how many of our descriptors past
// stderr it inherited (Windows: whether the pipe handle N came along). `deaf`
// never looks at stdin; `stuck` also stops writing after 200 ms. Only a kill
// ends either. `leak` (Windows) starts a child of its own that keeps its output
// open for 8 s.
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <windows.h>
#else
#include <fcntl.h>
#include <poll.h>
#include <unistd.h>
#endif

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
  bool deaf = false, stuck = false;
  for (int i = 2; i < argc; i++) {
    if (std::strcmp(argv[i], "deaf") == 0) {
      deaf = true;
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
  int16_t frame[480 * 2];
  for (int i = 0; i < 480; i++) {
    frame[2 * i] = static_cast<int16_t>(i < 479 ? value : 0);
    frame[2 * i + 1] = static_cast<int16_t>(-frame[2 * i]);
  }
  for (int sent = 0; deaf || stuck || !StopAsked(); sent++) {
    if (stuck && sent >= 100) {
      Pause();
      continue;
    }
    if (std::fwrite(frame, 1, sizeof(frame), stdout) != sizeof(frame)) return 3;
    std::fflush(stdout);
    Pause();
  }
  return 0;
}
