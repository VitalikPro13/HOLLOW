#include "share_audio_pick.h"

#include <algorithm>

namespace share_audio {

namespace {

// Parent chains are walked a bounded number of steps: pid reuse can still
// form a loop the creation-time check misses (unknown times).
constexpr int kMaxAncestors = 64;
constexpr int kMaxTopWalk = 12;
constexpr int kMaxSubtreeWalk = 24;

const std::wstring& ImageOf(const ProcTable& procs, uint32_t pid) {
  static const std::wstring kNone;
  auto it = procs.find(pid);
  return it == procs.end() ? kNone : it->second.image;
}

// Walks up from the window's process to its last ancestor that is neither a
// shell host nor barred: a tab's audio service hangs off the browser root, but
// a browser Hollow launched must not climb into Hollow's tree.
uint32_t TopAncestor(const ProcTable& procs, uint32_t pid,
                     const std::unordered_set<uint32_t>& barred) {
  uint32_t top = pid;
  std::unordered_set<uint32_t> seen;
  for (int depth = 0; depth < kMaxTopWalk; ++depth) {
    if (!seen.insert(top).second) break;
    const uint32_t parent = ParentOf(procs, top);
    if (parent == 0) break;
    if (IsShellOrSystemHost(ImageOf(procs, parent))) break;
    if (barred.count(parent)) break;
    top = parent;
  }
  return top;
}

// Is `pid` under `root` (root itself counts)? Never chains through a shell
// host or a barred process: nothing is reached through Hollow.
bool InSubtree(const ProcTable& procs, uint32_t pid, uint32_t root,
               const std::unordered_set<uint32_t>& barred) {
  uint32_t cur = pid;
  std::unordered_set<uint32_t> seen;
  for (int depth = 0; depth < kMaxSubtreeWalk; ++depth) {
    if (cur == root) return true;
    if (!seen.insert(cur).second) break;
    const uint32_t parent = ParentOf(procs, cur);
    if (parent == 0) break;
    if (IsShellOrSystemHost(ImageOf(procs, parent))) break;
    if (barred.count(parent)) break;
    cur = parent;
  }
  return false;
}

// True when a proper ancestor of `pid` is in `set` (the real tree, shell hosts
// included: an INCLUDE capture of explorer.exe carries everything under it).
bool HasAncestorIn(const ProcTable& procs, uint32_t pid,
                   const std::unordered_set<uint32_t>& set) {
  uint32_t cur = pid;
  std::unordered_set<uint32_t> seen{pid};
  for (int depth = 0; depth < kMaxAncestors; ++depth) {
    const uint32_t parent = ParentOf(procs, cur);
    if (parent == 0 || !seen.insert(parent).second) return false;
    if (set.count(parent)) return true;
    cur = parent;
  }
  return false;
}

}  // namespace

bool IsShellOrSystemHost(const std::wstring& image) {
  // The shell, session and service hosts, the COM and task hosts that run
  // many unrelated apps' parts, and the audio engine. "" = an unknown image.
  static const wchar_t* kHosts[] = {
      L"",
      L"system",
      L"registry",
      L"smss.exe",
      L"csrss.exe",
      L"wininit.exe",
      L"winlogon.exe",
      L"services.exe",
      L"lsass.exe",
      L"svchost.exe",
      L"userinit.exe",
      L"explorer.exe",
      L"sihost.exe",
      L"dwm.exe",
      L"fontdrvhost.exe",
      L"ctfmon.exe",
      L"conhost.exe",
      L"dllhost.exe",
      L"taskhostw.exe",
      L"runtimebroker.exe",
      L"applicationframehost.exe",
      L"shellexperiencehost.exe",
      L"startmenuexperiencehost.exe",
      L"shellhost.exe",
      L"searchhost.exe",
      L"textinputhost.exe",
      L"wmiprvse.exe",
      L"audiodg.exe",
  };
  for (const wchar_t* h : kHosts) {
    if (image == h) return true;
  }
  return false;
}

uint32_t ParentOf(const ProcTable& procs, uint32_t pid) {
  auto child = procs.find(pid);
  if (child == procs.end()) return 0;
  const uint32_t parent = child->second.parent;
  if (parent == 0 || parent == pid) return 0;
  auto p = procs.find(parent);
  if (p == procs.end()) return 0;
  if (p->second.created != 0 && child->second.created != 0 &&
      p->second.created > child->second.created) {
    return 0;
  }
  return parent;
}

std::unordered_set<uint32_t> HollowAndAbove(const ProcTable& procs,
                                            uint32_t self_pid) {
  std::unordered_set<uint32_t> out{self_pid};
  uint32_t cur = self_pid;
  for (int depth = 0; depth < kMaxAncestors; ++depth) {
    const uint32_t parent = ParentOf(procs, cur);
    if (parent == 0 || !out.insert(parent).second) break;
    cur = parent;
  }
  return out;
}

std::unordered_set<uint32_t> BarredPids(const ProcTable& procs,
                                        uint32_t self_pid) {
  std::unordered_set<uint32_t> out = HollowAndAbove(procs, self_pid);
  std::vector<uint32_t> raw;
  for (uint32_t pid : out) {
    auto it = procs.find(pid);
    if (it != procs.end() && it->second.parent != 0) {
      raw.push_back(it->second.parent);
    }
  }
  out.insert(raw.begin(), raw.end());
  return out;
}

std::vector<std::wstring> HollowImages(const ProcTable& procs,
                                       uint32_t self_pid) {
  std::vector<std::wstring> out{L"hollow.exe"};
  for (uint32_t pid : {self_pid, ParentOf(procs, self_pid)}) {
    const std::wstring& image = ImageOf(procs, pid);
    if (pid != 0 && !image.empty() &&
        std::find(out.begin(), out.end(), image) == out.end()) {
      out.push_back(image);
    }
  }
  return out;
}

Selection PickShareSources(uint32_t window_pid,
                           const std::vector<Session>& sessions,
                           const ProcTable& procs, uint32_t self_pid,
                           const std::vector<uint32_t>& keep) {
  Selection sel;
  if (procs.find(self_pid) == procs.end()) return sel;
  const std::unordered_set<uint32_t> barred = BarredPids(procs, self_pid);
  // Hollow's own window, or one above it: every way down from there passes
  // through Hollow or carries it.
  if (window_pid == 0 || barred.count(window_pid)) return sel;
  const std::vector<std::wstring> own_images = HollowImages(procs, self_pid);
  const std::wstring& window_image = ImageOf(procs, window_pid);
  // A shell host's image names no app: every folder window, the taskbar and
  // the Start menu share it.
  const bool image_rule = !IsShellOrSystemHost(window_image);
  const uint32_t top = TopAncestor(procs, window_pid, barred);

  auto matches = [&](uint32_t pid, const std::wstring& image) -> const char* {
    if (procs.find(pid) == procs.end()) return nullptr;  // exited
    if (pid == window_pid) return "self";
    if (image_rule && image == window_image) return "image";
    if (InSubtree(procs, pid, window_pid, barred)) return "descendant-of-window";
    if (top != window_pid && InSubtree(procs, pid, top, barred)) {
      return "descendant-of-root";
    }
    return nullptr;
  };
  // Hollow, anything above it or holding a pid its chain names, any process
  // with Hollow's or the capturer's image (the share-audio and voice render
  // children), and every shell or system host: an INCLUDE takes the whole tree.
  auto refused = [&](uint32_t pid, const std::wstring& image) {
    if (barred.count(pid)) return true;
    for (const std::wstring* im : {&image, &ImageOf(procs, pid)}) {
      if (IsShellOrSystemHost(*im)) return true;
      if (std::find(own_images.begin(), own_images.end(), *im) !=
          own_images.end()) {
        return true;
      }
    }
    return false;
  };

  // Candidates in a stable order: what is already captured first, so the cap
  // never drops a live source for a new one. A kept pid passes the same match
  // as a new one (it may have exited, or no longer belong to the window).
  std::vector<Pick> candidates;
  std::unordered_set<uint32_t> seen;
  auto consider = [&](uint32_t pid, const std::wstring& image, const char* why) {
    if (pid == 0 || !seen.insert(pid).second) return;
    if (refused(pid, image)) {
      sel.refused.push_back(pid);
      return;
    }
    candidates.push_back({pid, why});
  };

  for (uint32_t pid : keep) {
    const std::wstring& image = ImageOf(procs, pid);
    if (matches(pid, image)) consider(pid, image, "kept");
  }
  for (const Session& s : sessions) {
    if (const char* why = matches(s.pid, s.image)) consider(s.pid, s.image, why);
  }

  std::unordered_set<uint32_t> all;
  for (const Pick& c : candidates) all.insert(c.pid);
  for (const Pick& c : candidates) {
    if (HasAncestorIn(procs, c.pid, all)) {
      sel.covered.push_back(c.pid);
    } else if (sel.picks.size() < kMaxShareSources) {
      sel.picks.push_back(c);
    }
  }
  return sel;
}

}  // namespace share_audio
