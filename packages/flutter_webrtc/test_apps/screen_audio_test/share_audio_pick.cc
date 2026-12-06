#include "share_audio_pick.h"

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
// shell host nor Hollow-or-above: a tab's audio service hangs off the browser
// root, but a browser Hollow launched must not climb into Hollow's tree.
uint32_t TopAncestor(const ProcTable& procs, uint32_t pid,
                     const std::unordered_set<uint32_t>& hollow) {
  uint32_t top = pid;
  std::unordered_set<uint32_t> seen;
  for (int depth = 0; depth < kMaxTopWalk; ++depth) {
    if (!seen.insert(top).second) break;
    const uint32_t parent = ParentOf(procs, top);
    if (parent == 0) break;
    if (IsShellOrSystemHost(ImageOf(procs, parent))) break;
    if (hollow.count(parent)) break;
    top = parent;
  }
  return top;
}

// Is `pid` under `root` (root itself counts)? Never chains through a shell
// host, nor through Hollow-or-above unless that is the root itself.
bool InSubtree(const ProcTable& procs, uint32_t pid, uint32_t root,
               const std::unordered_set<uint32_t>& hollow) {
  uint32_t cur = pid;
  std::unordered_set<uint32_t> seen;
  for (int depth = 0; depth < kMaxSubtreeWalk; ++depth) {
    if (cur == root) return true;
    if (!seen.insert(cur).second) break;
    const uint32_t parent = ParentOf(procs, cur);
    if (parent == 0) break;
    if (IsShellOrSystemHost(ImageOf(procs, parent))) break;
    if (parent != root && hollow.count(parent)) break;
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
  static const wchar_t* kHosts[] = {
      L"explorer.exe", L"svchost.exe",  L"services.exe",      L"wininit.exe",
      L"winlogon.exe", L"userinit.exe", L"runtimebroker.exe", L"",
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

Selection PickShareSources(uint32_t window_pid,
                           const std::vector<Session>& sessions,
                           const ProcTable& procs, uint32_t self_pid,
                           const std::vector<uint32_t>& keep) {
  Selection sel;
  if (procs.find(self_pid) == procs.end()) return sel;
  const std::unordered_set<uint32_t> hollow = HollowAndAbove(procs, self_pid);

  // Candidates in a stable order: what is already captured first, so the cap
  // never drops a live source for a new one.
  std::vector<Pick> candidates;
  std::unordered_set<uint32_t> seen;
  auto consider = [&](uint32_t pid, const char* why) {
    if (pid == 0 || !seen.insert(pid).second) return;
    if (hollow.count(pid)) {
      sel.refused.push_back(pid);
      return;
    }
    candidates.push_back({pid, why});
  };

  for (uint32_t pid : keep) consider(pid, "kept");

  if (window_pid != 0) {
    const std::wstring& window_image = ImageOf(procs, window_pid);
    const uint32_t top = TopAncestor(procs, window_pid, hollow);
    for (const Session& s : sessions) {
      if (procs.find(s.pid) == procs.end()) continue;  // exited
      const char* why = nullptr;
      if (s.pid == window_pid) {
        why = "self";
      } else if (!window_image.empty() && s.image == window_image) {
        why = "image";
      } else if (InSubtree(procs, s.pid, window_pid, hollow)) {
        why = "descendant-of-window";
      } else if (top != window_pid && InSubtree(procs, s.pid, top, hollow)) {
        why = "descendant-of-root";
      }
      if (why) consider(s.pid, why);
    }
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
