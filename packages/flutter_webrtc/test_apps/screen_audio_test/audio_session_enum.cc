#include "audio_session_enum.h"

#ifdef _WIN32

#include <audiopolicy.h>
#include <mmdeviceapi.h>
#include <tlhelp32.h>
#include <wrl/client.h>

#include <algorithm>
#include <cwctype>
#include <unordered_set>

#include "capture_log.h"

#pragma comment(lib, "Mmdevapi.lib")

using Microsoft::WRL::ComPtr;

namespace {

std::wstring ToLower(std::wstring s) {
  std::transform(s.begin(), s.end(), s.begin(),
                 [](wchar_t c) { return static_cast<wchar_t>(std::towlower(c)); });
  return s;
}

// Lowercased executable basename for a pid, or L"" if it can't be queried.
std::wstring ImageNameForPid(DWORD pid) {
  if (pid == 0) return L"";
  HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
  if (!h) return L"";
  wchar_t buf[MAX_PATH];
  DWORD size = MAX_PATH;
  std::wstring image;
  if (QueryFullProcessImageNameW(h, 0, buf, &size)) {
    std::wstring full(buf, size);
    size_t slash = full.find_last_of(L"\\/");
    image = (slash == std::wstring::npos) ? full : full.substr(slash + 1);
    image = ToLower(image);
  }
  CloseHandle(h);
  return image;
}

uint64_t CreationTime(DWORD pid) {
  HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
  if (!h) return 0;
  FILETIME created = {}, exited = {}, kernel = {}, user = {};
  uint64_t t = 0;
  if (GetProcessTimes(h, &created, &exited, &kernel, &user)) {
    t = (static_cast<uint64_t>(created.dwHighDateTime) << 32) |
        created.dwLowDateTime;
  }
  CloseHandle(h);
  return t;
}

// Every live process (parent + image), with creation times along the parent
// chains of `starts`: those are the only links the pick walks, and a time
// tells a real parent from a younger process that reused a dead one's pid.
share_audio::ProcTable SnapshotProcesses(const std::vector<DWORD>& starts) {
  share_audio::ProcTable procs;
  HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
  if (snap == INVALID_HANDLE_VALUE) return procs;
  PROCESSENTRY32W pe = {};
  pe.dwSize = sizeof(pe);
  if (Process32FirstW(snap, &pe)) {
    do {
      share_audio::Proc& p = procs[pe.th32ProcessID];
      p.parent = pe.th32ParentProcessID;
      p.image = ToLower(pe.szExeFile);
    } while (Process32NextW(snap, &pe));
  }
  CloseHandle(snap);

  std::unordered_set<DWORD> timed;
  for (DWORD start : starts) {
    DWORD cur = start;
    for (int depth = 0; depth < 64 && cur != 0; ++depth) {
      if (!timed.insert(cur).second) break;
      auto it = procs.find(cur);
      if (it == procs.end()) break;
      it->second.created = CreationTime(cur);
      cur = it->second.parent;
    }
  }
  return procs;
}

}  // namespace

DWORD PidForWindowHandle(unsigned long long hwnd_value) {
  if (hwnd_value == 0) return 0;
  HWND hwnd = reinterpret_cast<HWND>(static_cast<uintptr_t>(hwnd_value));
  if (!IsWindow(hwnd)) {
    CAPLOG("AudioSessionEnum: hwnd %llu is not a valid window", hwnd_value);
    return 0;
  }
  DWORD pid = 0;
  GetWindowThreadProcessId(hwnd, &pid);
  CAPLOG("AudioSessionEnum: hwnd %llu -> window pid %u", hwnd_value, pid);
  return pid;
}

