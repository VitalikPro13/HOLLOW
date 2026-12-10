#ifndef NOMINMAX
#define NOMINMAX
#endif

#include "win_screen_recorder.h"

#include <audioclient.h>
#include <avrt.h>
#include <d3d11_1.h>
#include <mmdeviceapi.h>
#include <mmreg.h>
#include <ksmedia.h>
#include <mferror.h>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.Metadata.h>

#include <algorithm>
#include <chrono>
#include <cstring>
#include <iostream>

// Older SDK headers may lack these (Win8.1+ WASAPI auto-conversion flags).
#ifndef AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
#define AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM 0x80000000
#endif
#ifndef AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
#define AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY 0x08000000
#endif

#pragma comment(lib, "mfplat.lib")
#pragma comment(lib, "mfreadwrite.lib")
#pragma comment(lib, "mfuuid.lib")
#pragma comment(lib, "mf.lib")
#pragma comment(lib, "d3d11.lib")
#pragma comment(lib, "dxgi.lib")
#pragma comment(lib, "windowsapp.lib")
#pragma comment(lib, "Mmdevapi.lib")
#pragma comment(lib, "Avrt.lib")

namespace flutter_webrtc_plugin {
namespace {

constexpr UINT32 kFps = 30;
constexpr UINT32 kVideoBitrate = 8'000'000;
constexpr UINT32 kAudioBitrate = 160'000;
// One shared audio format for capture, mixing, and the AAC track. WASAPI's
// AUTOCONVERTPCM does the per-device rate/channel/float conversion — the old
// design wrote each device's NATIVE format into a track declared 48k/44.1k
// stereo, so a 44.1k or mono device produced pitched/soundless tracks.
constexpr UINT32 kMixSampleRate = 48000;
constexpr UINT32 kAudioChannels = 2;
constexpr REFERENCE_TIME kHns100PerSec = 10'000'000LL;
constexpr int kFrameDurationMs = 10;

template <class T>
void SafeRelease(T*& p) {
  if (p) { p->Release(); p = nullptr; }
}

std::wstring Widen(const std::string& s) {
  if (s.empty()) return std::wstring();
  int len = MultiByteToWideChar(CP_UTF8, 0, s.c_str(), -1, nullptr, 0);
  std::wstring w(len, L'\0');
  MultiByteToWideChar(CP_UTF8, 0, s.c_str(), -1, &w[0], len);
  if (!w.empty() && w.back() == L'\0') w.pop_back();
  return w;
}

INT64 QpcTo100ns(INT64 qpc, const LARGE_INTEGER& freq) {
  return static_cast<INT64>(
      static_cast<double>(qpc) / freq.QuadPart * 10'000'000.0);
}

bool IsGraphicsCaptureAvailable() {
  return winrt::Windows::Foundation::Metadata::ApiInformation::IsTypePresent(
      L"Windows.Graphics.Capture.GraphicsCaptureSession");
}

winrt::Windows::Graphics::DirectX::Direct3D11::IDirect3DDevice
WrapD3D11Device(ID3D11Device* d3d) {
  ComPtr<IDXGIDevice> dxgi;
  d3d->QueryInterface(IID_PPV_ARGS(&dxgi));
  winrt::com_ptr<::IInspectable> inspectable;
  CreateDirect3D11DeviceFromDXGIDevice(dxgi.Get(), inspectable.put());
  return inspectable.as<
      winrt::Windows::Graphics::DirectX::Direct3D11::IDirect3DDevice>();
}

ID3D11Texture2D* GetDXGITexture(
    winrt::Windows::Graphics::Capture::Direct3D11CaptureFrame const& frame,
    ID3D11Device* device) {
  auto surface = frame.Surface();
  auto interop = surface.as<
      Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
  ID3D11Texture2D* tex = nullptr;
  interop->GetInterface(IID_PPV_ARGS(&tex));
  return tex;
}

HRESULT CreateAudioMediaType(UINT32 sample_rate, UINT32 channels,
                             IMFMediaType** out) {
  ComPtr<IMFMediaType> mt;
  HRESULT hr = MFCreateMediaType(&mt);
  if (FAILED(hr)) return hr;
  mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Audio);
  mt->SetGUID(MF_MT_SUBTYPE, MFAudioFormat_AAC);
  mt->SetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
  mt->SetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate);
  mt->SetUINT32(MF_MT_AUDIO_NUM_CHANNELS, channels);
  mt->SetUINT32(MF_MT_AUDIO_AVG_BYTES_PER_SECOND, kAudioBitrate / 8);
  *out = mt.Detach();
  return S_OK;
}

HRESULT CreatePcmInputType(UINT32 sample_rate, UINT32 channels,
                           IMFMediaType** out) {
  ComPtr<IMFMediaType> mt;
  HRESULT hr = MFCreateMediaType(&mt);
  if (FAILED(hr)) return hr;
  mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Audio);
  mt->SetGUID(MF_MT_SUBTYPE, MFAudioFormat_PCM);
  mt->SetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
  mt->SetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate);
  mt->SetUINT32(MF_MT_AUDIO_NUM_CHANNELS, channels);
  mt->SetUINT32(MF_MT_AUDIO_BLOCK_ALIGNMENT, channels * 2);
  mt->SetUINT32(MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate * channels * 2);
  *out = mt.Detach();
  return S_OK;
}

}  // namespace

