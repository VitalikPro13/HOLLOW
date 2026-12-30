#ifndef HOLLOW_BLUR_BINDING_HXX
#define HOLLOW_BLUR_BINDING_HXX

#include <cstdint>

// Hollow fork (#31): runtime binding to the camera background blur C ABI
// hollow_core exports (rust/hollow_core/src/blur_ffi.rs), found the way
// hollow_voice_binding.h describes. A wrong ABI version or a missing symbol
// leaves it unbound: Create gives nothing and Process never says "send".

// These mirror blur_ffi.rs field for field; both sides refuse another `size`.
struct HollowBlurInput {
  uint32_t size;
  uint32_t format;
  int32_t width;
  int32_t height;
  int32_t rotation;  // degrees clockwise to stand upright
  uint32_t full_range;
  const uint8_t* y;
  const uint8_t* u;
  const uint8_t* v;
  uint64_t len_y;
  uint64_t len_u;
  uint64_t len_v;
  int32_t stride_y;
  int32_t stride_u;
  int32_t stride_v;
  uint32_t reserved;
};
static_assert(sizeof(HollowBlurInput) == 88, "HollowBlurInput must match blur_ffi.rs");

struct HollowBlurOutput {
  uint32_t size;
  int32_t width;
  int32_t height;
  uint32_t reserved;
  uint8_t* y;
  uint8_t* u;
  uint8_t* v;
  uint64_t len_y;
  uint64_t len_u;
  uint64_t len_v;
  int32_t stride_y;
  int32_t stride_u;
  int32_t stride_v;
  uint32_t reserved2;
};
static_assert(sizeof(HollowBlurOutput) == 80, "HollowBlurOutput must match blur_ffi.rs");

struct HollowBlurStats {
  uint32_t size;
  uint32_t level;    // 1 full, 2 smaller picture, 3 everything blurred
  uint32_t trouble;  // 0 none, 1 too slow, 2 no usable mask
  uint32_t wants_30;
  uint32_t out_width;
  uint32_t out_height;
  float ms_avg;
  float ms_p95;
  float ms_shrink;
  float ms_model;
  float ms_mask;
  float ms_room;
  float ms_mix;
  uint32_t reserved;
  uint64_t sent;
  uint64_t whole;
  uint64_t refused;
};
static_assert(sizeof(HollowBlurStats) == 80, "HollowBlurStats must match blur_ffi.rs");

namespace hollow_blur {

constexpr uint32_t kAbiVersion = 1;
constexpr uint32_t kI420 = 1;

// Process answers. ONLY kSend lets the output leave; every other number, known
// or not, means that nothing does.
constexpr int kSend = 1;
constexpr int kBadArgs = -1;
constexpr int kDead = -3;  // for good

// Loads the models (a few ms; never on the camera thread). nullptr = no filter.
void* Create();
// The size the next output must have; asked before every picture.
bool OutputSize(void* handle, int width, int height, int* out_width,
                int* out_height);
// Camera thread. The planes must live until it returns, even past a Free.
int Process(void* handle, const HollowBlurInput& in, const HollowBlurOutput& out);
// The next picture gets a mask of its own.
void Reset(void* handle);
bool Stats(void* handle, HollowBlurStats* out);
void Free(void* handle);

}  // namespace hollow_blur

#endif  // HOLLOW_BLUR_BINDING_HXX