std::vector<AudioSessionInfo> EnumerateRenderAudioSessions() {
  std::vector<AudioSessionInfo> out;

  ComPtr<IMMDeviceEnumerator> enumerator;
  HRESULT hr = CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr,
                                CLSCTX_ALL, IID_PPV_ARGS(&enumerator));
  if (FAILED(hr)) {
    CAPLOG("AudioSessionEnum: CoCreateInstance(MMDeviceEnumerator) 0x%08x", hr);
    return out;
  }

  // Loop ALL active render endpoints for completeness (a per-app stream may be
  // bound to a non-default device).
  ComPtr<IMMDeviceCollection> devices;
  hr = enumerator->EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &devices);
  if (FAILED(hr) || !devices) {
    CAPLOG("AudioSessionEnum: EnumAudioEndpoints 0x%08x", hr);
    return out;
  }

  UINT device_count = 0;
  devices->GetCount(&device_count);

  for (UINT d = 0; d < device_count; ++d) {
    ComPtr<IMMDevice> device;
    if (FAILED(devices->Item(d, &device)) || !device) continue;

    ComPtr<IAudioSessionManager2> mgr;
    if (FAILED(device->Activate(__uuidof(IAudioSessionManager2), CLSCTX_ALL,
                                nullptr, &mgr)) ||
        !mgr) {
      continue;
    }

    ComPtr<IAudioSessionEnumerator> sessions;
    if (FAILED(mgr->GetSessionEnumerator(&sessions)) || !sessions) continue;

    int session_count = 0;
    sessions->GetCount(&session_count);

    for (int s = 0; s < session_count; ++s) {
      ComPtr<IAudioSessionControl> ctrl;
      if (FAILED(sessions->GetSession(s, &ctrl)) || !ctrl) continue;

      ComPtr<IAudioSessionControl2> ctrl2;
      if (FAILED(ctrl.As(&ctrl2)) || !ctrl2) continue;

      // Skip the system/hidden sounds session (pid 0, not a real app).
      if (ctrl2->IsSystemSoundsSession() == S_OK) continue;

      DWORD pid = 0;
      if (FAILED(ctrl2->GetProcessId(&pid)) || pid == 0) continue;

      AudioSessionState state = AudioSessionStateInactive;
      ctrl->GetState(&state);

      AudioSessionInfo info;
      info.pid = pid;
      info.image = ImageNameForPid(pid);
      info.active = (state == AudioSessionStateActive);
      out.push_back(std::move(info));
    }
  }

  return out;
}

share_audio::Selection ResolveWindowAudioSources(DWORD window_pid,
                                                 const std::vector<DWORD>& keep,
                                                 bool verbose) {
  // EnumerateRenderAudioSessions needs a COM-initialized thread. The exe's main
  // thread (which calls this before starting capture) is NOT initialized — only
  // the capture threads init COM — so do it here. Only uninit if WE initialized
  // it (S_OK/S_FALSE); RPC_E_CHANGED_MODE means COM is already up on this thread
  // in another apartment, which still serves our transient CoCreateInstance.
  HRESULT hr_com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  const bool we_init_com = (hr_com == S_OK || hr_com == S_FALSE);
  const std::vector<AudioSessionInfo> infos = EnumerateRenderAudioSessions();
  if (we_init_com) CoUninitialize();

  const DWORD self_pid = GetCurrentProcessId();
  std::vector<DWORD> starts{self_pid, window_pid};
  starts.insert(starts.end(), keep.begin(), keep.end());
  for (const AudioSessionInfo& info : infos) starts.push_back(info.pid);
  const share_audio::ProcTable procs = SnapshotProcesses(starts);

  // Images from the same snapshot as the window's, so the image rule compares
  // like with like.
  std::vector<share_audio::Session> sessions;
  for (const AudioSessionInfo& info : infos) {
    auto it = procs.find(info.pid);
    sessions.push_back(
        {info.pid, it != procs.end() ? it->second.image : info.image});
  }
  std::vector<uint32_t> keep32(keep.begin(), keep.end());
  share_audio::Selection sel = share_audio::PickShareSources(
      window_pid, sessions, procs, self_pid, keep32);

  if (verbose) {
    auto wit = procs.find(window_pid);
    CAPLOG("AudioSessionEnum: window pid %u image='%ls', %zu render session(s)",
           window_pid, wit != procs.end() ? wit->second.image.c_str() : L"",
           infos.size());
    if (procs.find(self_pid) == procs.end()) {
      CAPLOG("AudioSessionEnum: no process snapshot -> capturing silence");
    }
    for (const share_audio::Pick& p : sel.picks) {
      auto it = procs.find(p.pid);
      CAPLOG("AudioSessionEnum:   INCLUDE pid %u image='%ls' (%s)", p.pid,
             it != procs.end() ? it->second.image.c_str() : L"", p.why);
    }
    for (uint32_t pid : sel.covered) {
      CAPLOG("AudioSessionEnum:   pid %u is under an included process", pid);
    }
    for (uint32_t pid : sel.refused) {
      CAPLOG("AudioSessionEnum:   REFUSE pid %u: Hollow or a process above it "
             "(carries the call audio)", pid);
    }
    if (sel.picks.empty()) {
      CAPLOG("AudioSessionEnum: no audio sessions match window pid %u -> "
             "capturing silence until the app plays", window_pid);
    }
  }
  return sel;
}

#endif  // _WIN32