WinScreenRecorder& WinScreenRecorder::GetInstance() {
  static WinScreenRecorder instance;
  return instance;
}

WinScreenRecorder::WinScreenRecorder() {
  QueryPerformanceFrequency(&qpc_freq_);
}

WinScreenRecorder::~WinScreenRecorder() {
  // A joinable std::thread ends the process when destroyed, so an exit while
  // recording tells every thread to end and joins it first.
  const bool was_recording = recording_.exchange(false);
  audio_running_.store(false);
  video_running_.store(false);
  frame_cv_.notify_all();
  if (loopback_event_) SetEvent(loopback_event_);
  if (mic_event_) SetEvent(mic_event_);
  for (std::thread* t :
       {&video_thread_, &loopback_thread_, &mic_thread_, &mix_thread_}) {
    if (t->joinable()) t->join();
  }
  if (was_recording) Cleanup();
}

// ---------------------------------------------------------------------------
// D3D11
// ---------------------------------------------------------------------------

bool WinScreenRecorder::InitD3D11() {
  D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0};
  UINT flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT |
               D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
  HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                                 flags, levels, 1, D3D11_SDK_VERSION,
                                 device_.ReleaseAndGetAddressOf(),
                                 nullptr,
                                 ctx_.ReleaseAndGetAddressOf());
  if (FAILED(hr)) {
    // Retry without VIDEO_SUPPORT (some GPUs lack it).
    flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                           flags, levels, 1, D3D11_SDK_VERSION,
                           device_.ReleaseAndGetAddressOf(),
                           nullptr,
                           ctx_.ReleaseAndGetAddressOf());
  }
  if (FAILED(hr)) {
    std::cerr << "[WinRec] D3D11CreateDevice failed: 0x" << std::hex << hr << "\n";
    return false;
  }

  // Enable multi-threaded D3D11 access (MF + Graphics Capture on different threads).
  ComPtr<ID3D10Multithread> mt;
  if (SUCCEEDED(device_.As(&mt))) {
    mt->SetMultithreadProtected(TRUE);
  }

  return true;
}

// ---------------------------------------------------------------------------
// Sink Writer
// ---------------------------------------------------------------------------

bool WinScreenRecorder::InitSinkWriter(const std::wstring& path,
                                       UINT32 w, UINT32 h) {
  HRESULT hr = S_OK;
  ComPtr<IMFAttributes> attrs;
  MFCreateAttributes(&attrs, 2);
  attrs->SetUINT32(MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, TRUE);
  attrs->SetUINT32(MF_SINK_WRITER_DISABLE_THROTTLING, TRUE);

  hr = MFCreateSinkWriterFromURL(path.c_str(), nullptr, attrs.Get(),
                                 writer_.ReleaseAndGetAddressOf());
  if (FAILED(hr)) {
    std::cerr << "[WinRec] MFCreateSinkWriterFromURL failed: 0x" << std::hex << hr << "\n";
    return false;
  }

  // --- Video output (H.264) ---
  {
    ComPtr<IMFMediaType> out_mt;
    MFCreateMediaType(&out_mt);
    out_mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
    out_mt->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264);
    out_mt->SetUINT32(MF_MT_AVG_BITRATE, kVideoBitrate);
    MFSetAttributeSize(out_mt.Get(), MF_MT_FRAME_SIZE, w, h);
    MFSetAttributeRatio(out_mt.Get(), MF_MT_FRAME_RATE, kFps, 1);
    out_mt->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
    MFSetAttributeRatio(out_mt.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1);

    hr = writer_->AddStream(out_mt.Get(), &video_idx_);
    if (FAILED(hr)) {
      std::cerr << "[WinRec] AddStream(video) failed: 0x" << std::hex << hr << "\n";
      return false;
    }

    // Video input type: BGRA (what Graphics Capture produces).
    ComPtr<IMFMediaType> in_mt;
    MFCreateMediaType(&in_mt);
    in_mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
    in_mt->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_ARGB32);
    MFSetAttributeSize(in_mt.Get(), MF_MT_FRAME_SIZE, w, h);
    MFSetAttributeRatio(in_mt.Get(), MF_MT_FRAME_RATE, kFps, 1);
    in_mt->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
    MFSetAttributeRatio(in_mt.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1);

    hr = writer_->SetInputMediaType(video_idx_, in_mt.Get(), nullptr);
    if (FAILED(hr)) {
      std::cerr << "[WinRec] SetInputMediaType(video) failed: 0x" << std::hex << hr << "\n";
      return false;
    }
  }

  // --- Audio output (AAC): ONE mixed loopback+mic track ---
  // Two separate AAC tracks (the old design) broke playback: mainstream
  // players render only the FIRST audio track, so the mic (track 2) was
  // silently ignored — "the recording misses my own voice" (issue #53).
  {
    ComPtr<IMFMediaType> out_mt;
    CreateAudioMediaType(kMixSampleRate, kAudioChannels, &out_mt);
    hr = writer_->AddStream(out_mt.Get(), &audio_idx_);
    if (FAILED(hr)) {
      std::cerr << "[WinRec] AddStream(audio) failed (non-fatal): 0x"
                << std::hex << hr << "\n";
    } else {
      ComPtr<IMFMediaType> in_mt;
      CreatePcmInputType(kMixSampleRate, kAudioChannels, &in_mt);
      hr = writer_->SetInputMediaType(audio_idx_, in_mt.Get(), nullptr);
      if (FAILED(hr)) {
        std::cerr << "[WinRec] SetInputMediaType(audio) failed (non-fatal): 0x"
                  << std::hex << hr << "\n";
      } else {
        has_audio_ = true;
      }
    }
  }

  return true;
}

