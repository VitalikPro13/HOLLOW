//
//  HollowBroadcastGaps.h
//
//  Hollow fork: inter-frame gaps over one stats window as "p50/p90/max"
//  milliseconds (steady 30 fps reads 33/33/33; a stutter shows in p90 and
//  max), the app-side twin of the extension's GapStats. Plain C, header-only
//  like HollowBroadcastFrameParser.h; tested in broadcast_frame_parser_test.c.
//

#ifndef HOLLOW_BROADCAST_GAPS_H
#define HOLLOW_BROADCAST_GAPS_H

#include <stdio.h>
#include <stdlib.h>

#define HG_CAPACITY 512

typedef struct {
  double gaps[HG_CAPACITY];
  int count;
  double last;
  int has_last;
} HollowGaps;

/// A frame at [ms]; the first only starts the series, a time going back
/// restarts it.
static inline void hg_note(HollowGaps* g, double ms) {
  if (g->has_last && ms >= g->last && g->count < HG_CAPACITY) {
    g->gaps[g->count++] = ms - g->last;
  }
  g->last = ms;
  g->has_last = 1;
}

static inline int hg_compare(const void* a, const void* b) {
  double x = *(const double*)a, y = *(const double*)b;
  return x < y ? -1 : (x > y ? 1 : 0);
}

static inline long hg_round(double v) { return (long)(v + 0.5); }

/// Writes the window's "p50/p90/max" (or "-") into [out] and starts a new
/// window; the series continues.
static inline void hg_take(HollowGaps* g, char* out, size_t cap) {
  if (g->count == 0) {
    snprintf(out, cap, "-");
    return;
  }
  qsort(g->gaps, (size_t)g->count, sizeof(double), hg_compare);
  int n = g->count;
  long p50 = hg_round(g->gaps[(int)((n - 1) * 0.5 + 0.5)]);
  long p90 = hg_round(g->gaps[(int)((n - 1) * 0.9 + 0.5)]);
  snprintf(out, cap, "%ld/%ld/%ld", p50, p90, hg_round(g->gaps[n - 1]));
  g->count = 0;
}

#endif
