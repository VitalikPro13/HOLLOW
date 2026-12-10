#ifndef SCREEN_AUDIO_TEST_AUDIO_SESSION_ENUM_H_
#define SCREEN_AUDIO_TEST_AUDIO_SESSION_ENUM_H_

// Windows-only: enumerate active audio render sessions and resolve a shared
// WINDOW's process id to the SET of process ids that actually render its audio.
//
// Why this exists: sharing a specific window must capture only THAT app's audio
// (Discord-parity). The naive GetWindowThreadProcessId(hwnd) gives the window's
// process, which is the WRONG process for browsers/Electron — those render audio
// in a separate "Audio Service" utility child process. A WASAPI process-loopback
// INCLUDE on the window pid alone therefore yields silence. The fix is to
// enumerate the system's audio sessions, then map the window pid to the relevant
// audio-rendering pids via the process tree + image name, and INCLUDE that set.

#ifdef _WIN32

#include <windows.h>

#include <string>
#include <vector>

#include "share_audio_pick.h"

// One active (or inactive) audio render session on the system.
struct AudioSessionInfo {
  DWORD pid = 0;
  std::wstring image;  // lowercased basename, e.g. L"brave.exe" ("" if unknown)
  bool active = false;  // AudioSessionStateActive at enumeration time
};

// Enumerate audio render sessions across ALL render endpoints. Best-effort:
// returns whatever it can; failures on a single endpoint are skipped. Requires
// the calling thread to have CoInitializeEx'd (the capture thread does).
std::vector<AudioSessionInfo> EnumerateRenderAudioSessions();

// Resolve a top-level window HANDLE to its owning process id via
// GetWindowThreadProcessId. Returns 0 if the hwnd is invalid. This is the
// RELIABLE entry point: libwebrtc's desktop source `id` IS the decimal HWND, so
// passing the HWND through and resolving the pid HERE avoids depending on
// libwebrtc to populate a pid field (which it does NOT, reliably).
DWORD PidForWindowHandle(unsigned long long hwnd_value);

// Resolves a shared window's process id to the INCLUDE captures it needs, from
// the audio sessions and process tree as they are NOW (share_audio_pick.h has
// the rules: the window's own process, its image name, its subtree and its
// root's; top process of each family only; never Hollow or above). `keep` =
// pids already captured whose process lives. An EMPTY pick list is valid: the
// app renders no audio yet, so the caller captures silence, NOT system audio,
// and looks again later (#185: an app opens its session only when it first
// plays). `verbose` logs every match (at share start); later looks log only
// what the caller changes.
share_audio::Selection ResolveWindowAudioSources(DWORD window_pid,
                                                 const std::vector<DWORD>& keep,
                                                 bool verbose);

#endif  // _WIN32

#endif  // SCREEN_AUDIO_TEST_AUDIO_SESSION_ENUM_H_
