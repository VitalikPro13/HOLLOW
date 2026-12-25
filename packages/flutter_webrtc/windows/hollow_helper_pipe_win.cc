#include "hollow_helper_pipe.h"

#include <windows.h>

#include <cstdint>
#include <thread>

#include "hollow_spawn.h"

namespace flutter_webrtc_plugin {

namespace {

constexpr DWORD kStopGraceMs = 1500;
constexpr DWORD kKillGraceMs = 500;
// About a third of a second of sound: the default would hold 21 ms, and the
// capture waits whenever our reader is late by more.
constexpr DWORD kSoundPipeBytes = 64 * 1024;

void Close(HANDLE* handle) {
  if (*handle != nullptr) CloseHandle(*handle);
  *handle = nullptr;
}

std::wstring Wide(const std::string& utf8) {
  const int size = MultiByteToWideChar(CP_UTF8, 0, utf8.data(),
                                       static_cast<int>(utf8.size()), nullptr, 0);
  std::wstring wide(static_cast<size_t>(size > 0 ? size : 0), L'\0');
  if (size > 0) {
    MultiByteToWideChar(CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()),
                        wide.data(), size);
  }
  return wide;
}

// One argument as CommandLineToArgvW reads it back.
std::wstring Quoted(const std::wstring& arg) {
  std::wstring out = L"\"";
  size_t slashes = 0;
  for (wchar_t c : arg) {
    if (c == L'\\') {
      slashes++;
      continue;
    }
    out.append(c == L'"' ? slashes * 2 + 1 : slashes, L'\\');
    slashes = 0;
    out += c;
  }
  out.append(slashes * 2, L'\\');
  return out + L"\"";
}

// Ends with the helper, unless some other process got hold of the far end of
// the pipe it reads: then the read is cancelled, again if it was between two.
void JoinReader(std::thread* reader) {
  if (!reader->joinable()) return;
  HANDLE handle = reader->native_handle();
  while (WaitForSingleObject(handle, 50) == WAIT_TIMEOUT) {
    CancelSynchronousIo(handle);
  }
  reader->join();
}

}  // namespace

struct HelperPipe::Child {
  HANDLE job = nullptr;
  HANDLE process = nullptr;
  HANDLE in = nullptr;   // we write
  HANDLE out = nullptr;  // we read
  HANDLE err = nullptr;  // its log, we read
  std::thread logger;

  ~Child() {
    Close(&in);
    Close(&out);
    Close(&err);
    Close(&process);
    Close(&job);  // ends whatever still runs in it
  }
};

HelperPipe::HelperPipe(Events events) : events_(std::move(events)) {}
HelperPipe::~HelperPipe() { Stop(); }

bool HelperPipe::Start(
    const std::string& exe, const std::vector<std::string>& args,
    libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> source) {
  Stop();
  if (exe.empty() || !source) return false;
  auto child = std::make_unique<Child>();
  child->job = CreateJobObjectW(nullptr, nullptr);
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {};
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
  if (child->job == nullptr ||
      !SetInformationJobObject(child->job, JobObjectExtendedLimitInformation,
                               &limits, sizeof(limits))) {
    return false;
  }
  HANDLE child_in = nullptr, child_out = nullptr, child_err = nullptr;
  if (!MakePrivatePipe(&child_in, &child->in) ||
      !MakePrivatePipe(&child->out, &child_out, kSoundPipeBytes) ||
      !MakePrivatePipe(&child->err, &child_err)) {
    Close(&child_in);
    Close(&child_out);
    return false;
  }
  std::wstring command = Quoted(Wide(exe));
  for (const std::string& arg : args) command += L" " + Quoted(Wide(arg));
  PROCESS_INFORMATION process = {};
  if (!SpawnHelper(command, child_in, child_out, child_err, child->job,
                   &process)) {
    return false;
  }
  CloseHandle(process.hThread);
  child->process = process.hProcess;
  child_ = std::move(child);
  source_ = source;
  rest_.clear();
  line_.clear();
  stopping_ = false;
  reader_ = std::thread([this] { Read(); });
  child_->logger = std::thread([this] {
    char chunk[1024];
    DWORD got = 0;
    while (ReadFile(child_->err, chunk, sizeof(chunk), &got, nullptr)) {
      LogBytes(chunk, got);
    }
  });
  return true;
}

void HelperPipe::Read() {
  std::vector<uint8_t> chunk(16384);
  DWORD got = 0;
  // Fails once the helper, the only holder of the other end, is gone.
  while (ReadFile(child_->out, chunk.data(), static_cast<DWORD>(chunk.size()),
                  &got, nullptr)) {
    Deliver(chunk.data(), got);
    if (stopping_) rest_.clear();
  }
  if (!stopping_ && events_.ended) events_.ended();
}

void HelperPipe::Stop() {
  if (!child_) return;
  stopping_ = true;
  DWORD written = 0;
  WriteFile(child_->in, "Q", 1, &written, nullptr);
  Close(&child_->in);
  if (WaitForSingleObject(child_->process, kStopGraceMs) != WAIT_OBJECT_0) {
    TerminateJobObject(child_->job, 1);
    WaitForSingleObject(child_->process, kKillGraceMs);
  }
  JoinReader(&reader_);
  JoinReader(&child_->logger);
  child_.reset();
  source_ = nullptr;
}

}  // namespace flutter_webrtc_plugin
