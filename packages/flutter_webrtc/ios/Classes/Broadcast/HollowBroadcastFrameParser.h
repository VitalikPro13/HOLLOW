//
//  HollowBroadcastFrameParser.h
//
//  Hollow fork: the parser for the broadcast extension's video socket, in plain
//  C so it builds and runs in a Mac clang test (ios/test/
//  broadcast_frame_parser_test.c, run_native_tests.sh broadcast-parser-darwin). Header-only on purpose: the frame reader is its
//  one includer, and a new pod source file would need a pod install.
//
//  Wire format (unchanged from the stock extension): a serialized HTTP/1.1
//  200 response per frame, Content-Length + Buffer-Width/Height/Orientation
//  headers, JPEG body; Hollow adds optional Hollow-Stats and Hollow-Capture-Us
//  (the capture time on the host clock, microseconds) headers.
//
//  The stock reader parsed through CFHTTPMessage, which wedges for good once
//  one read carries bytes of the next message (its first read was 10 KB, so a
//  small JPEG followed by the next frame in the socket buffer froze the share).
//  This parser keeps any bytes past a frame for the next one, and on a broken
//  header skips to the next "HTTP/1.1 " instead of stopping.
//

#ifndef HOLLOW_BROADCAST_FRAME_PARSER_H
#define HOLLOW_BROADCAST_FRAME_PARSER_H

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define HFP_MAX_HEADER 16384
#define HFP_MAX_BODY (32u * 1024u * 1024u)
#define HFP_MAX_SIDE 8192
#define HFP_STATS_LEN 512
#define HFP_MAX_CAPTURE_US 9223372036854775LL  // INT64_MAX / 1000

typedef struct {
  uint8_t* buf;
  size_t len;
  size_t cap;
  size_t frame_len;  // header + body of the frame hfp_next returned, 0 if none
  unsigned long resyncs;
} HollowFrameParser;

typedef struct {
  const uint8_t* body;  // valid until hfp_consume or the next hfp_append
  size_t body_len;
  int width;
  int height;
  int orientation;
  char stats[HFP_STATS_LEN];  // Hollow-Stats value, "" when absent
  long long capture_us;       // Hollow-Capture-Us, -1 when absent or malformed
} HollowFrame;

static inline void hfp_init(HollowFrameParser* p) {
  memset(p, 0, sizeof(*p));
}

static inline void hfp_free(HollowFrameParser* p) {
  free(p->buf);
  memset(p, 0, sizeof(*p));
}

/// 0 on success, -1 when the bytes would pass the parser's bound (the caller
/// resets the parser; frames never get that large).
static inline int hfp_append(HollowFrameParser* p, const uint8_t* bytes, size_t n) {
  if (n == 0) return 0;
  if (p->len + n > HFP_MAX_HEADER + HFP_MAX_BODY) return -1;
  if (p->len + n > p->cap) {
    size_t cap = p->cap ? p->cap : 65536;
    while (cap < p->len + n) cap *= 2;
    uint8_t* grown = (uint8_t*)realloc(p->buf, cap);
    if (!grown) return -1;
    p->buf = grown;
    p->cap = cap;
  }
  memcpy(p->buf + p->len, bytes, n);
  p->len += n;
  return 0;
}

static inline void hfp_drop_front(HollowFrameParser* p, size_t n) {
  if (n >= p->len) {
    p->len = 0;
    return;
  }
  memmove(p->buf, p->buf + n, p->len - n);
  p->len -= n;
}

/// Drops bytes up to the next "HTTP/1.1 " after the first byte (or keeps only
/// a tail that could still begin one).
static inline void hfp_resync(HollowFrameParser* p) {
  static const char kStart[] = "HTTP/1.1 ";
  const size_t k = sizeof(kStart) - 1;
  p->resyncs++;
  for (size_t i = 1; i + k <= p->len; i++) {
    if (memcmp(p->buf + i, kStart, k) == 0) {
      hfp_drop_front(p, i);
      return;
    }
  }
  hfp_drop_front(p, p->len > k ? p->len - k + 1 : 1);
}

static inline int hfp_name_is(const uint8_t* line, size_t name_len, const char* want) {
  size_t wl = strlen(want);
  if (name_len != wl) return 0;
  for (size_t i = 0; i < wl; i++) {
    uint8_t a = line[i], b = (uint8_t)want[i];
    if (a >= 'A' && a <= 'Z') a = (uint8_t)(a - 'A' + 'a');
    if (b >= 'A' && b <= 'Z') b = (uint8_t)(b - 'A' + 'a');
    if (a != b) return 0;
  }
  return 1;
}