// ---------------------------------------------------------------------------
// Picture: Hollow's own window (Graphics Capture)
// ---------------------------------------------------------------------------

bool WinScreenRecorder::InitWindowCapture(HWND window) {
  auto interop = winrt::get_activation_factory<
      winrt::Windows::Graphics::Capture::GraphicsCaptureItem,
      IGraphicsCaptureItemInterop>();

  winrt::Windows::Graphics::Capture::GraphicsCaptureItem item{nullptr};
  HRESULT hr = interop->CreateForWindow(
      window,
      winrt::guid_of<winrt::Windows::Graphics::Capture::GraphicsCaptureItem>(),
      reinterpret_cast<void**>(winrt::put_abi(item)));
  if (FAILED(hr) || !item) {
    std::cerr << "[WinRec] CreateForWindow failed: 0x" << std::hex << hr << "\n";
    return false;
  }
  item_ = item;
  const auto size = item_.Size();
  pool_w_ = static_cast<UINT32>(std::max(1, size.Width));
  pool_h_ = static_cast<UINT32>(std::max(1, size.Height));

  auto winrt_device = WrapD3D11Device(device_.Get());
  pool_ = winrt::Windows::Graphics::Capture::Direct3D11CaptureFramePool::
      CreateFreeThreaded(
          winrt_device,
          winrt::Windows::Graphics::DirectX::DirectXPixelFormat::B8G8R8A8UIntNormalized,
          2, {static_cast<int32_t>(pool_w_), static_cast<int32_t>(pool_h_)});

  revoker_ = pool_.FrameArrived(
      winrt::auto_revoke,
      [this](auto const& pool, auto const&) { OnFrameArrived(pool, nullptr); });

  session_ = pool_.CreateCaptureSession(item_);
  session_.IsCursorCaptureEnabled(true);
  return true;
}

void WinScreenRecorder::OnFrameArrived(
    winrt::Windows::Graphics::Capture::Direct3D11CaptureFramePool const& pool,
    winrt::Windows::Foundation::IInspectable const&) {
  // The device, context and staging texture are reset by Cleanup under mtx_,
  // so the whole readback holds it: Stop's Finalize waits for a frame in
  // flight, and a frame arriving after Stop finds recording_ off.
  try {
    std::lock_guard<std::mutex> lock(mtx_);
    if (!recording_.load() || !device_ || !ctx_) return;

    auto frame = pool.TryGetNextFrame();
    if (!frame) return;

    // A resized window: the pool is remade at its new size and the picture
    // carries on from the next frame.
    const auto content = frame.ContentSize();
    const UINT32 cw = static_cast<UINT32>(std::max(1, content.Width));
    const UINT32 ch = static_cast<UINT32>(std::max(1, content.Height));
    if (cw != pool_w_ || ch != pool_h_) {
      pool_w_ = cw;
      pool_h_ = ch;
      frame.Close();
      pool.Recreate(WrapD3D11Device(device_.Get()),
                    winrt::Windows::Graphics::DirectX::DirectXPixelFormat::
                        B8G8R8A8UIntNormalized,
                    2, content);
      return;
    }

    LARGE_INTEGER qpc;
    QueryPerformanceCounter(&qpc);
    if (!FrameDueLocked(qpc.QuadPart)) {
      frame.Close();
      return;
    }

    ComPtr<ID3D11Texture2D> tex;
    tex.Attach(GetDXGITexture(frame, device_.Get()));
    if (tex) {
      D3D11_TEXTURE2D_DESC desc = {};
      tex->GetDesc(&desc);
      D3D11_TEXTURE2D_DESC have = {};
      if (staging_tex_) staging_tex_->GetDesc(&have);
      if (!staging_tex_ || have.Width != desc.Width ||
          have.Height != desc.Height) {
        D3D11_TEXTURE2D_DESC sd = {};
        sd.Width = desc.Width;
        sd.Height = desc.Height;
        sd.MipLevels = 1;
        sd.ArraySize = 1;
        sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        sd.SampleDesc.Count = 1;
        sd.Usage = D3D11_USAGE_STAGING;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        staging_tex_.Reset();
        device_->CreateTexture2D(&sd, nullptr, staging_tex_.GetAddressOf());
      }
      if (staging_tex_) {
        ctx_->CopyResource(staging_tex_.Get(), tex.Get());
        D3D11_MAPPED_SUBRESOURCE mapped = {};
        if (SUCCEEDED(ctx_->Map(staging_tex_.Get(), 0, D3D11_MAP_READ, 0,
                                &mapped))) {
          SubmitBgraLocked(static_cast<const uint8_t*>(mapped.pData),
                           static_cast<int>(mapped.RowPitch),
                           std::min(cw, desc.Width), std::min(ch, desc.Height),
                           qpc.QuadPart);
          ctx_->Unmap(staging_tex_.Get(), 0);
        }
      }
    }
    frame.Close();
  } catch (winrt::hresult_error const&) {
    // The pool was closed under a frame arriving while Stop ran.
  }
}

