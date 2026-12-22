// G4 voice gate helper (Windows, never shipped): plays the reference clip into one render
// endpoint (the virtual cable a's mic hears) while recording another endpoint's loopback (what
// b plays), so both start from one clock.
//   gate_audio take <play endpoint> <clip.wav> <record endpoint> <seconds> <out.wav>
//   gate_audio play <endpoint> <clip.wav>
//   gate_audio loop <endpoint> <seconds> <out.wav>
// Endpoints match by a substring of the friendly name. Build: build_gate_audio.ps1.
#include <windows.h>
#include <initguid.h>
#include <audioclient.h>
#include <mmdeviceapi.h>
#include <functiondiscoverykeys_devpkey.h>

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

#pragma comment(lib, "ole32.lib")

static void Die(const char* what, HRESULT hr) {
  std::fprintf(stderr, "FAIL %s hr=0x%08lx\n", what, static_cast<unsigned long>(hr));
  std::exit(1);
}
#define CK(x) do { HRESULT hr_ = (x); if (FAILED(hr_)) Die(#x, hr_); } while (0)

static IMMDevice* FindRender(const wchar_t* sub) {
  IMMDeviceEnumerator* en = nullptr;
  CK(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                      __uuidof(IMMDeviceEnumerator), (void**)&en));
  IMMDeviceCollection* col = nullptr;
  CK(en->EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &col));
  UINT n = 0;
  col->GetCount(&n);
  for (UINT i = 0; i < n; ++i) {
    IMMDevice* d = nullptr;
    col->Item(i, &d);
    IPropertyStore* ps = nullptr;
    d->OpenPropertyStore(STGM_READ, &ps);
    PROPVARIANT v;
    PropVariantInit(&v);
    ps->GetValue(PKEY_Device_FriendlyName, &v);
    const bool hit = v.pwszVal && wcsstr(v.pwszVal, sub);
    if (hit) std::wprintf(L"endpoint: %ls\n", v.pwszVal);
    PropVariantClear(&v);
    ps->Release();
    if (hit) return d;
    d->Release();
  }
  std::wprintf(L"FAIL no render endpoint like %ls\n", sub);
  std::exit(1);
}

struct Wav {
  int rate = 0, channels = 0;
  std::vector<float> data;  // interleaved
};

static Wav ReadWav(const char* path) {
  FILE* f = std::fopen(path, "rb");
  if (!f) { std::printf("FAIL open %s\n", path); std::exit(1); }
  std::vector<unsigned char> b;
  unsigned char buf[65536];
  size_t got;
  while ((got = std::fread(buf, 1, sizeof buf, f)) > 0) b.insert(b.end(), buf, buf + got);
  std::fclose(f);
  Wav w;
  int fmt = 0, bits = 0;
  for (size_t p = 12; p + 8 <= b.size();) {
    uint32_t len;
    std::memcpy(&len, &b[p + 4], 4);
    if (!std::memcmp(&b[p], "fmt ", 4)) {
      uint16_t f16; uint32_t r;
      std::memcpy(&f16, &b[p + 8], 2); fmt = f16;
      std::memcpy(&f16, &b[p + 10], 2); w.channels = f16;
      std::memcpy(&r, &b[p + 12], 4); w.rate = (int)r;
      std::memcpy(&f16, &b[p + 22], 2); bits = f16;
      if (fmt == 0xFFFE) { std::memcpy(&f16, &b[p + 32], 2); fmt = f16; }
    } else if (!std::memcmp(&b[p], "data", 4)) {
      const unsigned char* d = &b[p + 8];
      const size_t bytes = std::min<size_t>(len, b.size() - p - 8);
      if (fmt == 3 && bits == 32) {
        w.data.resize(bytes / 4);
        std::memcpy(w.data.data(), d, w.data.size() * 4);
      } else if (fmt == 1 && bits == 16) {
        for (size_t i = 0; i + 1 < bytes; i += 2) {
          int16_t s; std::memcpy(&s, d + i, 2); w.data.push_back(s / 32768.0f);
        }
      } else {
        std::printf("FAIL wav format %d/%d\n", fmt, bits);
        std::exit(1);
      }
    }
    p += 8 + len + (len & 1);
  }
  if (!w.channels || w.data.empty()) { std::printf("FAIL empty wav %s\n", path); std::exit(1); }
  return w;
}

static void WriteWav(const char* path, const std::vector<float>& d, int rate, int ch) {
  FILE* f = std::fopen(path, "wb");
  if (!f) { std::printf("FAIL write %s\n", path); std::exit(1); }
  const uint32_t bytes = (uint32_t)(d.size() * 4);
  const uint32_t riff = 36 + bytes;
  std::fwrite("RIFF", 1, 4, f); std::fwrite(&riff, 4, 1, f); std::fwrite("WAVEfmt ", 1, 8, f);
  const uint32_t fl = 16; const uint16_t fmt = 3, c = (uint16_t)ch, bits = 32, align = (uint16_t)(4 * ch);
  const uint32_t r = rate, abps = rate * 4 * ch;
  std::fwrite(&fl, 4, 1, f); std::fwrite(&fmt, 2, 1, f); std::fwrite(&c, 2, 1, f);
  std::fwrite(&r, 4, 1, f); std::fwrite(&abps, 4, 1, f); std::fwrite(&align, 2, 1, f);
  std::fwrite(&bits, 2, 1, f); std::fwrite("data", 1, 4, f); std::fwrite(&bytes, 4, 1, f);
  std::fwrite(d.data(), 4, d.size(), f);
  std::fclose(f);
}

