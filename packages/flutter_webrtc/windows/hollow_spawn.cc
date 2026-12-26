#include "hollow_spawn.h"

#include <algorithm>
#include <memory>
#include <vector>

namespace flutter_webrtc_plugin {

namespace {

// An inheritable copy of one of our own standard handles, null when Hollow has
// none (a window app started from Explorer).
HANDLE OurStandardHandle(DWORD which) {
  HANDLE ours = GetStdHandle(which);
  HANDLE copy = nullptr;
  if (ours == nullptr || ours == INVALID_HANDLE_VALUE ||
      !DuplicateHandle(GetCurrentProcess(), ours, GetCurrentProcess(), &copy, 0,
                       TRUE, DUPLICATE_SAME_ACCESS)) {
    return nullptr;
  }
  return copy;
}

}  // namespace

bool MakePrivatePipe(HANDLE* read_end, HANDLE* write_end, DWORD size) {
  return CreatePipe(read_end, write_end, nullptr, size) != FALSE;
}

bool SpawnHelper(const std::wstring& command_line, HANDLE in, HANDLE out,
                 HANDLE err, HANDLE job, PROCESS_INFORMATION* process) {
  STARTUPINFOEXW si = {};
  si.StartupInfo.cb = sizeof(si);
  si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  si.StartupInfo.hStdInput = in;
  si.StartupInfo.hStdOutput =
      out != nullptr ? out : OurStandardHandle(STD_OUTPUT_HANDLE);
  si.StartupInfo.hStdError =
      err != nullptr ? err : OurStandardHandle(STD_ERROR_HANDLE);

  std::vector<HANDLE> given;
  for (HANDLE h : {si.StartupInfo.hStdInput, si.StartupInfo.hStdOutput,
                   si.StartupInfo.hStdError}) {
    if (h != nullptr &&
        SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)) {
      given.push_back(h);
    }
  }

  SIZE_T size = 0;
  InitializeProcThreadAttributeList(nullptr, 1, 0, &size);
  std::vector<unsigned char> storage(size);
  auto* list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(storage.data());
  bool ok = InitializeProcThreadAttributeList(list, 1, 0, &size) != FALSE;
  if (ok) {
    si.lpAttributeList = list;
    ok = given.empty() ||
         UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                                   given.data(), given.size() * sizeof(HANDLE),
                                   nullptr, nullptr) != FALSE;
    std::vector<wchar_t> command(command_line.begin(), command_line.end());
    command.push_back(L'\0');
    // Suspended until it is in the job, so it cannot outlive Hollow between.
    const DWORD flags = CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT |
                        (job != nullptr ? CREATE_SUSPENDED : 0);
    ok = ok && CreateProcessW(nullptr, command.data(), nullptr, nullptr,
                              given.empty() ? FALSE : TRUE, flags, nullptr,
                              nullptr, &si.StartupInfo, process) != FALSE;
    DeleteProcThreadAttributeList(list);
  }
  for (HANDLE h : {si.StartupInfo.hStdInput, si.StartupInfo.hStdOutput,
                   si.StartupInfo.hStdError}) {
    if (h != nullptr) CloseHandle(h);
  }
  if (!ok || job == nullptr) return ok;
  if (AssignProcessToJobObject(job, process->hProcess) &&
      ResumeThread(process->hThread) != static_cast<DWORD>(-1)) {
    return true;
  }
  TerminateProcess(process->hProcess, 1);
  CloseHandle(process->hThread);
  CloseHandle(process->hProcess);
  *process = {};
  return false;
}

}  // namespace flutter_webrtc_plugin