// ---------------------------------------------------------------------------
// Picture: our share's own video track
// ---------------------------------------------------------------------------

void WinScreenRecorder::TrackSink::OnFrame(
    libwebrtc::scoped_refptr<libwebrtc::RTCVideoFrame> frame) {
  owner_->OnTrackFrame(frame);
}

void WinScreenRecorder::OnTrackFrame(
    libwebrtc::scoped_refptr<libwebrtc::RTCVideoFrame> frame) {
  if (!recording_.load() || !frame) return;
  {
    std::lock_guard<std::mutex> lk(frame_mtx_);
    pending_frame_ = frame;
  }
  frame_cv_.notify_one();
}

void WinScreenRecorder::AttachTrack(
    libwebrtc::scoped_refptr<libwebrtc::RTCVideoTrack> track) {
  if (!track) return;
  track_ = track;
  track_->AddRenderer(&track_sink_);
}

// Never called while holding mtx_: RemoveRenderer waits for a frame being
// delivered, and that delivery may wait for mtx_.
void WinScreenRecorder::DetachTrack() {
  if (track_) {
    track_->RemoveRenderer(&track_sink_);
    track_ = nullptr;
  }
  std::lock_guard<std::mutex> lk(frame_mtx_);
  pending_frame_ = nullptr;
}

void WinScreenRecorder::FollowTrack(
    libwebrtc::scoped_refptr<libwebrtc::RTCVideoTrack> video_track) {
  if (!recording_.load() || !video_track || !video_running_.load()) return;
  if (track_.get() == video_track.get()) return;
  DetachTrack();
  AttachTrack(video_track);
  std::cerr << "[WinRec] following the share's new source\n";
}

void WinScreenRecorder::TrackVideoThread() {
  HRESULT co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  while (video_running_.load()) {
    libwebrtc::scoped_refptr<libwebrtc::RTCVideoFrame> frame;
    {
      std::unique_lock<std::mutex> lk(frame_mtx_);
      frame_cv_.wait_for(lk, std::chrono::milliseconds(200), [this] {
        return pending_frame_.get() != nullptr || !video_running_.load();
      });
      frame = pending_frame_;
      pending_frame_ = nullptr;
    }
    if (!frame || !video_running_.load()) continue;
    LARGE_INTEGER qpc;
    QueryPerformanceCounter(&qpc);
    if (!FrameDue(qpc.QuadPart)) continue;
    const int w = frame->width();
    const int h = frame->height();
    if (w <= 0 || h <= 0 || w > 16384 || h > 16384) continue;
    convert_buf_.resize(static_cast<size_t>(w) * h * 4);
    // kARGB is libyuv's ARGB: B,G,R,A in memory, which is MF's ARGB32.
    frame->ConvertToARGB(libwebrtc::RTCVideoFrame::Type::kARGB,
                         convert_buf_.data(), w * 4, w, h);
    SubmitBgra(convert_buf_.data(), w * 4, static_cast<UINT32>(w),
               static_cast<UINT32>(h), qpc.QuadPart);
  }
  if (SUCCEEDED(co)) CoUninitialize();
}

// ---------------------------------------------------------------------------
// Frame handling
// ---------------------------------------------------------------------------

bool WinScreenRecorder::FrameDue(INT64 qpc) {
  std::lock_guard<std::mutex> lock(mtx_);
  return FrameDueLocked(qpc);
}

bool WinScreenRecorder::FrameDueLocked(INT64 qpc) {
  // Frame rate limiting: skip frames that arrive faster than kFps.
  const INT64 min_interval = qpc_freq_.QuadPart / kFps;
  if (last_frame_qpc_ != 0 && (qpc - last_frame_qpc_) < min_interval) {
    return false;
  }
  last_frame_qpc_ = qpc;
  return true;
}

void WinScreenRecorder::SubmitBgra(const uint8_t* data, int stride, UINT32 w,
                                   UINT32 h, INT64 qpc) {
  std::lock_guard<std::mutex> lock(mtx_);
  SubmitBgraLocked(data, stride, w, h, qpc);
}

