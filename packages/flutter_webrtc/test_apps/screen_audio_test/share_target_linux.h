#ifndef SCREEN_AUDIO_TEST_SHARE_TARGET_LINUX_H_
#define SCREEN_AUDIO_TEST_SHARE_TARGET_LINUX_H_

// Which process tree a Linux WINDOW share captures (#185). The sink-input
// capturer INCLUDEs every stream whose process is the target or under it, so
// a target that is Hollow, the capturer or anything above them carries the
// call voices Hollow plays in-process and a watched share's renderer: such a
// window captures nothing. Platform-neutral (the process facts come through a
// reader) so it is unit-tested on any host
// (packages/flutter_webrtc/linux/test/run_native_tests.sh share-target-linux).

#include <functional>
#include <string>
#include <vector>

namespace share_target_linux {

struct ProcInfo {
  int ppid = -1;
  std::string comm;  // /proc/<pid>/comm, at most 15 chars
  std::string exe;   // basename of /proc/<pid>/exe, "" = unreadable
};

// Fills `out` for `pid`; false when the process is not visible.
using ProcReader = std::function<bool(int pid, ProcInfo* out)>;

// The live /proc reader.
bool ReadProc(int pid, ProcInfo* out);

// The capturer and every ancestor of it: Hollow and everything above Hollow.
std::vector<int> SelfAndAbove(int self_pid, const ProcReader& read);

// The names a process answers to here (exe basename, comm), lowercased.
std::vector<std::string> NamesOf(const ProcInfo& info);

// Session, shell, compositor, display server, bus, portal and sandbox hosts,
// and the file managers that draw the desktop: their tree is most of it.
bool IsSessionOrShellHost(const ProcInfo& info);

// The INCLUDE root for a share of the window owned by `window_pid`, or 0 for
// silence. `why` names the verdict for the log.
int WindowShareTarget(int window_pid, int self_pid, const ProcReader& read,
                      const char** why);

// The image names of Hollow (the capturer's parent) and the capturer, whose
// processes (Hollow, its voice and share-audio renderers, another Hollow) a
// window share never captures.
std::vector<std::string> HollowNames(int self_pid, const ProcReader& read);

// True when a stream played by `pid` must stay out of a window share whatever
// tree it sits in: a process with one of `hollow_names`, or a stream named
// "Hollow" (the renderer's).
bool StreamRefused(int pid, const std::string& app_name,
                   const std::vector<std::string>& hollow_names,
                   const ProcReader& read);

}  // namespace share_target_linux

#endif  // SCREEN_AUDIO_TEST_SHARE_TARGET_LINUX_H_
