#ifndef HOLLOW_VOICE_BINDING_HXX
#define HOLLOW_VOICE_BINDING_HXX

#include <cstdint>

// Hollow fork: runtime binding to the voice chain C ABI hollow_core exports
// (rust/hollow_core/src/voice_ffi.rs: noise suppression, high-pass, EQ,
// de-esser, leveler, upward compressor, compressor, limiter). The plugin never
// links hollow_core; the symbols come from the ALREADY-LOADED library:
//   - Windows: GetModuleHandleW(L"hollow_core.dll"), else LoadLibraryW.
//   - Linux: dlopen("libhollow_core.so"). Dart's DynamicLibrary.open is
//     RTLD_LOCAL, so dlsym(RTLD_DEFAULT) finds nothing; glibc dedupes by inode
//     and the plugin's $ORIGIN rpath resolves the soname from bundle/lib/.
// A version handshake guards symbol drift: on a mismatch or any missing symbol
// the binding stays unbound and every call is a no-op (frames pass through
// untouched, Dart turns WebRTC's own noise suppression back on).

// Mirrors HollowVoiceStats in voice_ffi.rs field for field; `size` is set by
// the caller and Rust fills min(size, its own).
struct HollowVoiceStats {
  uint32_t size;
  int32_t engine;    // 0 off, 1 dpdfnet, 2 rnnoise
  int32_t fallback;  // 0 none, 1 narrowband, 2 too slow, 3 engine error,
                     // 4 few CPU threads
  float ns_ms_ema;
  float ns_ms_p99;
  float vad;  // 0..1, -1 unknown
  float input_db;
  float output_db;
  float leveler_db;
  float upward_db;
  float comp_gr_db;
  float limiter_gr_db;
  float deess_gr_db;
  float delay_ms;
  uint64_t frames;
};
static_assert(sizeof(HollowVoiceStats) == 64, "HollowVoiceStats must match voice_ffi.rs");

namespace hollow_voice {

constexpr uint32_t kAbiVersion = 1;

// process() return codes.
constexpr int kOk = 0;
constexpr int kBadArgs = 1;
constexpr int kEngineError = 2;  // frame passed through, Rust fell back
constexpr int kPanic = 3;        // caught in Rust, frame untouched
constexpr int kUnsupported = 4;  // shape it cannot run, frame untouched

// Idempotent; true once the ABI is resolved and its version matches.
bool Bind();
bool IsBound();

// Blocking (weights + calibration): background threads only. nullptr on
// failure. json may be nullptr (defaults).
void* Create(int rate, const char* json);
// Any thread, serialized by the caller against Free. 0 ok, 1 parse error.
int SetSettings(void* handle, const char* json);
// Audio thread only: one 10 ms fullband mono frame of int16-scale floats, in
// place. Returns 1 when unbound.
int Process(void* handle, float* buf, int len, int rate);
void SetMuted(void* handle, bool muted);
void SetHold(void* handle, bool hold);
// Audio thread, before the first frame of a restarted stream.
void Reset(void* handle);
// Any thread, serialized by the caller against Free. 0 ok.
int Stats(void* handle, HollowVoiceStats* out);
// Only through a processor's retire path, or on a handle no thread can enter.
void Free(void* handle);

}  // namespace hollow_voice

#endif  // HOLLOW_VOICE_BINDING_HXX