void WinScreenRecorder::SubmitBgraLocked(const uint8_t* data, int stride,
                                         UINT32 w, UINT32 h, INT64 qpc) {
  if (!recording_.load() || writer_failed_ || w == 0 || h == 0) return;

  if (!writer_) {
    // H.264 wants even dimensions.
    cap_w_ = std::max<UINT32>(2, w & ~1u);
    cap_h_ = std::max<UINT32>(2, h & ~1u);
    if (!InitSinkWriter(out_path_, cap_w_, cap_h_)) {
      writer_failed_ = true;
      writer_.Reset();
      return;
    }
    out_buf_.assign(static_cast<size_t>(cap_w_) * cap_h_ * 4, 0);
  }

  if (!writer_started_) {
    HRESULT hr = writer_->BeginWriting();
    if (FAILED(hr)) {
      std::cerr << "[WinRec] BeginWriting failed: 0x" << std::hex << hr << "\n";
      writer_failed_ = true;
      return;
    }
    writer_started_ = true;
    base_qpc_ = qpc;
  }

  INT64 ts = QpcTo100ns(qpc - base_qpc_, qpc_freq_);
  if (ts < 0) ts = 0;

  const size_t out_stride = static_cast<size_t>(cap_w_) * 4;
  if (w == cap_w_ && h == cap_h_) {
    for (UINT32 y = 0; y < cap_h_; ++y) {
      memcpy(out_buf_.data() + y * out_stride, data + y * stride, out_stride);
    }
  } else if (w >= cap_w_ && h >= cap_h_ && w - cap_w_ <= 1 && h - cap_h_ <= 1) {
    // The odd column or row the even output size dropped.
    for (UINT32 y = 0; y < cap_h_; ++y) {
      memcpy(out_buf_.data() + y * out_stride, data + y * stride, out_stride);
    }
  } else {
    // Another size (a new source, a resized window): fit it inside the
    // output, aspect kept, black bars, so the encoder never reconfigures.
    std::fill(out_buf_.begin(), out_buf_.end(), static_cast<uint8_t>(0));
    const double scale = std::min(static_cast<double>(cap_w_) / w,
                                  static_cast<double>(cap_h_) / h);
    const UINT32 fw = std::max<UINT32>(1, static_cast<UINT32>(w * scale));
    const UINT32 fh = std::max<UINT32>(1, static_cast<UINT32>(h * scale));
    const UINT32 ox = (cap_w_ - std::min(fw, cap_w_)) / 2;
    const UINT32 oy = (cap_h_ - std::min(fh, cap_h_)) / 2;
    for (UINT32 y = 0; y < fh && oy + y < cap_h_; ++y) {
      const UINT32 sy = std::min<UINT32>(h - 1, static_cast<UINT32>(y / scale));
      const uint32_t* src =
          reinterpret_cast<const uint32_t*>(data + sy * stride);
      uint32_t* dst = reinterpret_cast<uint32_t*>(
          out_buf_.data() + (oy + y) * out_stride) + ox;
      for (UINT32 x = 0; x < fw && ox + x < cap_w_; ++x) {
        dst[x] = src[std::min<UINT32>(w - 1, static_cast<UINT32>(x / scale))];
      }
    }
  }

  const UINT32 image_size = cap_w_ * 4 * cap_h_;
  ComPtr<IMFMediaBuffer> buf;
  HRESULT hr = MFCreateMemoryBuffer(image_size, &buf);
  if (FAILED(hr)) return;
  BYTE* dst = nullptr;
  buf->Lock(&dst, nullptr, nullptr);
  memcpy(dst, out_buf_.data(), image_size);
  buf->Unlock();
  buf->SetCurrentLength(image_size);

  ComPtr<IMFSample> sample;
  MFCreateSample(&sample);
  sample->AddBuffer(buf.Get());
  sample->SetSampleTime(ts);
  sample->SetSampleDuration(10'000'000LL / kFps);
  writer_->WriteSample(video_idx_, sample.Get());
}

// ---------------------------------------------------------------------------
// Audio capture
// ---------------------------------------------------------------------------

// The writer (and its audio stream) only exists from the first frame on; the
// mixer drops what arrives before it and writes only to an audio stream.
void WinScreenRecorder::StartAudioCapture() {
  audio_running_.store(true);
  loopback_event_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
  mic_event_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
  loopback_thread_ = std::thread(&WinScreenRecorder::AudioThread, this, true);
  mic_thread_ = std::thread(&WinScreenRecorder::AudioThread, this, false);
  mix_thread_ = std::thread(&WinScreenRecorder::MixThread, this);
}

