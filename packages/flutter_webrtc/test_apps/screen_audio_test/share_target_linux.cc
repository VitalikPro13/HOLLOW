#include "share_target_linux.h"

#include <unistd.h>

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstring>

namespace share_target_linux {

namespace {

constexpr int kMaxAncestors = 64;

std::string Lower(std::string s) {
  for (auto& c : s) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
  return s;
}

bool Contains(const std::vector<int>& v, int pid) {
  return std::find(v.begin(), v.end(), pid) != v.end();
}

bool SharesAName(const std::vector<std::string>& a,
                 const std::vector<std::string>& b) {
  for (const auto& x : a) {
    if (std::find(b.begin(), b.end(), x) != b.end()) return true;
  }
  return false;
}

}  // namespace

bool ReadProc(int pid, ProcInfo* out) {
  if (pid <= 0 || !out) return false;
  char path[64];
  snprintf(path, sizeof(path), "/proc/%d/stat", pid);
  FILE* f = fopen(path, "r");
  if (!f) return false;
  char buf[512];
  size_t n = fread(buf, 1, sizeof(buf) - 1, f);
  fclose(f);
  if (n == 0) return false;
  buf[n] = '\0';
  // comm may hold spaces and parens: the state follows the LAST ')'.
  const char* open_paren = strchr(buf, '(');
  const char* close_paren = strrchr(buf, ')');
  if (!open_paren || !close_paren || close_paren < open_paren) return false;
  char state = 0;
  int ppid = -1;
  if (sscanf(close_paren + 1, " %c %d", &state, &ppid) != 2) return false;
  ProcInfo info;
  info.ppid = ppid;
  info.comm.assign(open_paren + 1, close_paren);
  snprintf(path, sizeof(path), "/proc/%d/exe", pid);
  char exe[4096];
  ssize_t len = readlink(path, exe, sizeof(exe) - 1);
  if (len > 0) {
    exe[len] = '\0';
    std::string full(exe);
    // A replaced binary reads "<path> (deleted)"; the name is the path's.
    const std::string deleted = " (deleted)";
    if (full.size() > deleted.size() &&
        full.compare(full.size() - deleted.size(), deleted.size(), deleted) ==
            0) {
      full.resize(full.size() - deleted.size());
    }
    const size_t slash = full.rfind('/');
    info.exe = slash == std::string::npos ? full : full.substr(slash + 1);
  }
  *out = info;
  return true;
}

std::vector<int> SelfAndAbove(int self_pid, const ProcReader& read) {
  std::vector<int> chain;
  int pid = self_pid;
  for (int depth = 0; depth < kMaxAncestors && pid > 0; ++depth) {
    if (std::find(chain.begin(), chain.end(), pid) != chain.end()) break;
    chain.push_back(pid);
    ProcInfo info;
    if (!read(pid, &info)) break;
    pid = info.ppid;
  }
  return chain;
}

std::vector<std::string> NamesOf(const ProcInfo& info) {
  std::vector<std::string> names;
  if (!info.exe.empty()) names.push_back(Lower(info.exe));
  if (!info.comm.empty()) names.push_back(Lower(info.comm));
  return names;
}

bool IsSessionOrShellHost(const ProcInfo& info) {
  // Hosts whose tree is the desktop: init and the user manager, session
  // managers, shells, panels and window managers (they launch apps), display
  // servers, the bus, portals and the sandbox, login and display managers,
  // and file managers (they open apps and some draw the desktop).
  static const char* kHosts[] = {
      "systemd", "init",
      "gnome-session", "gnome-session-binary", "ksmserver", "plasma_session",
      "startplasma-x11", "startplasma-wayland", "xfce4-session",
      "cinnamon-session", "cinnamon-session-binary", "mate-session",
      "lxsession", "lxqt-session", "x-session-manager",
      "gnome-shell", "mutter", "plasmashell", "kwin", "kwin_x11",
      "kwin_wayland", "krunner", "kded5", "kded6", "kdeinit5", "klauncher",
      "xfce4-panel", "xfdesktop", "xfwm4", "xfsettingsd", "cinnamon",
      "cinnamon-launcher", "muffin", "mate-panel", "marco", "budgie-panel",
      "budgie-wm", "budgie-daemon", "lxpanel", "lxqt-panel", "openbox",
      "fluxbox", "icewm", "enlightenment", "awesome", "i3", "sway", "bspwm",
      "sxhkd", "herbstluftwm", "xmonad", "dwm", "wayfire", "hyprland",
      "labwc", "plank", "latte-dock", "ulauncher", "albert",
      "x", "xorg", "xwayland",
      "dbus-daemon", "dbus-broker", "dbus-broker-launch", "bwrap",
      "flatpak-session-helper", "flatpak-portal", "xdg-desktop-portal",
      "xdg-document-portal", "xdg-permission-store",
      "gdm", "gdm3", "gdm-x-session", "gdm-wayland-session",
      "gdm-session-worker", "sddm", "sddm-helper", "lightdm", "login", "sshd",
      "nautilus", "nemo", "nemo-desktop", "caja", "thunar", "dolphin",
      "pcmanfm", "pcmanfm-qt", "spacefm",
  };
  constexpr size_t kCommMax = 15;  // TASK_COMM_LEN - 1
  for (const std::string& name : NamesOf(info)) {
    if (name.rfind("xdg-desktop-portal", 0) == 0) return true;
    for (const char* host : kHosts) {
      const std::string h(host);
      if (name == h) return true;
      if (name.size() == kCommMax && h.size() > kCommMax &&
          h.compare(0, kCommMax, name) == 0) {
        return true;
      }
    }
  }
  return false;
}

int WindowShareTarget(int window_pid, int self_pid, const ProcReader& read,
                      const char** why) {
  const char* verdict = "window";
  int target = window_pid;
  ProcInfo self;
  ProcInfo window;
  if (window_pid <= 1) {
    verdict = "unresolved";
    target = 0;
  } else if (!read(self_pid, &self)) {
    // Without the capturer's own chain nothing proves Hollow is not inside.
    verdict = "no-self";
    target = 0;
  } else if (Contains(SelfAndAbove(self_pid, read), window_pid)) {
    verdict = "hollow-or-above";
    target = 0;
  } else if (!read(window_pid, &window)) {
    // A pid this sandbox cannot see (flatpak): the stream match is direct
    // equality, which no Hollow stream meets.
    verdict = "not-visible";
  } else if (SharesAName(NamesOf(window), HollowNames(self_pid, read))) {
    verdict = "hollow-image";
    target = 0;
  } else if (IsSessionOrShellHost(window)) {
    verdict = "host";
    target = 0;
  }
  if (why) *why = verdict;
  return target;
}

std::vector<std::string> HollowNames(int self_pid, const ProcReader& read) {
  std::vector<std::string> names;
  ProcInfo self;
  if (!read(self_pid, &self)) return names;
  names = NamesOf(self);
  ProcInfo parent;
  if (self.ppid > 1 && read(self.ppid, &parent)) {
    for (auto& n : NamesOf(parent)) names.push_back(n);
  }
  return names;
}

bool StreamRefused(int pid, const std::string& app_name,
                   const std::vector<std::string>& hollow_names,
                   const ProcReader& read) {
  if (Lower(app_name) == "hollow") return true;
  ProcInfo info;
  return pid > 0 && read(pid, &info) &&
         SharesAName(NamesOf(info), hollow_names);
}

}  // namespace share_target_linux
