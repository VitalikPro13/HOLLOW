/* What blur_abi_stub.c lets a test read back and steer. */
#ifndef BLUR_ABI_STUB_H_
#define BLUR_ABI_STUB_H_

#include <stdint.h>

typedef struct {
  int32_t created, freed, processed, resets;
  int32_t stale;      /* calls with a handle that is not alive */
  int32_t bad;        /* pictures that break the ABI's own rules */
  int32_t freed_busy; /* a free while its picture was inside */
  int32_t inside;     /* pictures inside process now */
  int32_t rotation;   /* of the last picture */
  int32_t fresh;      /* the last picture was the first after a reset */
} StubSeen;

typedef void (*StubSetFn)(const char* what, int32_t value);
typedef void (*StubSeenFn)(StubSeen* now);

#endif /* BLUR_ABI_STUB_H_ */
