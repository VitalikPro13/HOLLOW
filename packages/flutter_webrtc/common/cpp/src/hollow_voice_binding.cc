#include "hollow_voice_binding.h"

#include <atomic>
#include <cstdio>
#include <mutex>

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif

namespace hollow_voice {
namespace {

using AbiVersionFn = uint32_t (*)();
using CreateFn = void* (*)(int32_t, const char*);
using SetSettingsFn = int32_t (*)(void*, const char*);
using ProcessFn = int32_t (*)(void*, float*, int32_t, int32_t);
using SetFlagFn = void (*)(void*, int32_t);
using HandleFn = void (*)(void*);
using StatsFn = int32_t (*)(void*, HollowVoiceStats*);

// Published once by Bind(); g_bound is stored last with release, so a reader
// that sees it bound sees every pointer.
CreateFn g_create = nullptr;
SetSettingsFn g_set_settings = nullptr;
ProcessFn g_process = nullptr;
SetFlagFn g_set_muted = nullptr;
SetFlagFn g_set_hold = nullptr;
HandleFn g_reset = nullptr;
StatsFn g_stats = nullptr;
HandleFn g_free = nullptr;
std::once_flag g_bind_once;
std::atomic<bool> g_bound{false};

void* ResolveSym(const char* name) {
#ifdef _WIN32
  HMODULE mod = GetModuleHandleW(L"hollow_core.dll");
  if (!mod) {
    // Odd load order (capture raced ahead of FRB init): the loader refcounts
    // the mapped module or finds it next to the exe where cargokit puts it.
    mod = LoadLibraryW(L"hollow_core.dll");
  }
  if (!mod) return nullptr;
  return reinterpret_cast<void*>(GetProcAddress(mod, name));
#else
  static void* mod = dlopen("libhollow_core.so", RTLD_LAZY | RTLD_LOCAL);
  if (!mod) return nullptr;
  return dlsym(mod, name);
#endif
}

void BindImpl() {
  const auto abi =
      reinterpret_cast<AbiVersionFn>(ResolveSym("hollow_voice_abi_version"));
  if (!abi) {
    std::fprintf(stderr,
                 "[hollow_voice] hollow_core symbols not found; voice chain "
                 "unavailable\n");
    return;
  }
  const uint32_t v = abi();
  if (v != kAbiVersion) {
    std::fprintf(stderr,
                 "[hollow_voice] ABI mismatch (core %u, plugin expects %u); "
                 "voice chain unavailable\n",
                 v, kAbiVersion);
    return;
  }
  const auto create = reinterpret_cast<CreateFn>(ResolveSym("hollow_voice_create"));
  const auto set_settings =
      reinterpret_cast<SetSettingsFn>(ResolveSym("hollow_voice_set_settings"));
  const auto process = reinterpret_cast<ProcessFn>(ResolveSym("hollow_voice_process"));
  const auto set_muted =
      reinterpret_cast<SetFlagFn>(ResolveSym("hollow_voice_set_muted"));
  const auto set_hold = reinterpret_cast<SetFlagFn>(ResolveSym("hollow_voice_set_hold"));
  const auto reset = reinterpret_cast<HandleFn>(ResolveSym("hollow_voice_reset"));
  const auto stats = reinterpret_cast<StatsFn>(ResolveSym("hollow_voice_stats"));
  const auto free_fn = reinterpret_cast<HandleFn>(ResolveSym("hollow_voice_free"));
  if (!create || !set_settings || !process || !set_muted || !set_hold ||
      !reset || !stats || !free_fn) {
    std::fprintf(stderr,
                 "[hollow_voice] incomplete symbol set; voice chain "
                 "unavailable\n");
    return;
  }
  g_create = create;
  g_set_settings = set_settings;
  g_process = process;
  g_set_muted = set_muted;
  g_set_hold = set_hold;
  g_reset = reset;
  g_stats = stats;
  g_free = free_fn;
  g_bound.store(true, std::memory_order_release);
}

}  // namespace

bool Bind() {
  std::call_once(g_bind_once, BindImpl);
  return g_bound.load(std::memory_order_acquire);
}

bool IsBound() { return g_bound.load(std::memory_order_acquire); }

void* Create(int rate, const char* json) {
  if (!IsBound()) return nullptr;
  return g_create(static_cast<int32_t>(rate), json);
}

int SetSettings(void* handle, const char* json) {
  if (!IsBound() || handle == nullptr) return kBadArgs;
  return g_set_settings(handle, json);
}

int Process(void* handle, float* buf, int len, int rate) {
  if (!IsBound() || handle == nullptr) return kBadArgs;
  return g_process(handle, buf, static_cast<int32_t>(len),
                   static_cast<int32_t>(rate));
}

void SetMuted(void* handle, bool muted) {
  if (IsBound() && handle != nullptr) g_set_muted(handle, muted ? 1 : 0);
}

void SetHold(void* handle, bool hold) {
  if (IsBound() && handle != nullptr) g_set_hold(handle, hold ? 1 : 0);
}

void Reset(void* handle) {
  if (IsBound() && handle != nullptr) g_reset(handle);
}

int Stats(void* handle, HollowVoiceStats* out) {
  if (!IsBound() || handle == nullptr || out == nullptr) return kBadArgs;
  return g_stats(handle, out);
}

void Free(void* handle) {
  if (IsBound() && handle != nullptr) g_free(handle);
}

}  // namespace hollow_voice
