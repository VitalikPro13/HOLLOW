#ifndef SCREEN_AUDIO_TEST_SHARE_AUDIO_PICK_H_
#define SCREEN_AUDIO_TEST_SHARE_AUDIO_PICK_H_

// Which processes a Windows WINDOW share captures with process-loopback
// INCLUDE, decided over a snapshot of the process tree and the audio sessions.
// Platform-neutral so it builds and is unit-tested on any host
// (packages/flutter_webrtc/linux/test/run_native_tests.sh share-pick); the
// Windows side (audio_session_enum.cc) only fills the snapshot.
//
// An INCLUDE capture takes a process's whole TREE, which decides two rules:
//   * only the TOP process of a family is captured: a parent's capture already
//     carries its children, and capturing both plays the child twice (+6 dB);
//   * never Hollow or any process above it: their tree carries the call
//     voices Hollow plays (sharing an Explorer window INCLUDE-trees
//     explorer.exe, the parent of a Hollow started from the shell). The
//     capturer is Hollow's child, so "Hollow and above" is the capturer's own
//     ancestor chain.

#include <cstddef>
#include <cstdint>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace share_audio {

struct Proc {
  uint32_t parent = 0;
  std::wstring image;    // lowercased basename, e.g. L"brave.exe"
  uint64_t created = 0;  // creation time, 0 = unknown
};

// pid -> process, as one snapshot of the live processes.
using ProcTable = std::unordered_map<uint32_t, Proc>;

struct Session {
  uint32_t pid = 0;
  std::wstring image;  // lowercased basename ("" if unknown)
};

struct Pick {
  uint32_t pid = 0;
  const char* why = "";  // self, image, descendant-of-window, descendant-of-root, kept
};

struct Selection {
  std::vector<Pick> picks;         // the INCLUDE roots to capture
  std::vector<uint32_t> refused;   // matched, but Hollow or above
  std::vector<uint32_t> covered;   // matched or kept, under a picked ancestor
};

// More INCLUDE captures than this are never opened for one share.
constexpr size_t kMaxShareSources = 16;

// Images that host unrelated apps: never walked up into or through.
bool IsShellOrSystemHost(const std::wstring& image);

// The parent of `pid` if the snapshot holds both and the parent is not younger
// than the child (a younger "parent" reused a dead parent's pid); else 0.
uint32_t ParentOf(const ProcTable& procs, uint32_t pid);

// The capturer and every ancestor of it: Hollow and everything above Hollow.
std::unordered_set<uint32_t> HollowAndAbove(const ProcTable& procs,
                                            uint32_t self_pid);

// The INCLUDE roots for a share of the window owned by `window_pid`.
// A session matches when its process is the window's, has the window's image
// name (browser and Electron helpers share the exe name), or sits under the
// window's process or under its top ancestor below the shell and below Hollow.
// `keep` = pids already captured whose process still lives: they stay unless a
// picked ancestor covers them. A snapshot without `self_pid` picks nothing
// (Hollow's place in the tree is unknown, so nothing is provably clear of it).
Selection PickShareSources(uint32_t window_pid,
                           const std::vector<Session>& sessions,
                           const ProcTable& procs, uint32_t self_pid,
                           const std::vector<uint32_t>& keep);

}  // namespace share_audio

#endif  // SCREEN_AUDIO_TEST_SHARE_AUDIO_PICK_H_
