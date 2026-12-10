// #185: which process tree a Linux WINDOW share captures
// (share_target_linux.cc, the shipped decision of screen_audio_capturer), over
// a hand-built process table, then over the live /proc on Linux. Built by
// run_native_tests.sh share-target-linux on any host.

#include "share_target_linux.h"

#include <signal.h>
#include <sys/wait.h>
#include <unistd.h>

#include <cstdio>
#include <map>
#include <string>
#include <vector>

using share_target_linux::HollowNames;
using share_target_linux::IsSessionOrShellHost;
using share_target_linux::ProcInfo;
using share_target_linux::ProcReader;
using share_target_linux::ReadProc;
using share_target_linux::StreamRefused;
using share_target_linux::WindowShareTarget;

namespace {

int failures = 0;

void Check(bool ok, const char* what) {
  std::printf("  %s %s\n", ok ? "ok  " : "FAIL", what);
  if (!ok) ++failures;
}

// A GNOME desktop: systemd -> the user manager -> the shell and a terminal;
// Hollow (100) was started from that terminal, with its capturer (101), its
// share-audio renderer (102) and a browser it opened (300).
std::map<int, ProcInfo> Desktop() {
  std::map<int, ProcInfo> t;
  t[1] = {0, "systemd", "systemd"};
  t[900] = {1, "systemd", "systemd"};
  t[950] = {900, "gnome-shell", "gnome-shell"};
  t[960] = {900, "gnome-terminal-", "gnome-terminal-server"};
  t[961] = {960, "bash", "bash"};
  t[100] = {961, "hollow", "hollow"};
  t[101] = {100, "screen_audio_ca", "screen_audio_capturer"};
  t[102] = {100, "screen_audio_ca", "screen_audio_capturer"};
  t[300] = {100, "firefox", "firefox"};
  t[200] = {950, "mpv", "mpv"};
  t[210] = {950, "nautilus", "nautilus"};
  t[962] = {960, "bash", "bash"};
  t[400] = {962, "hollow", "hollow"};  // a second Hollow, another profile
  return t;
}

ProcReader Reader(const std::map<int, ProcInfo>& t) {
  return [t](int pid, ProcInfo* out) {
    auto it = t.find(pid);
    if (it == t.end()) return false;
    *out = it->second;
    return true;
  };
}

constexpr int kSelf = 101;

int Target(int window_pid, const std::map<int, ProcInfo>& t) {
  const char* why = "";
  return WindowShareTarget(window_pid, kSelf, Reader(t), &why);
}

void HollowsOwnWindowCapturesNothing() {
  std::puts("sharing Hollow's own window captures nothing");
  const auto t = Desktop();
  Check(Target(100, t) == 0, "Hollow's window: silence, not Hollow's tree");
  Check(Target(101, t) == 0, "the capturer itself: silence");
}

void WindowsAboveHollowCaptureNothing() {
  std::puts("a window of a process Hollow runs under captures nothing");
  const auto t = Desktop();
  Check(Target(961, t) == 0, "the shell that started Hollow");
  Check(Target(960, t) == 0, "the terminal that started Hollow");
  Check(Target(900, t) == 0, "the user manager");
  Check(Target(1, t) == 0, "init");
}

void HollowImagesCaptureNothing() {
  std::puts("a process with Hollow's or the capturer's image is never a root");
  const auto t = Desktop();
  Check(Target(400, t) == 0, "another Hollow's window (its call voices)");
  Check(Target(102, t) == 0, "a renderer (capturer image)");
  auto renamed = Desktop();
  renamed[100] = {961, "Hollow-dev", "Hollow-dev"};
  renamed[400] = {962, "hollow-dev", ""};
  Check(Target(400, renamed) == 0,
        "Hollow's image is read from the capturer's parent, by comm too");
}

void SessionAndShellHostsCaptureNothing() {
  std::puts("a session, shell or system host is never an INCLUDE root");
  const auto t = Desktop();
  Check(Target(950, t) == 0, "gnome-shell (it started most apps)");
  Check(Target(210, t) == 0, "a file manager window (it opens apps)");
  const char* hosts[] = {"plasmashell", "kwin_x11", "ksmserver", "Xorg",
                         "Xwayland", "xfce4-session", "xfce4-panel",
                         "xfdesktop", "cinnamon", "mate-panel", "dbus-daemon",
                         "bwrap", "xdg-desktop-portal-gtk", "gdm-x-session",
                         "sddm", "lightdm", "Thunar", "nemo-desktop"};
  for (const char* h : hosts) {
    ProcInfo by_exe{900, "", h};
    std::string what = std::string(h) + " (by exe)";
    Check(IsSessionOrShellHost(by_exe), what.c_str());
    ProcInfo by_comm{900, std::string(h).substr(0, 15), ""};
    what = std::string(h) + " (by its 15-char comm, exe unreadable)";
    Check(IsSessionOrShellHost(by_comm), what.c_str());
  }
  ProcInfo session{900, "gnome-session-b", ""};
  Check(IsSessionOrShellHost(session), "gnome-session-binary by its comm");
  ProcInfo app{900, "mpv", "mpv"};
  Check(!IsSessionOrShellHost(app), "an app is not a host");
  ProcInfo unknown{900, "", ""};
  Check(!IsSessionOrShellHost(unknown),
        "an unreadable process is not a host (flatpak sees no host pids)");
}

void BlindCapturerCapturesNothing() {
  std::puts("a capturer that cannot read itself or its chain captures nothing");
  auto blind = Desktop();
  blind.erase(kSelf);
  Check(Target(100, blind) == 0, "no /proc entry of its own: Hollow's window");
  Check(Target(200, blind) == 0, "no /proc entry of its own: any window");
  auto cut = Desktop();
  cut.erase(961);  // Hollow's parent outside this pid namespace
  cut.erase(1);
  Check(Target(1, cut) == 0, "pid 1 is never a root, even past a cut chain");
}

void OrdinaryWindowsKeepTheirTree() {
  std::puts("an ordinary window keeps its own tree");
  const auto t = Desktop();
  Check(Target(200, t) == 200, "an app the shell started");
  Check(Target(300, t) == 300,
        "a browser Hollow opened (its tree holds no Hollow process)");
  Check(Target(4242, t) == 4242,
        "a pid this sandbox cannot see (flatpak): direct match only");
  Check(Target(0, t) == 0, "an unresolved window: silence");
}

void StreamsOfHollowNeverRide() {
  std::puts("a stream Hollow or its renderer plays never rides a window share");
  const auto t = Desktop();
  const auto names = HollowNames(kSelf, Reader(t));
  Check(StreamRefused(400, "voices", names, Reader(t)),
        "another Hollow under the shared terminal, by its image");
  Check(StreamRefused(102, "", names, Reader(t)), "the renderer, by its image");
  Check(StreamRefused(200, "Hollow", names, Reader(t)),
        "a stream named Hollow, whatever its pid");
  Check(StreamRefused(0, "Hollow", names, Reader(t)),
        "a stream named Hollow with no pid");
  Check(!StreamRefused(200, "mpv", names, Reader(t)), "an app's stream");
  Check(!StreamRefused(4242, "Firefox", names, Reader(t)),
        "a stream from a pid this sandbox cannot see");
}

void LiveProc() {
#ifdef __linux__
  std::puts("the live /proc reader");
  ProcInfo self;
  Check(ReadProc(getpid(), &self) && self.ppid == getppid(),
        "reads this process's parent");
  const char* why = "";
  Check(WindowShareTarget(getpid(), getpid(), ReadProc, &why) == 0,
        "this process (the capturer): silence");
  Check(WindowShareTarget(getppid(), getpid(), ReadProc, &why) == 0,
        "its parent (Hollow): silence");
  const pid_t child = fork();
  if (child == 0) {
    execlp("sleep", "sleep", "30", static_cast<char*>(nullptr));
    _exit(127);
  }
  usleep(200 * 1000);
  Check(WindowShareTarget(child, getpid(), ReadProc, &why) == child,
        "a child running another program keeps its tree");
  kill(child, SIGKILL);
  waitpid(child, nullptr, 0);
#else
  std::puts("the live /proc reader: skipped (not Linux)");
#endif
}

}  // namespace

int main() {
  HollowsOwnWindowCapturesNothing();
  WindowsAboveHollowCaptureNothing();
  HollowImagesCaptureNothing();
  SessionAndShellHostsCaptureNothing();
  BlindCapturerCapturesNothing();
  OrdinaryWindowsKeepTheirTree();
  StreamsOfHollowNeverRide();
  LiveProc();
  if (failures) {
    std::printf("%d check(s) failed\n", failures);
    return 1;
  }
  std::puts("all share-target-linux checks passed");
  return 0;
}