void WinScreenRecorder::AudioThread(bool loopback) {
  HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  bool com_init = SUCCEEDED(hr);

  IMMDeviceEnumerator* enumerator = nullptr;
  IMMDevice* dev = nullptr;
  IAudioClient* client = nullptr;
  IAudioCaptureClient* capture = nullptr;
  HANDLE mm_task = nullptr;
  HANDLE& evt = loopback ? loopback_event_ : mic_event_;
  const char* tag = loopback ? "loopback" : "mic";

  auto cleanup = [&]() {
    if (client) client->Stop();
    if (mm_task) AvRevertMmThreadCharacteristics(mm_task);
    SafeRelease(capture);
    SafeRelease(client);
    SafeRelease(dev);
    SafeRelease(enumerator);
    if (com_init) CoUninitialize();
  };

  hr = CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                        __uuidof(IMMDeviceEnumerator),
                        reinterpret_cast<void**>(&enumerator));
  if (FAILED(hr)) { cleanup(); return; }

  // Prefer the endpoint Hollow is configured to use (loopback: the device
  // remote voices actually play on; mic: the device the call captures from).
  // Fall back to the eConsole default so a stale/unplugged id still records.
  const std::string& want_id = loopback ? render_device_id_ : capture_device_id_;
  if (!want_id.empty()) {
    std::wstring wid = Widen(want_id);
    hr = enumerator->GetDevice(wid.c_str(), &dev);
    if (FAILED(hr) || !dev) {
      std::cerr << "[WinRec] " << tag << " GetDevice('" << want_id
                << "') failed: 0x" << std::hex << hr << " — using default\n";
      dev = nullptr;
    }
  }
  if (!dev) {
    EDataFlow flow = loopback ? eRender : eCapture;
    hr = enumerator->GetDefaultAudioEndpoint(flow, eConsole, &dev);
    if (FAILED(hr)) {
      std::cerr << "[WinRec] " << tag << " GetDefaultAudioEndpoint failed\n";
      if (loopback) captured_system_audio_ = false;
      cleanup();
      return;
    }
  }

  hr = dev->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                     reinterpret_cast<void**>(&client));
  if (FAILED(hr)) { cleanup(); return; }

  // Fixed shared format: WASAPI converts whatever the device natively runs
  // (44.1k, mono, float, 7.1) to s16 interleaved 48k stereo for us. The old
  // native-format capture fed mismatched PCM into a fixed-format AAC stream
  // — pitched or dead tracks depending on the device (issue #53).
  WAVEFORMATEX want = {};
  want.wFormatTag = WAVE_FORMAT_PCM;
  want.nChannels = static_cast<WORD>(kAudioChannels);
  want.nSamplesPerSec = kMixSampleRate;
  want.wBitsPerSample = 16;
  want.nBlockAlign = static_cast<WORD>(kAudioChannels * 2);
  want.nAvgBytesPerSec = kMixSampleRate * kAudioChannels * 2;

  DWORD flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK |
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
                AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
  if (loopback) flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;

  hr = client->Initialize(AUDCLNT_SHAREMODE_SHARED, flags,
                          kHns100PerSec, 0, &want, nullptr);
  if (FAILED(hr)) {
    std::cerr << "[WinRec] " << tag << " Initialize failed: 0x"
              << std::hex << hr << "\n";
    if (loopback) captured_system_audio_ = false;
    cleanup();
    return;
  }

  hr = client->SetEventHandle(evt);
  if (FAILED(hr)) { cleanup(); return; }

  hr = client->GetService(__uuidof(IAudioCaptureClient),
                          reinterpret_cast<void**>(&capture));
  if (FAILED(hr)) { cleanup(); return; }

  DWORD task_idx = 0;
  mm_task = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);

  hr = client->Start();
  if (FAILED(hr)) { cleanup(); return; }

  if (loopback) captured_system_audio_ = true;

  // Cap each ring at ~2 s so a wedged mixer can't grow them unbounded.
  constexpr size_t kMaxRingSamples =
      static_cast<size_t>(kMixSampleRate) * kAudioChannels * 2;

  while (audio_running_.load()) {
    DWORD wait = WaitForSingleObject(evt, 2000);
    if (!audio_running_.load()) break;
    if (wait != WAIT_OBJECT_0) continue;

    UINT32 pkt = 0;
    capture->GetNextPacketSize(&pkt);
    while (pkt > 0 && audio_running_.load()) {
      BYTE* raw = nullptr;
      UINT32 frames = 0;
      DWORD buf_flags = 0;
      hr = capture->GetBuffer(&raw, &frames, &buf_flags, nullptr, nullptr);
      if (FAILED(hr)) break;

      const size_t total = static_cast<size_t>(frames) * kAudioChannels;
      {
        std::lock_guard<std::mutex> lk(ring_mtx_);
        auto& ring = loopback ? sys_ring_ : mic_ring_;
        if (ring.size() + total <= kMaxRingSamples) {
          const size_t old = ring.size();
          ring.resize(old + total);
          if (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT) {
            memset(ring.data() + old, 0, total * sizeof(int16_t));
          } else {
            memcpy(ring.data() + old, raw, total * sizeof(int16_t));
          }
        }
      }

      capture->ReleaseBuffer(frames);
      capture->GetNextPacketSize(&pkt);
    }
  }

  cleanup();
}

