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
//   * never Hollow, anything above it or anything Hollow started: their tree
//     carries the call voices or a watched share's audio. The capturer is
//     Hollow's child, so "Hollow and above" is the capturer's own ancestor
//     chain; a window there captures nothing, and no walk passes through it;
//   * never a shell or system host (explorer.exe's tree is most of the
//     desktop, whoever launched Hollow).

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
  std::vector<uint32_t> refused;   // matched, but Hollow's, above it or a host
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

// HollowAndAbove plus the raw parent pid each of them names, linked or not: a
// process that reused a dead launcher's pid may still carry Hollow's tree.
std::unordered_set<uint32_t> BarredPids(const ProcTable& procs,
                                        uint32_t self_pid);

// hollow.exe, the capturer's image and its parent's: Hollow's own children
// (the voice and share-audio renderers) run under these.
std::vector<std::wstring> HollowImages(const ProcTable& procs,
                                       uint32_t self_pid);

// The INCLUDE roots for a share of the window owned by `window_pid`.
// A session matches when its process is the window's, has the window's image
// name (browser and Electron helpers share the exe name; never a shell host's),
// or sits under the window's process or under its top ancestor below the shell
// and below Hollow. `keep` = pids already captured: each stays only while it is
// in the snapshot and still matches, and no picked ancestor covers it. A
// snapshot without `self_pid`, and a window of Hollow or above, pick nothing.
Selection PickShareSources(uint32_t window_pid,
                           const std::vector<Session>& sessions,
                           const ProcTable& procs, uint32_t self_pid,
                           const std::vector<uint32_t>& keep);

}  // namespace share_audio

#endif  // SCREEN_AUDIO_TEST_SHARE_AUDIO_PICK_H_
