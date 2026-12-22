// The iPhone broadcast video socket parser (HollowBroadcastFrameParser.h):
// frames back to back in one read, byte-at-a-time delivery, junk and broken
// headers skipped, bounds refused. Mode broadcast-parser-darwin of
// packages/flutter_webrtc/linux/test/run_native_tests.sh (ASan + UBSan).
#include <stdio.h>
#include "HollowBroadcastFrameParser.h"
#include "HollowBroadcastGaps.h"

static int failures = 0;
#define CHECK(c, what)                                   \
  do {                                                   \
    if (c) printf("ok   %s\n", what);                    \
    else { printf("FAIL %s\n", what); failures++; }      \
  } while (0)

static size_t frame(char* out, int w, int h, int o, const char* body, const char* stats) {
  int n = snprintf(out, 512, "HTTP/1.1 200 OK\r\nContent-Length: %zu\r\nBuffer-Width: %d\r\n"
                       "Buffer-Height: %d\r\nBuffer-Orientation: %d\r\n%s%s%s\r\n",
                  strlen(body), w, h, o, stats ? "Hollow-Stats: " : "", stats ? stats : "",
                  stats ? "\r\n" : "");
  memcpy(out + n, body, strlen(body));
  return (size_t)n + strlen(body);
}

int main(void) {
  char a[512], b[512], c[512];
  size_t al = frame(a, 590, 1280, 0, "JPEGBODY-A", NULL);
  size_t bl = frame(b, 1280, 590, 6, "B", "rk=30.0 sent=29.8");
  size_t cl = frame(c, 2, 2, 8, "CCCCCCCCCCCCCCCCCCCC", NULL);

  // Two frames back to back in ONE read: the stock CFHTTPMessage reader
  // wedged here for good.
  {
    HollowFrameParser p;
    hfp_init(&p);
    uint8_t both[1024];
    memcpy(both, a, al);
    memcpy(both + al, b, bl);
    hfp_append(&p, both, al + bl);
    HollowFrame f;
    CHECK(hfp_next(&p, &f) == 1, "first of two frames in one read");
    CHECK(f.width == 590 && f.height == 1280 && f.orientation == 0, "first frame headers");
    CHECK(f.body_len == 10 && memcmp(f.body, "JPEGBODY-A", 10) == 0, "first frame body");
    CHECK(f.stats[0] == 0, "no stats header = empty");
    hfp_consume(&p);
    CHECK(hfp_next(&p, &f) == 1, "second frame survives the first");
    CHECK(f.width == 1280 && f.height == 590 && f.orientation == 6, "second frame headers");
    CHECK(f.body_len == 1 && f.body[0] == 'B', "second frame body");
    CHECK(strcmp(f.stats, "rk=30.0 sent=29.8") == 0, "stats header read");
    hfp_consume(&p);
    CHECK(hfp_next(&p, &f) == 0 && p.len == 0, "nothing left");
    hfp_free(&p);
  }

  // Byte-at-a-time delivery of three frames.
  {
    HollowFrameParser p;
    hfp_init(&p);
    uint8_t all[2048];
    size_t n = 0;
    memcpy(all + n, a, al); n += al;
    memcpy(all + n, b, bl); n += bl;
    memcpy(all + n, c, cl); n += cl;
    int got = 0;
    HollowFrame f;
    for (size_t i = 0; i < n; i++) {
      hfp_append(&p, all + i, 1);
      while (hfp_next(&p, &f) == 1) {
        got++;
        hfp_consume(&p);
      }
    }
    CHECK(got == 3, "three frames byte by byte");
    CHECK(p.resyncs == 0, "no resync on clean input");
    hfp_free(&p);
  }

  // Garbage before a frame and a broken header are skipped, never a wedge.
  {
    HollowFrameParser p;
    hfp_init(&p);
    const char* junk = "xx garbage HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n";
    hfp_append(&p, (const uint8_t*)junk, strlen(junk));
    hfp_append(&p, (const uint8_t*)a, al);
    HollowFrame f;
    CHECK(hfp_next(&p, &f) == 1 && f.width == 590, "frame after junk and a bad header");
    CHECK(p.resyncs >= 2, "junk counted");
    hfp_free(&p);
  }

  // Bounds: oversized sides, zero length and huge length are refused.
  {
    const char* bad[] = {
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nBuffer-Width: 9000\r\nBuffer-Height: 2\r\n\r\nX",
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nBuffer-Width: 2\r\nBuffer-Height: 2\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\nBuffer-Width: 2\r\nBuffer-Height: 2\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nBuffer-Height: 2\r\n\r\nX",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nBuffer-Width: 2\r\n\r\nX",
        "HTTP/1.1 404 No\r\nContent-Length: 1\r\nBuffer-Width: 2\r\nBuffer-Height: 2\r\n\r\nX",
    };
    for (size_t i = 0; i < sizeof(bad) / sizeof(bad[0]); i++) {
      HollowFrameParser p;
      hfp_init(&p);
      hfp_append(&p, (const uint8_t*)bad[i], strlen(bad[i]));
      HollowFrame f;
      char what[64];
      snprintf(what, sizeof what, "bad header %zu refused", i);
      CHECK(hfp_next(&p, &f) == 0 && p.resyncs >= 1, what);
      hfp_free(&p);
    }
  }

  // A header that never ends is dropped once it passes the bound.
  {
    HollowFrameParser p;
    hfp_init(&p);
    hfp_append(&p, (const uint8_t*)"HTTP/1.1 200 OK\r\n", 17);
    uint8_t filler[HFP_MAX_HEADER];
    memset(filler, 'a', sizeof filler);
    hfp_append(&p, filler, sizeof filler);
    HollowFrame f;
    CHECK(hfp_next(&p, &f) == 0 && p.len < HFP_MAX_HEADER, "endless header dropped");
    hfp_append(&p, (const uint8_t*)a, al);
    CHECK(hfp_next(&p, &f) == 1, "and the next frame still parses");
    hfp_free(&p);
  }

  // A partial frame waits for its body.
  {
    HollowFrameParser p;
    hfp_init(&p);
    hfp_append(&p, (const uint8_t*)a, al - 3);
    HollowFrame f;
    CHECK(hfp_next(&p, &f) == 0, "partial body waits");
    hfp_append(&p, (const uint8_t*)a + al - 3, 3);
    CHECK(hfp_next(&p, &f) == 1, "completed body parses");
    CHECK(f.capture_us == -1, "no capture header = -1");
    hfp_free(&p);
  }

  // Capture time: a host-clock value past 10 digits reads whole; a broken
  // one is ignored without dropping the frame; a long stats line survives.
  {
    char long_stats[400];
    memset(long_stats, 'x', sizeof(long_stats) - 1);
    long_stats[sizeof(long_stats) - 1] = 0;
    const char* heads[] = {"Hollow-Capture-Us: 123456789012345\r\n", "Hollow-Capture-Us: 12a\r\n",
                           "Hollow-Capture-Us: 1234567890123456789\r\n",
                           "Hollow-Capture-Us: 9223372036854775\r\n",
                           "Hollow-Capture-Us: 9223372036854776\r\n"};
    const long long want[] = {123456789012345LL, -1, -1, 9223372036854775LL, -1};
    const char* what[] = {"capture time read whole", "malformed capture time = -1",
                          "19 digits refused (= -1)", "INT64_MAX / 1000 accepted",
                          "one past INT64_MAX / 1000 refused (the reader's * 1000 would overflow)"};
    for (int i = 0; i < 5; i++) {
      char m[1024];
      int n = snprintf(m, sizeof(m),
                       "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nBuffer-Width: 2\r\n"
                       "Buffer-Height: 2\r\n%sHollow-Stats: %s\r\n\r\nZ",
                       heads[i], long_stats);
      HollowFrameParser p;
      hfp_init(&p);
      hfp_append(&p, (const uint8_t*)m, (size_t)n);
      HollowFrame f;
      CHECK(hfp_next(&p, &f) == 1, "a frame with a capture header parses");
      CHECK(f.capture_us == want[i], what[i]);
      if (f.capture_us >= 0) {
        int64_t ns = (int64_t)f.capture_us * 1000;  // the reader's conversion, under UBSan
        CHECK(ns / 1000 == f.capture_us, "nanoseconds fit int64");
      }
      CHECK(strlen(f.stats) == sizeof(long_stats) - 1, "a 399-byte stats line is kept whole");
      hfp_free(&p);
    }
  }

  // Gaps (HollowBroadcastGaps.h): the app's twin of the extension's GapStats.
  {
    HollowGaps g = {0};
    char out[64];
    hg_take(&g, out, sizeof(out));
    CHECK(strcmp(out, "-") == 0, "gaps: none = -");
    for (int i = 0; i < 31; i++) hg_note(&g, i * 1000.0 / 30.0);
    hg_take(&g, out, sizeof(out));
    CHECK(strcmp(out, "33/33/33") == 0, "gaps: steady 30 fps");
    hg_note(&g, 31 * 1000.0 / 30.0);
    hg_take(&g, out, sizeof(out));
    CHECK(strcmp(out, "33/33/33") == 0, "gaps: the series continues across windows");
    hg_note(&g, 31 * 1000.0 / 30.0 + 100.0);
    hg_take(&g, out, sizeof(out));
    CHECK(strcmp(out, "100/100/100") == 0, "gaps: a new window holds only its own gaps");
    HollowGaps q = {0};
    const double at[] = {0, 10, 30, 60, 100};
    for (int i = 0; i < 5; i++) hg_note(&q, at[i]);
    hg_take(&q, out, sizeof(out));
    CHECK(strcmp(out, "30/40/40") == 0, "gaps: percentiles round to the nearest rank");
    HollowGaps s = {0};
    double t = 0;
    for (int i = 0; i < 20; i++) {
      hg_note(&s, t);
      t += (i == 10) ? 100.0 : 1000.0 / 30.0;
    }
    hg_take(&s, out, sizeof(out));
    CHECK(strcmp(out, "33/33/100") == 0, "gaps: one 100 ms stutter shows as the max");
    HollowGaps full = {0};
    for (int i = 0; i < HG_CAPACITY + 50; i++) hg_note(&full, i * 10.0);
    CHECK(full.count == HG_CAPACITY, "gaps: bounded per window");
  }

  printf(failures ? "%d FAILED\n" : "ALL PASS\n", failures);
  return failures ? 1 : 0;
}