// Timeline mixer: sums the loopback and mic rings into the ONE audio track on
// its own clock. Consumption lags real time by kMixLatencyMs so capture-thread
// jitter never punches holes, and a source with no data contributes zeros
// instead of stalling the track — WASAPI loopback delivers NO packets while
// the system is silent, so "wait for both sources" would freeze the audio.
void WinScreenRecorder::MixThread() {
  constexpr INT64 kMixLatencyMs = 60;
  std::vector<int16_t> sys_take, mic_take, mixed;
  INT64 start_qpc = 0;

  while (audio_running_.load()) {
    std::this_thread::sleep_for(std::chrono::milliseconds(kFrameDurationMs));

    {
      std::lock_guard<std::mutex> lock(mtx_);
      if (!writer_ || !writer_started_) {
        // Video hasn't begun the writer yet — drop buffered audio so the
        // track starts aligned with the first video frame.
        std::lock_guard<std::mutex> lk(ring_mtx_);
        sys_ring_.clear();
        mic_ring_.clear();
        continue;
      }
    }

    LARGE_INTEGER now;
    QueryPerformanceCounter(&now);
    if (start_qpc == 0) {
      start_qpc = now.QuadPart;
      mix_base_ts_ = QpcTo100ns(start_qpc - base_qpc_, qpc_freq_);
      if (mix_base_ts_ < 0) mix_base_ts_ = 0;
      continue;
    }

    INT64 elapsed_100ns = QpcTo100ns(now.QuadPart - start_qpc, qpc_freq_) -
                          kMixLatencyMs * 10'000LL;
    if (elapsed_100ns <= 0) continue;
    INT64 owed = elapsed_100ns * kMixSampleRate / kHns100PerSec -
                 mix_frames_written_;
    if (owed <= 0) continue;
    // A scheduler stall must not burst an unbounded write.
    owed = std::min<INT64>(owed, kMixSampleRate / 4);

    const size_t want = static_cast<size_t>(owed) * kAudioChannels;
    sys_take.assign(want, 0);
    mic_take.assign(want, 0);
    {
      std::lock_guard<std::mutex> lk(ring_mtx_);
      const size_t s = std::min(want, sys_ring_.size());
      std::copy(sys_ring_.begin(), sys_ring_.begin() + s, sys_take.begin());
      sys_ring_.erase(sys_ring_.begin(), sys_ring_.begin() + s);
      const size_t m = std::min(want, mic_ring_.size());
      std::copy(mic_ring_.begin(), mic_ring_.begin() + m, mic_take.begin());
      mic_ring_.erase(mic_ring_.begin(), mic_ring_.begin() + m);
    }

    mixed.resize(want);
    for (size_t i = 0; i < want; ++i) {
      int v = static_cast<int>(sys_take[i]) + static_cast<int>(mic_take[i]);
      if (v > 32767) v = 32767;
      if (v < -32768) v = -32768;
      mixed[i] = static_cast<int16_t>(v);
    }
    WriteMixedPcm(mixed.data(), static_cast<UINT32>(owed));
  }
}

void WinScreenRecorder::WriteMixedPcm(const int16_t* data, UINT32 frames) {
  std::lock_guard<std::mutex> lock(mtx_);
  if (!writer_ || !writer_started_ || !has_audio_) return;

  const INT64 ts =
      mix_base_ts_ + mix_frames_written_ * kHns100PerSec / kMixSampleRate;
  // The timeline advances even if a write fails, so one bad sample can't
  // shift everything after it.
  mix_frames_written_ += frames;

  UINT32 byte_count = frames * kAudioChannels * sizeof(int16_t);
  ComPtr<IMFMediaBuffer> buf;
  HRESULT hr = MFCreateMemoryBuffer(byte_count, &buf);
  if (FAILED(hr)) return;

  BYTE* dst = nullptr;
  buf->Lock(&dst, nullptr, nullptr);
  memcpy(dst, data, byte_count);
  buf->Unlock();
  buf->SetCurrentLength(byte_count);

  ComPtr<IMFSample> sample;
  MFCreateSample(&sample);
  sample->AddBuffer(buf.Get());
  sample->SetSampleTime(ts);
  sample->SetSampleDuration(
      static_cast<INT64>(frames) * kHns100PerSec / kMixSampleRate);

  hr = writer_->WriteSample(audio_idx_, sample.Get());
  if (FAILED(hr) && !audio_write_err_logged_) {
    // The old code discarded this HRESULT — an audio-less file finalized
    // "successfully" with zero evidence anywhere.
    std::cerr << "[WinRec] WriteSample(audio) failed: 0x" << std::hex << hr
              << "\n";
    audio_write_err_logged_ = true;
  }
}

// ---------------------------------------------------------------------------
// Start / Stop
// ---------------------------------------------------------------------------

namespace {

// Hollow's own top-level window: the picture when we only watch.
HWND FindOwnWindow() {
  struct Search {
    DWORD pid;
    HWND found;
  } search{GetCurrentProcessId(), nullptr};
  EnumWindows(
      [](HWND hwnd, LPARAM lp) -> BOOL {
        auto* s = reinterpret_cast<Search*>(lp);
        DWORD pid = 0;
        GetWindowThreadProcessId(hwnd, &pid);
        if (pid != s->pid || !IsWindowVisible(hwnd)) return TRUE;
        wchar_t cls[64] = {};
        GetClassNameW(hwnd, cls, 64);
        if (wcscmp(cls, L"FLUTTER_RUNNER_WIN32_WINDOW") != 0) return TRUE;
        s->found = hwnd;
        return FALSE;
      },
      reinterpret_cast<LPARAM>(&search));
  return search.found;
}

}  // namespace

