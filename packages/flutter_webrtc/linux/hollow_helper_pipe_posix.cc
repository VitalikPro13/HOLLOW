#include "hollow_helper_pipe.h"

#include <cerrno>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <cstdint>
#include <mutex>
#include <thread>

#include <fcntl.h>
#include <poll.h>
#include <sys/wait.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/prctl.h>
#include <sys/syscall.h>
#endif

namespace flutter_webrtc_plugin {

namespace {

constexpr auto kStopGrace = std::chrono::milliseconds(1500);
#ifndef HOLLOW_HELPER_KILL_GRACE_MS  // 0 in a test: a helper outlives its kill
#define HOLLOW_HELPER_KILL_GRACE_MS 500
#endif
constexpr auto kKillGrace =
    std::chrono::milliseconds(HOLLOW_HELPER_KILL_GRACE_MS);

void Close(int* fd) {
  if (*fd >= 0) close(*fd);
  *fd = -1;
}

// Both ends stay out of every other child, and out of the 0-2 the helper's own
// ends are copied onto.
bool MakePipe(int ends[2]) {
  int raw[2];
#ifdef __linux__
  if (pipe2(raw, O_CLOEXEC) != 0) return false;
#else
  if (pipe(raw) != 0) return false;
#endif
  for (int i = 0; i < 2; i++) {
    ends[i] = fcntl(raw[i], F_DUPFD_CLOEXEC, 3);
    close(raw[i]);
  }
  if (ends[0] >= 0 && ends[1] >= 0) return true;
  Close(&ends[0]);
  Close(&ends[1]);
  return false;
}

// In the forked child, where only async-signal-safe calls are allowed.
[[noreturn]] void BecomeHelper(char* const* argv, int in, int out, int err,
                               int failed, pid_t parent, int max_fd) {
#ifdef __linux__
  // Signalled when the thread that forked us ends, not only the process, which
  // is why the reader thread forks and lives as long as the helper.
  prctl(PR_SET_PDEATHSIG, SIGKILL);
  if (getppid() != parent) _exit(127);
#else
  (void)parent;
#endif
  dup2(in, 0);
  dup2(out, 1);
  dup2(err, 2);
  bool marked = false;
#if defined(__linux__) && defined(SYS_close_range)
  constexpr unsigned int kCloseOnExec = 1U << 2;  // CLOSE_RANGE_CLOEXEC
  marked = syscall(SYS_close_range, 3U, ~0U, kCloseOnExec) == 0;
#endif
  for (int fd = 3; !marked && fd < max_fd; fd++) fcntl(fd, F_SETFD, FD_CLOEXEC);
  sigset_t none;
  sigemptyset(&none);
  sigprocmask(SIG_SETMASK, &none, nullptr);
  // A log nobody reads any more must not end the capture.
  signal(SIGPIPE, SIG_IGN);
  execv(argv[0], argv);
  const int error = errno;
  (void)!write(failed, &error, sizeof(error));
  _exit(127);
}

}  // namespace

struct HelperPipe::Child {
  pid_t pid = -1;
  int pidfd = -1;
  int in = -1;    // we write
  int out = -1;   // we read
  int err = -1;   // its log, we read
  int wake[2] = {-1, -1};

  std::mutex mutex;
  std::condition_variable changed;
  bool answered = false;  // the reader knows whether the helper started
  bool started = false;

  std::vector<std::string> command;

  ~Child() {
    Close(&pidfd);
    Close(&in);
    Close(&out);
    Close(&err);
    Close(&wake[0]);
    Close(&wake[1]);
  }

  bool Spawn();

  // Dart's own process code reaps any child of ours, so a pid that is gone from
  // us may name someone else's process: exits are read off the pidfd, and
  // without one only a child we can still wait for is signalled.
  bool ExitedWithin(std::chrono::milliseconds limit) {
    const auto until = std::chrono::steady_clock::now() + limit;
    for (;;) {
      if (pidfd >= 0) {
        const auto left = std::chrono::duration_cast<std::chrono::milliseconds>(
            until - std::chrono::steady_clock::now());
        struct pollfd exited = {pidfd, POLLIN, 0};
        const int timeout =
            left.count() > 0 ? static_cast<int>(left.count()) : 0;
        if (poll(&exited, 1, timeout) > 0) {
          waitpid(pid, nullptr, WNOHANG);
          return true;
        }
      } else if (waitpid(pid, nullptr, WNOHANG) != 0) {
        return true;
      }
      if (std::chrono::steady_clock::now() >= until) return false;
      if (pidfd < 0) usleep(5000);
    }
  }