/// Strict decimal of at most [digits] digits in [lo, hi]; -1 when it is
/// anything else.
static inline long long hfp_number_n(const uint8_t* v, size_t n, size_t digits, long long lo,
                                     long long hi) {
  if (n == 0 || n > digits) return -1;
  long long x = 0;
  for (size_t i = 0; i < n; i++) {
    if (v[i] < '0' || v[i] > '9') return -1;
    x = x * 10 + (v[i] - '0');
  }
  return (x < lo || x > hi) ? -1 : x;
}

static inline long long hfp_number(const uint8_t* v, size_t n, long long lo, long long hi) {
  return hfp_number_n(v, n, 10, lo, hi);
}

/// 1 = a whole frame is in [out]; 0 = more bytes needed. A malformed header
/// is skipped (counted in resyncs) and parsing goes on.
static inline int hfp_next(HollowFrameParser* p, HollowFrame* out) {
  p->frame_len = 0;
  for (;;) {
    if (p->len < 4) return 0;
    if (memcmp(p->buf, "HTTP/1.1 ", p->len < 9 ? p->len : 9) != 0) {
      hfp_resync(p);
      continue;
    }
    size_t limit = p->len < HFP_MAX_HEADER ? p->len : HFP_MAX_HEADER;
    size_t header_end = 0;
    for (size_t i = 0; i + 4 <= limit; i++) {
      if (p->buf[i] == '\r' && p->buf[i + 1] == '\n' && p->buf[i + 2] == '\r' &&
          p->buf[i + 3] == '\n') {
        header_end = i + 4;
        break;
      }
    }
    if (header_end == 0) {
      if (p->len >= HFP_MAX_HEADER) {
        hfp_resync(p);
        continue;
      }
      return 0;
    }
    if (p->len < 12 || memcmp(p->buf, "HTTP/1.1 200", 12) != 0) {
      hfp_resync(p);
      continue;
    }

    long long content_length = -1, width = -1, height = -1, orientation = 0;
    memset(out, 0, sizeof(*out));
    out->capture_us = -1;
    size_t pos = 0;
    while (pos < header_end - 2 && p->buf[pos] != '\n') pos++;
    pos++;  // past the status line
    while (pos + 2 <= header_end - 2) {
      size_t eol = pos;
      while (eol + 1 < header_end && !(p->buf[eol] == '\r' && p->buf[eol + 1] == '\n')) eol++;
      const uint8_t* line = p->buf + pos;
      size_t line_len = eol - pos;
      size_t colon = 0;
      while (colon < line_len && line[colon] != ':') colon++;
      if (colon < line_len) {
        size_t vs = colon + 1;
        while (vs < line_len && line[vs] == ' ') vs++;
        const uint8_t* v = line + vs;
        size_t vn = line_len - vs;
        if (hfp_name_is(line, colon, "Content-Length")) {
          content_length = hfp_number(v, vn, 1, HFP_MAX_BODY);
        } else if (hfp_name_is(line, colon, "Buffer-Width")) {
          width = hfp_number(v, vn, 1, HFP_MAX_SIDE);
        } else if (hfp_name_is(line, colon, "Buffer-Height")) {
          height = hfp_number(v, vn, 1, HFP_MAX_SIDE);
        } else if (hfp_name_is(line, colon, "Buffer-Orientation")) {
          orientation = hfp_number(v, vn, 0, 8);
        } else if (hfp_name_is(line, colon, "Hollow-Capture-Us")) {
          // At most INT64_MAX / 1000: the reader turns it into nanoseconds.
          out->capture_us = hfp_number_n(v, vn, 18, 0, HFP_MAX_CAPTURE_US);
        } else if (hfp_name_is(line, colon, "Hollow-Stats")) {
          size_t c = vn < HFP_STATS_LEN - 1 ? vn : HFP_STATS_LEN - 1;
          for (size_t i = 0; i < c; i++) {
            uint8_t ch = v[i];
            out->stats[i] = (ch >= 0x20 && ch < 0x7f) ? (char)ch : '?';
          }
          out->stats[c] = 0;
        }
      }
      pos = eol + 2;
    }
    if (content_length < 0 || width < 0 || height < 0 || orientation < 0) {
      hfp_resync(p);
      continue;
    }
    size_t total = header_end + (size_t)content_length;
    if (p->len < total) return 0;
    out->body = p->buf + header_end;
    out->body_len = (size_t)content_length;
    out->width = (int)width;
    out->height = (int)height;
    out->orientation = (int)orientation;
    p->frame_len = total;
    return 1;
  }
}

/// Drops the frame hfp_next returned.
static inline void hfp_consume(HollowFrameParser* p) {
  hfp_drop_front(p, p->frame_len);
  p->frame_len = 0;
}

#endif