void WinScreenRecorder::Start(
    const std::string& output_path, const std::string& render_device_id,
    const std::string& capture_device_id,
    libwebrtc::scoped_refptr<libwebrtc::RTCVideoTrack> video_track,
    Completion completion) {
  if (recording_.load()) {
    completion("Already recording");
    return;
  }

  HWND own_window = nullptr;
  if (!video_track) {
    if (!IsGraphicsCaptureAvailable()) {
      completion("Recording requires Windows 10 version 1903 or later");
      return;
    }
    own_window = FindOwnWindow();
    if (!own_window) {
      completion("Hollow's window was not found");
      return;
    }
  }

  captured_system_audio_ = false;
  has_audio_ = false;
  writer_started_ = false;
  writer_failed_ = false;
  base_qpc_ = 0;
  last_frame_qpc_ = 0;
  mix_frames_written_ = 0;
  mix_base_ts_ = 0;
  audio_write_err_logged_ = false;
  cap_w_ = 0;
  cap_h_ = 0;
  render_device_id_ = render_device_id;
  capture_device_id_ = capture_device_id;
  {
    std::lock_guard<std::mutex> lk(ring_mtx_);
    sys_ring_.clear();
    mic_ring_.clear();
  }
  {
    // A frame a previous recording left in the mailbox is not this one's.
    std::lock_guard<std::mutex> lk(frame_mtx_);
    pending_frame_ = nullptr;
  }
  out_path_ = Widen(output_path);

  if (FAILED(MFStartup(MF_VERSION))) {
    completion("Failed to initialize Media Foundation");
    return;
  }

  if (!InitD3D11()) {
    Cleanup();
    completion("Failed to initialize Direct3D 11");
    return;
  }

  if (own_window && !InitWindowCapture(own_window)) {
    Cleanup();
    completion("Failed to initialize window capture");
    return;
  }

  recording_.store(true);
  if (own_window) {
    session_.StartCapture();
  } else {
    video_running_.store(true);
    video_thread_ = std::thread(&WinScreenRecorder::TrackVideoThread, this);
    AttachTrack(video_track);
  }
  StartAudioCapture();

  std::cerr << "[WinRec] recording started picture="
            << (own_window ? "own window" : "share track")
            << " render_dev=" << (render_device_id_.empty() ? "default" : render_device_id_)
            << " capture_dev=" << (capture_device_id_.empty() ? "default" : capture_device_id_)
            << "\n";
  completion("");
}

void WinScreenRecorder::Stop(Completion completion) {
  if (!recording_.load()) {
    completion("");
    return;
  }

  // No new frame from here on: the track sink first (never under mtx_), then
  // the window capture, then the threads.
  DetachTrack();
  recording_.store(false);
  audio_running_.store(false);
  video_running_.store(false);
  frame_cv_.notify_all();
  if (video_thread_.joinable()) video_thread_.join();

  // Signal audio events to unblock threads.
  if (loopback_event_) SetEvent(loopback_event_);
  if (mic_event_) SetEvent(mic_event_);
  if (loopback_thread_.joinable()) loopback_thread_.join();
  if (mic_thread_.joinable()) mic_thread_.join();
  if (mix_thread_.joinable()) mix_thread_.join();
  std::cerr << "[WinRec] audio frames mixed: " << mix_frames_written_ << "\n";

  if (session_) {
    session_.Close();
    session_ = nullptr;
  }
  revoker_.revoke();
  if (pool_) {
    pool_.Close();
    pool_ = nullptr;
  }
  item_ = nullptr;

  // Finalize MP4.
  HRESULT finalized = S_OK;
  {
    std::lock_guard<std::mutex> lock(mtx_);
    if (writer_ && writer_started_) finalized = writer_->Finalize();
  }
  Cleanup();
  if (FAILED(finalized)) {
    std::cerr << "[WinRec] Finalize failed: 0x" << std::hex << finalized
              << "\n";
    completion("Failed to finalize recording");
    return;
  }
  std::cerr << "[WinRec] recording stopped\n";
  completion("");
}

void WinScreenRecorder::Cleanup() {
  std::lock_guard<std::mutex> lock(mtx_);
  writer_.Reset();
  out_buf_.clear();
  out_buf_.shrink_to_fit();
  convert_buf_.clear();
  convert_buf_.shrink_to_fit();
  staging_tex_.Reset();
  ctx_.Reset();
  device_.Reset();

  if (loopback_event_) { CloseHandle(loopback_event_); loopback_event_ = nullptr; }
  if (mic_event_) { CloseHandle(mic_event_); mic_event_ = nullptr; }

  {
    std::lock_guard<std::mutex> lk(ring_mtx_);
    sys_ring_.clear();
    mic_ring_.clear();
  }
  writer_started_ = false;
  has_audio_ = false;
  MFShutdown();
}

}  // namespace flutter_webrtc_plugin
