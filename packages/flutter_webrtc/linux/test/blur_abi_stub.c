/* Test-only stand-in for hollow_core's camera blur C ABI
 * (rust/hollow_core/src/blur_ffi.rs), built as libhollow_core.so so the REAL
 * runtime binding resolves it. The filtered picture is luma 7; an answer other
 * than "send" leaves luma 9 in the output, so a glue that sends it anyway
 * shows. A test steers and reads it through the stub_* calls. STUB_ABI picks
 * the version it reports; STUB_NO_RESET leaves out one symbol. Never shipped. */
#include <pthread.h>
#include <stdint.h>
#include <string.h>

#include "blur_abi_stub.h"

#ifndef STUB_ABI
#define STUB_ABI 1
#endif
#define EXPORT __attribute__((visibility("default")))

typedef struct {
  uint32_t size, format;
  int32_t width, height, rotation;
  uint32_t full_range;
  const uint8_t *y, *u, *v;
  uint64_t len_y, len_u, len_v;
  int32_t stride_y, stride_u, stride_v;
  uint32_t reserved;
} Input;

typedef struct {
  uint32_t size;
  int32_t width, height;
  uint32_t reserved;
  uint8_t *y, *u, *v;
  uint64_t len_y, len_u, len_v;
  int32_t stride_y, stride_u, stride_v;
  uint32_t reserved2;
} Output;

typedef struct {
  uint32_t size, level, trouble, wants_30, out_width, out_height;
  float ms_avg, ms[6];
  uint32_t reserved;
  uint64_t sent, whole, refused;
} Stats;

#define MAX 64
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t moved = PTHREAD_COND_INITIALIZER;
static StubSeen seen;
static int32_t answer = 1, hang, half, refuse_create, refuse_size;
static int alive[MAX], busy[MAX], reset_due[MAX];

/* alive[] index of a handle, or 0. mu held. */
static intptr_t Find(void* h) {
  const intptr_t i = (intptr_t)h;
  if (i > 0 && i < MAX && alive[i]) return i;
  seen.stale++;
  return 0;
}

EXPORT uint32_t hollow_blur_abi_version(void) { return STUB_ABI; }

EXPORT void* hollow_blur_create(uint32_t abi) {
  pthread_mutex_lock(&mu);
  intptr_t id = 0;
  /* Another version gives a filter to anybody: the glue has to refuse it. */
  if ((abi == STUB_ABI || STUB_ABI != 1) && !refuse_create &&
      seen.created + 1 < MAX) {
    id = ++seen.created;
    alive[id] = 1;
  }
  pthread_mutex_unlock(&mu);
  return (void*)id;
}

EXPORT int32_t hollow_blur_output_size(void* h, int32_t w, int32_t hh,
                                       int32_t* ow, int32_t* oh) {
  pthread_mutex_lock(&mu);
  const int32_t rc = Find(h) && !refuse_size ? 1 : -1;
  if (rc == 1) {
    *ow = half ? w / 2 : w;
    *oh = half ? hh / 2 : hh;
  }
  pthread_mutex_unlock(&mu);
  return rc;
}

static int Fits(uint64_t len, int32_t stride, int32_t w, int32_t h) {
  return stride >= w && len == (uint64_t)stride * (h - 1) + w;
}

EXPORT int32_t hollow_blur_process(void* h, const Input* in,
                                   const Output* out) {
  pthread_mutex_lock(&mu);
  const intptr_t id = Find(h);
  if (!id) {
    pthread_mutex_unlock(&mu);
    return -1;
  }
  const int32_t w = in->width, hh = in->height, cw = (w + 1) / 2,
                ch = (hh + 1) / 2;
  if (in->size != sizeof(Input) || out->size != sizeof(Output) ||
      in->format != 1 || in->full_range != 0 || in->reserved != 0 ||
      !Fits(in->len_y, in->stride_y, w, hh) ||
      !Fits(in->len_u, in->stride_u, cw, ch) ||
      !Fits(in->len_v, in->stride_v, cw, ch) ||
      out->width != (half ? w / 2 : w) || out->height != (half ? hh / 2 : hh) ||
      !Fits(out->len_y, out->stride_y, out->width, out->height) || busy[id]) {
    seen.bad++;
  }
  seen.processed++;
  seen.rotation = in->rotation;
  seen.fresh = reset_due[id];
  reset_due[id] = 0;
  busy[id] = 1;
  seen.inside++;
  pthread_cond_broadcast(&moved);
  while (hang) pthread_cond_wait(&moved, &mu);
  const int32_t rc = answer;
  pthread_mutex_unlock(&mu);

  /* The picture's memory must live until this returns, freed or not. */
  volatile uint8_t last = in->y[in->len_y - 1];
  (void)last;
  memset(out->y, rc == 1 ? 7 : 9, out->len_y);
  memset(out->u, 128, out->len_u);
  memset(out->v, 128, out->len_v);

  pthread_mutex_lock(&mu);
  busy[id] = 0;
  seen.inside--;
  pthread_mutex_unlock(&mu);
  return rc;
}

#ifndef STUB_NO_RESET
EXPORT void hollow_blur_reset(void* h) {
  pthread_mutex_lock(&mu);
  const intptr_t id = Find(h);
  if (id) {
    seen.resets++;
    reset_due[id] = 1;
  }
  pthread_mutex_unlock(&mu);
}
#endif

EXPORT int32_t hollow_blur_stats(void* h, Stats* out) {
  pthread_mutex_lock(&mu);
  const int ok = Find(h) != 0 && out->size == sizeof(Stats);
  pthread_mutex_unlock(&mu);
  if (!ok) return 1;
  out->level = 2;
  out->trouble = 1;
  out->wants_30 = 1;
  out->ms_avg = 4.5f;
  return 0;
}

EXPORT void hollow_blur_free(void* h) {
  pthread_mutex_lock(&mu);
  const intptr_t id = Find(h);
  if (id) {
    alive[id] = 0;
    seen.freed++;
    if (busy[id]) seen.freed_busy++;
  }
  pthread_mutex_unlock(&mu);
}

EXPORT void stub_set(const char* what, int32_t value) {
  pthread_mutex_lock(&mu);
  if (!strcmp(what, "answer")) answer = value;
  if (!strcmp(what, "hang")) hang = value;
  if (!strcmp(what, "half")) half = value;
  if (!strcmp(what, "refuse_create")) refuse_create = value;
  if (!strcmp(what, "refuse_size")) refuse_size = value;
  pthread_cond_broadcast(&moved);
  pthread_mutex_unlock(&mu);
}

EXPORT void stub_seen(StubSeen* now) {
  pthread_mutex_lock(&mu);
  *now = seen;
  pthread_mutex_unlock(&mu);
}