  void Kill() {
#if defined(__linux__) && defined(SYS_pidfd_send_signal)
    if (pidfd >= 0) {
      syscall(SYS_pidfd_send_signal, pidfd, SIGKILL, nullptr, 0);
      return;
    }
#endif
    if (waitpid(pid, nullptr, WNOHANG) == 0) kill(pid, SIGKILL);
  }
};

bool HelperPipe::Child::Spawn() {
  int to_child[2], from_child[2], log[2], failed[2];
  if (!MakePipe(to_child)) return false;
  if (!MakePipe(from_child)) {
    Close(&to_child[0]);
    Close(&to_child[1]);
    return false;
  }
  in = to_child[1];
  out = from_child[0];
  if (!MakePipe(log)) {
    Close(&to_child[0]);
    Close(&from_child[1]);
    return false;
  }
  err = log[0];
  if (!MakePipe(failed)) {
    Close(&to_child[0]);
    Close(&from_child[1]);
    Close(&log[1]);
    return false;
  }
  std::vector<char*> argv;
  for (std::string& word : command) argv.push_back(word.data());
  argv.push_back(nullptr);
  const long open_max = sysconf(_SC_OPEN_MAX);
  const int max_fd =
      open_max > 0 && open_max < 65536 ? static_cast<int>(open_max) : 65536;
  const pid_t parent = getpid();
  pid = fork();
  if (pid == 0) {
    BecomeHelper(argv.data(), to_child[0], from_child[1], log[1], failed[1],
                 parent, max_fd);
  }
  Close(&to_child[0]);
  Close(&from_child[1]);
  Close(&log[1]);
  Close(&failed[1]);
#if defined(__linux__) && defined(SYS_pidfd_open)
  if (pid > 0) pidfd = static_cast<int>(syscall(SYS_pidfd_open, pid, 0));
#endif
  int error = 0;
  ssize_t got = 0;
  if (pid > 0) {
    // End of file = exec closed it: the helper runs.
    do {
      got = read(failed[0], &error, sizeof(error));
    } while (got < 0 && errno == EINTR);
  }
  Close(&failed[0]);
  if (pid > 0 && got > 0) ExitedWithin(kKillGrace);
  return pid > 0 && got == 0;
}

HelperPipe::HelperPipe(Events events) : events_(std::move(events)) {}
HelperPipe::~HelperPipe() { Stop(); }

bool HelperPipe::Start(
    const std::string& exe, const std::vector<std::string>& args,
    libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> source) {
  Stop();
  if (exe.empty() || !source) return false;
  child_ = std::make_unique<Child>();
  child_->command.push_back(exe);
  child_->command.insert(child_->command.end(), args.begin(), args.end());
  if (!MakePipe(child_->wake)) {
    child_.reset();
    return false;
  }
  source_ = source;
  rest_.clear();
  line_.clear();
  stopping_ = false;
  reader_ = std::thread([this] { Read(); });
  bool started;
  {
    std::unique_lock<std::mutex> lock(child_->mutex);
    child_->changed.wait(lock, [this] { return child_->answered; });
    started = child_->started;
  }
  if (!started) Stop();
  return started;
}

void HelperPipe::Read() {
  const bool started = child_->Spawn();
  {
    std::lock_guard<std::mutex> lock(child_->mutex);
    child_->started = started;
    child_->answered = true;
    child_->changed.notify_all();
  }
  if (!started) return;
  std::vector<uint8_t> chunk(16384);
  struct pollfd wait[3] = {{child_->out, POLLIN, 0},
                           {child_->err, POLLIN, 0},
                           {child_->wake[0], POLLIN, 0}};
  // How many bytes came; 0 once that pipe is over, and it is not asked again.
  const auto take = [&](struct pollfd& from) -> size_t {
    if (from.revents == 0) return 0;
    const ssize_t got = read(from.fd, chunk.data(), chunk.size());
    if (got > 0) return static_cast<size_t>(got);
    if (got == 0 || errno != EINTR) from.fd = -1;
    return 0;
  };
  // This thread stays until Stop even when the helper closed its output: its
  // end would kill a helper still finishing.
  for (;;) {
    if (poll(wait, 3, -1) < 0) {
      if (errno == EINTR) continue;
      return;
    }
    if (wait[2].revents != 0) return;
    LogBytes(reinterpret_cast<const char*>(chunk.data()), take(wait[1]));
    const bool sounding = wait[0].fd >= 0;
    // After the stop was asked the pipe is still emptied, so a helper blocked
    // on it can end by itself; Deliver hands nothing on.
    Deliver(chunk.data(), take(wait[0]));
    if (stopping_) {
      rest_.clear();
    } else if (sounding && wait[0].fd < 0 && events_.ended) {
      events_.ended();
    }
  }
}

void HelperPipe::Stop() {
  if (!child_) return;
  stopping_ = true;
  if (child_->started) {
    // End of input is the stop; writing to a helper already gone would raise
    // SIGPIPE in Hollow.
    Close(&child_->in);
    if (!child_->ExitedWithin(kStopGrace)) {
      child_->Kill();
      if (!child_->ExitedWithin(kKillGrace)) {
        // Nothing of it reaches the source any more, but nobody else would
        // collect it either.
        std::thread([pid = child_->pid] {
          while (waitpid(pid, nullptr, 0) < 0 && errno == EINTR) {
          }
        }).detach();
      }
    }
  }
  Close(&child_->wake[1]);
  if (reader_.joinable()) reader_.join();
  child_.reset();
  source_ = nullptr;
}

}  // namespace flutter_webrtc_plugin