static int Play(const wchar_t* sub, const char* path) {
  Wav w = ReadWav(path);
  IMMDevice* dev = FindRender(sub);
  IAudioClient* ac = nullptr;
  CK(dev->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void**)&ac));
  WAVEFORMATEX wf{};
  wf.wFormatTag = WAVE_FORMAT_IEEE_FLOAT;
  wf.nChannels = (WORD)w.channels;
  wf.nSamplesPerSec = w.rate;
  wf.wBitsPerSample = 32;
  wf.nBlockAlign = (WORD)(4 * w.channels);
  wf.nAvgBytesPerSec = w.rate * wf.nBlockAlign;
  CK(ac->Initialize(AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    2000000, 0, &wf, nullptr));
  UINT32 frames = 0;
  ac->GetBufferSize(&frames);
  IAudioRenderClient* rc = nullptr;
  CK(ac->GetService(__uuidof(IAudioRenderClient), (void**)&rc));
  const size_t total = w.data.size() / w.channels;
  size_t pos = 0;
  CK(ac->Start());
  while (true) {
    UINT32 pad = 0;
    ac->GetCurrentPadding(&pad);
    if (pos >= total && pad == 0) break;
    const UINT32 room = frames - pad;
    if (room && pos < total) {
      const UINT32 n = (UINT32)std::min<size_t>(room, total - pos);
      BYTE* out = nullptr;
      CK(rc->GetBuffer(n, &out));
      std::memcpy(out, &w.data[pos * w.channels], n * wf.nBlockAlign);
      CK(rc->ReleaseBuffer(n, 0));
      pos += n;
    }
    Sleep(10);
  }
  ac->Stop();
  std::printf("played %zu frames at %d Hz, %d ch\n", total, w.rate, w.channels);
  return 0;
}

// Records the endpoint's loopback for `seconds`; silence (no packets) is padded by the clock so
// the file keeps real time. `started` is set once capture runs.
static int Loop(const wchar_t* sub, double seconds, const char* path, std::atomic<bool>* started) {
  IMMDevice* dev = FindRender(sub);
  IAudioClient* ac = nullptr;
  CK(dev->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void**)&ac));
  WAVEFORMATEX* mix = nullptr;
  CK(ac->GetMixFormat(&mix));
  bool is_float = mix->wFormatTag == WAVE_FORMAT_IEEE_FLOAT;
  if (mix->wFormatTag == WAVE_FORMAT_EXTENSIBLE) {
    is_float = ((WAVEFORMATEXTENSIBLE*)mix)->SubFormat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
  }
  if (!is_float || mix->wBitsPerSample != 32) { std::printf("FAIL mix format not float32\n"); std::exit(1); }
  const int ch = mix->nChannels, rate = mix->nSamplesPerSec;
  CK(ac->Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2000000, 0, mix, nullptr));
  IAudioCaptureClient* cc = nullptr;
  CK(ac->GetService(__uuidof(IAudioCaptureClient), (void**)&cc));
  std::vector<float> rec;
  const size_t want = (size_t)(seconds * rate);
  CK(ac->Start());
  const ULONGLONG t0 = GetTickCount64();
  if (started) started->store(true);
  std::printf("recording %d Hz %d ch for %.1f s\n", rate, ch, seconds);
  size_t frames_seen = 0;
  while (frames_seen < want) {
    UINT32 n = 0;
    cc->GetNextPacketSize(&n);
    while (n) {
      BYTE* d = nullptr; UINT32 got = 0; DWORD flags = 0;
      CK(cc->GetBuffer(&d, &got, &flags, nullptr, nullptr));
      if (flags & AUDCLNT_BUFFERFLAGS_SILENT) rec.insert(rec.end(), (size_t)got * ch, 0.0f);
      else rec.insert(rec.end(), (float*)d, (float*)d + (size_t)got * ch);
      frames_seen += got;
      cc->ReleaseBuffer(got);
      cc->GetNextPacketSize(&n);
    }
    const size_t by_clock = (size_t)((GetTickCount64() - t0) / 1000.0 * rate);
    if (by_clock > frames_seen + rate / 10) {  // >100 ms with no packet
      const size_t gap = by_clock - frames_seen;
      rec.insert(rec.end(), gap * ch, 0.0f);
      frames_seen += gap;
    }
    Sleep(5);
  }
  ac->Stop();
  WriteWav(path, rec, rate, ch);
  std::printf("wrote %s: %zu frames\n", path, rec.size() / ch);
  return 0;
}

int wmain(int argc, wchar_t** argv) {
  CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  auto narrow = [](const wchar_t* s) {
    std::string o; for (; *s; ++s) o.push_back((char)*s); return o;
  };
  if (argc >= 7 && !wcscmp(argv[1], L"take")) {
    const std::wstring rec_ep = argv[4];
    const double secs = _wtof(argv[5]);
    const std::string out = narrow(argv[6]);
    std::atomic<bool> started{false};
    int rc_rec = 1;
    std::thread rec([&] {
      CoInitializeEx(nullptr, COINIT_MULTITHREADED);
      rc_rec = Loop(rec_ep.c_str(), secs, out.c_str(), &started);
    });
    while (!started.load()) Sleep(1);
    Sleep(200);  // the recording leads the clip by a fixed margin
    const int rc_play = Play(argv[2], narrow(argv[3]).c_str());
    rec.join();
    return rc_play ? rc_play : rc_rec;
  }
  if (argc >= 4 && !wcscmp(argv[1], L"play")) return Play(argv[2], narrow(argv[3]).c_str());
  if (argc >= 5 && !wcscmp(argv[1], L"loop")) return Loop(argv[2], _wtof(argv[3]), narrow(argv[4]).c_str(), nullptr);
  std::printf("usage: take <play ep> <wav> <rec ep> <s> <out.wav> | play <ep> <wav> | loop <ep> <s> <out.wav>\n");
  return 2;
}
