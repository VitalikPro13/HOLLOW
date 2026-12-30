#include "hollow_blur_binding.h"

#include <cstdio>

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif

namespace hollow_blur {
namespace {

struct Abi {
  uint32_t (*version)() = nullptr;
  void* (*create)(uint32_t) = nullptr;
  int32_t (*output_size)(void*, int32_t, int32_t, int32_t*, int32_t*) = nullptr;
  int32_t (*process)(void*, const HollowBlurInput*,
                     const HollowBlurOutput*) = nullptr;
  void (*reset)(void*) = nullptr;
  int32_t (*stats)(void*, HollowBlurStats*) = nullptr;
  void (*free)(void*) = nullptr;
  bool bound = false;
};

template <typename Fn>
bool Resolve(const char* name, Fn* fn) {
#ifdef _WIN32
  HMODULE mod = GetModuleHandleW(L"hollow_core.dll");
  if (!mod) mod = LoadLibraryW(L"hollow_core.dll");
  void* sym = mod ? reinterpret_cast<void*>(GetProcAddress(mod, name)) : nullptr;
#else
  // Dart opens it RTLD_LOCAL, so only a handle of our own finds its symbols.
  static void* mod = dlopen("libhollow_core.so", RTLD_LAZY | RTLD_LOCAL);
  void* sym = mod ? dlsym(mod, name) : nullptr;
#endif
  *fn = reinterpret_cast<Fn>(sym);
  return sym != nullptr;
}

Abi Bind() {
  Abi abi;
  if (!Resolve("hollow_blur_abi_version", &abi.version)) {
    std::fprintf(stderr, "[hollow_blur] not in hollow_core; no camera blur\n");
    return abi;
  }
  const uint32_t version = abi.version();
  if (version != kAbiVersion) {
    std::fprintf(stderr,
                 "[hollow_blur] ABI mismatch (core %u, plugin expects %u); no "
                 "camera blur\n",
                 version, kAbiVersion);
    return abi;
  }
  abi.bound = Resolve("hollow_blur_create", &abi.create) &&
              Resolve("hollow_blur_output_size", &abi.output_size) &&
              Resolve("hollow_blur_process", &abi.process) &&
              Resolve("hollow_blur_reset", &abi.reset) &&
              Resolve("hollow_blur_stats", &abi.stats) &&
              Resolve("hollow_blur_free", &abi.free);
  if (!abi.bound) {
    std::fprintf(stderr, "[hollow_blur] incomplete symbol set; no camera blur\n");
  }
  return abi;
}

const Abi& Core() {
  static const Abi abi = Bind();
  return abi;
}

bool Usable(void* handle) { return handle != nullptr && Core().bound; }

}  // namespace

void* Create() { return Core().bound ? Core().create(kAbiVersion) : nullptr; }

bool OutputSize(void* handle, int width, int height, int* out_width,
                int* out_height) {
  int32_t w = 0, h = 0;
  if (!Usable(handle) || Core().output_size(handle, width, height, &w, &h) != 1) {
    return false;
  }
  *out_width = w;
  *out_height = h;
  return true;
}

int Process(void* handle, const HollowBlurInput& in, const HollowBlurOutput& out) {
  return Usable(handle) ? Core().process(handle, &in, &out) : kBadArgs;
}

void Reset(void* handle) {
  if (Usable(handle)) Core().reset(handle);
}

bool Stats(void* handle, HollowBlurStats* out) {
  out->size = sizeof(*out);
  return Usable(handle) && Core().stats(handle, out) == 0;
}

void Free(void* handle) {
  if (Usable(handle)) Core().free(handle);
}

}  // namespace hollow_blur
