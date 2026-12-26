// #166: the Linux client wrapper's texture registrar and event channel state,
// run against a fake engine that keeps the real engine's threading: textures
// are looked up WITHOUT a reference and copied on a "raster" thread, frames
// are marked from WebRTC threads, everything else runs on the platform thread.
//
//   race      MarkTextureFrameAvailable on one thread while the platform
//             thread registers and unregisters (build with -fsanitize=thread)
//   lifetime  a texture unregistered while the raster thread is between
//             copying its pixels and uploading them (-fsanitize=address)
//   events    EventChannelProxy::Success on one thread while the platform
//             thread listens and cancels (-fsanitize=thread)
//   order     an event sent while listen hands over the queued ones reaches
//             Dart after them (-fsanitize=thread)
//   renderer  the real FlutterVideoRendererManager on the Linux registrar: a
//             disposed renderer outlives a copy in flight, hands out no frame,
//             and dies on the platform thread (-fsanitize=address)
//   firstframe a new track's first frame while the engine still reads the
//             pixel buffer struct CopyPixelBuffer returned (-fsanitize=address)
//   winrenderer the same manager on a Windows-style registrar that runs the
//             unregister callback on its raster thread: renderer churn, a
//             double dispose, every renderer released on the platform thread
//             (-fsanitize=thread)
//   runner    TaskRunnerLinux runs tasks without its lock, in order, when a
//             task enqueues or waits on a thread that enqueues
//             (-fsanitize=thread)
//
// run_native_tests.sh builds and runs them all. HOLLOW_OLD_CALLER compiles
// the renderer's pre-#166 dispose pattern (unregister, then free at once).

#include <flutter_linux/flutter_linux.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <map>
#include <set>
#include <stdexcept>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "flutter_common.h"
#include "flutter_video_renderer.h"
#include "task_runner.h"
#include "task_runner_linux.h"
#include "texture_registrar_impl.h"

namespace {

void Fail(const char* what) {
  std::fprintf(stderr, "FAIL: %s\n", what);
  std::exit(1);
}

}  // namespace

// ---- fake engine ----------------------------------------------------------

struct FlPixelBufferTexturePrivate {
  // Stands in for the GL texture name the engine binds after the copy.
  int gl_name;
};

G_DEFINE_TYPE_WITH_PRIVATE(FlPixelBufferTexture,
                           fl_pixel_buffer_texture,
                           G_TYPE_OBJECT)

static void fl_pixel_buffer_texture_class_init(
    FlPixelBufferTextureClass* klass) {}

static void fl_pixel_buffer_texture_init(FlPixelBufferTexture* self) {
  auto* priv = static_cast<FlPixelBufferTexturePrivate*>(
      fl_pixel_buffer_texture_get_instance_private(self));
  priv->gl_name = 7;
}

struct _FlTextureRegistrar {
  GMutex mutex;
  GHashTable* textures;  // id -> texture, holding a reference like the engine
  std::atomic<int> marks{0};
};

gboolean fl_texture_registrar_register_texture(FlTextureRegistrar* registrar,
                                               FlTexture* texture) {
  g_mutex_lock(&registrar->mutex);
  g_hash_table_insert(registrar->textures, texture, g_object_ref(texture));
  g_mutex_unlock(&registrar->mutex);
  return TRUE;
}

gboolean fl_texture_registrar_mark_texture_frame_available(
    FlTextureRegistrar* registrar,
    FlTexture* texture) {
  registrar->marks++;
  // The engine posts the texture's id to the raster thread.
  volatile int64_t id = reinterpret_cast<int64_t>(texture);
  (void)id;
  return TRUE;
}

gboolean fl_texture_registrar_unregister_texture(FlTextureRegistrar* registrar,
                                                 FlTexture* texture) {
  g_mutex_lock(&registrar->mutex);
  gboolean removed = g_hash_table_remove(registrar->textures, texture);
  g_mutex_unlock(&registrar->mutex);
  return removed;
}

static FlTexture* LookupTexture(FlTextureRegistrar* registrar, int64_t id) {
  g_mutex_lock(&registrar->mutex);
  auto* texture = static_cast<FlTexture*>(g_hash_table_lookup(
      registrar->textures, reinterpret_cast<gpointer>(id)));
  g_mutex_unlock(&registrar->mutex);
  return texture;  // no reference, as in fl_texture_registrar.cc
}

// fl_pixel_buffer_texture_populate: copy_pixels, then glTexImage2D reads the
// returned buffer and the texture's own GL name.
static uint64_t Populate(FlTextureRegistrar* registrar,
                         int64_t id,
                         const std::function<void()>& between) {
  FlTexture* texture = LookupTexture(registrar, id);
  if (texture == nullptr) {
    return 0;
  }
  auto* self = reinterpret_cast<FlPixelBufferTexture*>(texture);
  const uint8_t* buffer = nullptr;
  uint32_t width = 0;
  uint32_t height = 0;
  FL_PIXEL_BUFFER_TEXTURE_GET_CLASS(self)->copy_pixels(self, &buffer, &width,
                                                        &height, nullptr);
  if (between) {
    between();
  }
  auto* priv = static_cast<FlPixelBufferTexturePrivate*>(
      fl_pixel_buffer_texture_get_instance_private(self));
  uint64_t sum = static_cast<uint64_t>(priv->gl_name);
  for (size_t i = 0; buffer && i < size_t{width} * height * 4; i += 4096) {
    sum += buffer[i];
  }
  return sum;
}

// The messenger half of the wrapper is never driven here.
void fl_binary_messenger_send_on_channel(FlBinaryMessenger*,
                                         const gchar*,
                                         GBytes*,
                                         GCancellable*,
                                         GAsyncReadyCallback,
                                         gpointer) {
  std::abort();
}
GBytes* fl_binary_messenger_send_on_channel_finish(FlBinaryMessenger*,
                                                   GAsyncResult*,
                                                   GError**) {
  std::abort();
}
gboolean fl_binary_messenger_send_response(FlBinaryMessenger*,
                                           FlBinaryMessengerResponseHandle*,
                                           GBytes*,
                                           GError**) {
  std::abort();
}
void fl_binary_messenger_set_message_handler_on_channel(
    FlBinaryMessenger*,
    const gchar*,
    FlBinaryMessengerMessageHandler,
    gpointer,
    GDestroyNotify) {
  std::abort();
}

// ---- helpers --------------------------------------------------------------

namespace {

FlTextureRegistrar* NewFakeRegistrar() {
  auto* registrar = new FlTextureRegistrar();
  g_mutex_init(&registrar->mutex);
  registrar->textures = g_hash_table_new_full(g_direct_hash, g_direct_equal,
                                              nullptr, g_object_unref);
  return registrar;
}

// Linux ASan also checks for leaks at exit, so the fake engine is freed too.
void FreeFakeRegistrar(FlTextureRegistrar* registrar) {
  g_hash_table_destroy(registrar->textures);
  g_mutex_clear(&registrar->mutex);
  delete registrar;
}

// What FlutterVideoRenderer is to the registrar: it owns the pixels its
// texture hands out.
struct Owner {
  explicit Owner(uint32_t w, uint32_t h)
      : pixels(size_t{w} * h * 4, 0x5a),
        variant(std::make_unique<flutter::TextureVariant>(
            flutter::PixelBufferTexture([this](size_t, size_t) {
              frame.buffer = pixels.data();
              return &frame;
            }))) {
    frame.width = w;
    frame.height = h;
  }
  std::vector<uint8_t> pixels;
  FlutterDesktopPixelBuffer frame = {};
  std::unique_ptr<flutter::TextureVariant> variant;
};

void Unregister(flutter::TextureRegistrarImpl& registrar,
                int64_t id,
                Owner* owner,
                std::function<void()> after_release) {
#ifdef HOLLOW_OLD_CALLER
  registrar.UnregisterTexture(id);
  delete owner;
  if (after_release) {
    after_release();
  }
#else
  registrar.UnregisterTexture(id, [owner, after_release]() {
    delete owner;
    if (after_release) {
      after_release();
    }
  });
#endif
}

void SpinMainLoop(guint ms) {
  GMainLoop* loop = g_main_loop_new(nullptr, FALSE);
  g_timeout_add(
      ms,
      [](gpointer data) -> gboolean {
        g_main_loop_quit(static_cast<GMainLoop*>(data));
        return G_SOURCE_REMOVE;
      },
      loop);
  g_main_loop_run(loop);
  g_main_loop_unref(loop);
}

int RunRace() {
  FlTextureRegistrar* engine = NewFakeRegistrar();
  flutter::TextureRegistrarImpl registrar(engine);
  // Enough live textures that each register and unregister rebalances the
  // tree the frame thread is walking (one shown share, many watcher tiles).
  std::vector<int64_t> live_ids;
  for (int i = 0; i < 32; ++i) {
    live_ids.push_back(
        registrar.RegisterTexture((new Owner(4, 4))->variant.get()));
  }

  std::atomic<bool> stop{false};
  std::thread frames([&] {
    for (size_t i = 0; !stop; ++i) {
      registrar.MarkTextureFrameAvailable(live_ids[i % live_ids.size()]);
    }
  });
  for (int i = 0; i < 4000; ++i) {
    Owner* churn[4];
    int64_t ids[4];
    for (int k = 0; k < 4; ++k) {
      churn[k] = new Owner(4, 4);
      ids[k] = registrar.RegisterTexture(churn[k]->variant.get());
    }
    for (int k = 0; k < 4; ++k) {
      Unregister(registrar, ids[k], churn[k], nullptr);
    }
  }
  stop = true;
  frames.join();
  SpinMainLoop(2500);
  if (engine->marks.load() == 0) {
    Fail("no frame was ever marked");
  }
  std::printf("PASS race: %d marks beside 16000 register/unregister\n",
              engine->marks.load());
  return 0;
}

int RunLifetime() {
  FlTextureRegistrar* engine = NewFakeRegistrar();
  flutter::TextureRegistrarImpl registrar(engine);
  auto* owner = new Owner(1920, 1080);
  int64_t id = registrar.RegisterTexture(owner->variant.get());

  std::mutex mu;
  std::condition_variable cv;
  bool copied = false;
  bool unregistered = false;
  std::atomic<bool> uploaded{false};
  std::atomic<bool> released{false};
  std::atomic<bool> released_before_upload{false};
  const std::thread::id platform = std::this_thread::get_id();
  std::atomic<bool> released_off_platform{false};

  std::thread raster([&] {
    uint64_t sum = Populate(engine, id, [&] {
      std::unique_lock<std::mutex> lock(mu);
      copied = true;
      cv.notify_all();
      cv.wait(lock, [&] { return unregistered; });
    });
    uploaded = sum != 0;
  });
  {
    std::unique_lock<std::mutex> lock(mu);
    cv.wait(lock, [&] { return copied; });
  }
  Unregister(registrar, id, owner, [&] {
    released_before_upload = !uploaded.load();
    released_off_platform = std::this_thread::get_id() != platform;
    released = true;
  });
  {
    std::lock_guard<std::mutex> lock(mu);
    unregistered = true;
  }
  cv.notify_all();
  raster.join();
  if (!uploaded) {
    Fail("the raster thread uploaded nothing");
  }
  SpinMainLoop(2500);
  if (!released) {
    Fail("the texture's owner was never released");
  }
  if (released_before_upload) {
    Fail("the owner was released while the raster thread still read it");
  }
  if (released_off_platform) {
    Fail("the owner was released off the platform thread");
  }
  if (LookupTexture(engine, id) != nullptr) {
    Fail("the engine still holds the texture");
  }
  FreeFakeRegistrar(engine);
  std::printf("PASS lifetime: released after the upload, on the main loop\n");
  return 0;
}

class QueueRunner : public TaskRunner {
 public:
  void EnqueueTask(TaskClosure task) override {
    std::lock_guard<std::mutex> lock(mu_);
    tasks_.push_back(std::move(task));
  }
  void Drain() {
    std::vector<TaskClosure> tasks;
    {
      std::lock_guard<std::mutex> lock(mu_);
      tasks.swap(tasks_);
    }
    for (auto& task : tasks) {
      task();
    }
  }

 private:
  std::mutex mu_;
  std::vector<TaskClosure> tasks_;
};

class FakeMessenger : public flutter::BinaryMessenger {
 public:
  void Send(const std::string&,
            const uint8_t*,
            size_t,
            flutter::BinaryReply) const override {
    sent_++;
  }
  void SetMessageHandler(const std::string& channel,
                         flutter::BinaryMessageHandler handler) override {
    if (handler) {
      handlers_[channel] = std::move(handler);
    } else {
      handlers_.erase(channel);
    }
  }
  void Call(const std::string& channel, const std::string& method) {
    auto encoded = flutter::StandardMethodCodec::GetInstance().EncodeMethodCall(
        flutter::MethodCall<EncodableValue>(method,
                                            std::make_unique<EncodableValue>()));
    handlers_.at(channel)(encoded->data(), encoded->size(),
                          [](const uint8_t*, size_t) {});
  }
  mutable std::atomic<int> sent_{0};

 private:
  std::map<std::string, flutter::BinaryMessageHandler> handlers_;
};

int RunEvents() {
  FakeMessenger messenger;
  QueueRunner runner;
  auto proxy = EventChannelProxy::Create(&messenger, &runner, "test/events");
  std::atomic<bool> stop{false};
  std::thread frames([&] {
    int64_t i = 0;
    while (!stop) {
      proxy->Success(EncodableValue(i++), false);
    }
  });
  for (int i = 0; i < 3000; ++i) {
    messenger.Call("test/events", "listen");
    runner.Drain();
    messenger.Call("test/events", "cancel");
    runner.Drain();
  }
  stop = true;
  frames.join();
  runner.Drain();
  proxy.reset();
  std::printf("PASS events: %d events delivered across 3000 listen/cancel\n",
              messenger.sent_.load());
  return 0;
}

// Enqueues; the first enqueue from the platform thread first runs |hook|,
// which stands in for a WebRTC thread's event landing in that moment.
class HookRunner : public TaskRunner {
 public:
  void EnqueueTask(TaskClosure task) override {
    if (std::this_thread::get_id() == main_id && hook) {
      auto h = std::move(hook);
      hook = nullptr;
      h();
    }
    std::lock_guard<std::mutex> lock(mu_);
    tasks_.push_back(std::move(task));
  }
  void Drain() {
    std::vector<TaskClosure> tasks;
    {
      std::lock_guard<std::mutex> lock(mu_);
      tasks.swap(tasks_);
    }
    for (auto& task : tasks) {
      task();
    }
  }
  std::thread::id main_id = std::this_thread::get_id();
  std::function<void()> hook;

 private:
  std::mutex mu_;
  std::vector<TaskClosure> tasks_;
};

class RecordingMessenger : public flutter::BinaryMessenger {
 public:
  void Send(const std::string&,
            const uint8_t* m,
            size_t n,
            flutter::BinaryReply) const override {
    std::lock_guard<std::mutex> lock(mu_);
    sent.emplace_back(m, m + n);
  }
  void SetMessageHandler(const std::string& channel,
                         flutter::BinaryMessageHandler handler) override {
    if (handler) {
      handlers_[channel] = std::move(handler);
    } else {
      handlers_.erase(channel);
    }
  }
  void Call(const std::string& channel, const std::string& method) {
    auto encoded = flutter::StandardMethodCodec::GetInstance().EncodeMethodCall(
        flutter::MethodCall<EncodableValue>(method,
                                            std::make_unique<EncodableValue>()));
    handlers_.at(channel)(encoded->data(), encoded->size(),
                          [](const uint8_t*, size_t) {});
  }
  mutable std::mutex mu_;
  mutable std::vector<std::vector<uint8_t>> sent;

 private:
  std::map<std::string, flutter::BinaryMessageHandler> handlers_;
};

int RunOrder() {
  RecordingMessenger messenger;
  HookRunner runner;
  auto proxy = EventChannelProxy::Create(&messenger, &runner, "test/order");
  proxy->Success(EncodableValue(1));
  runner.hook = [&] {
    std::thread t([&] { proxy->Success(EncodableValue(2)); });
    t.join();
  };
  messenger.Call("test/order", "listen");
  runner.Drain();
  auto enc = [](int v) {
    EncodableValue ev(v);
    auto e = flutter::StandardMethodCodec::GetInstance().EncodeSuccessEnvelope(
        &ev);
    return std::vector<uint8_t>(e->begin(), e->end());
  };
  if (messenger.sent.size() != 2) {
    Fail("expected two events");
  }
  if (messenger.sent[0] != enc(1) || messenger.sent[1] != enc(2)) {
    Fail("order: the event sent after listen reached Dart BEFORE the queued "
         "one");
  }
  proxy.reset();
  std::printf("PASS order\n");
  return 0;
}

}  // namespace

// ---- the renderer manager over fake libwebrtc and a fake plugin base ------

// The few out-of-line libwebrtc and plugin symbols the renderer needs; the
// real ones live in libwebrtc and flutter_webrtc_base.cc. destroy() frees
// without clearing the pointer, as libwebrtc's src/base/portable.cc does.
namespace portable {
string::string() : m_dynamic(nullptr), m_length(0) { m_buf[0] = 0; }
void string::init(const char* str, size_t len) {
  m_length = len;
  if (len < PORTABLE_STRING_BUF_SIZE) {
    m_dynamic = nullptr;
    std::memcpy(m_buf, str, len);
    m_buf[len] = 0;
  } else {
    m_dynamic = new char[len + 1];
    std::memcpy(m_dynamic, str, len);
    m_dynamic[len] = 0;
  }
}
void string::destroy() { delete[] m_dynamic; }
string::~string() { destroy(); }
}  // namespace portable

namespace {
std::mutex g_streams_mutex;
std::map<std::string, libwebrtc::scoped_refptr<libwebrtc::RTCMediaStream>>
    g_streams;
}  // namespace

namespace flutter_webrtc_plugin {
HollowAudioOpQueue::~HollowAudioOpQueue() {}
FlutterWebRTCBase::FlutterWebRTCBase(BinaryMessenger* messenger,
                                     TextureRegistrar* textures,
                                     TaskRunner* task_runner)
    : messenger_(messenger), task_runner_(task_runner), textures_(textures) {}
FlutterWebRTCBase::~FlutterWebRTCBase() {}
scoped_refptr<RTCMediaTrack> FlutterWebRTCBase::MediaTrackForId(
    const std::string&) {
  return nullptr;
}
scoped_refptr<RTCMediaStream> FlutterWebRTCBase::MediaStreamForId(
    const std::string& id,
    std::string) {
  std::lock_guard<std::mutex> lock(g_streams_mutex);
  auto it = g_streams.find(id);
  return it == g_streams.end() ? nullptr : it->second;
}
// 1.8.0's base is polymorphic: its vtable names these, the renderer uses none.
void FlutterWebRTCBase::EnsureWebRTCInitialized(bool, bool, bool) {}
bool FlutterWebRTCBase::AddVideoProcessor(const std::string&,
                                          RTCVideoProcessor*) {
  return false;
}
bool FlutterWebRTCBase::RemoveVideoProcessor(const std::string&,
                                             RTCVideoProcessor*) {
  return false;
}
}  // namespace flutter_webrtc_plugin

namespace {

using flutter_webrtc_plugin::FlutterVideoRendererManager;
using flutter_webrtc_plugin::FlutterWebRTCBase;
using libwebrtc::RefCountedObject;
using libwebrtc::RTCVideoFrame;
using libwebrtc::RTCVideoRenderer;
using libwebrtc::scoped_refptr;
using Renderer = RTCVideoRenderer<scoped_refptr<RTCVideoFrame>>;

class FakeFrame : public RTCVideoFrame {
 public:
  FakeFrame(int w, int h) : w_(w), h_(h) {}
  scoped_refptr<RTCVideoFrame> Copy() override { return nullptr; }
  int width() const override { return w_; }
  int height() const override { return h_; }
  VideoRotation rotation() override { return kVideoRotation_0; }
  const uint8_t* DataY() const override { return nullptr; }
  const uint8_t* DataU() const override { return nullptr; }
  const uint8_t* DataV() const override { return nullptr; }
  int StrideY() const override { return 0; }
  int StrideU() const override { return 0; }
  int StrideV() const override { return 0; }
  int ConvertToARGB(Type, uint8_t* dst, int, int w, int h) override {
    std::memset(dst, 0x5a, size_t(w) * size_t(h) * 4);
    return 0;
  }

 private:
  int w_;
  int h_;
};

scoped_refptr<RTCVideoFrame> NewFrame(int w, int h) {
  return scoped_refptr<RTCVideoFrame>(new RefCountedObject<FakeFrame>(w, h));
}

// Delivers frames under the same lock RemoveRenderer takes, as libwebrtc's
// broadcaster does: after RemoveRenderer returns no frame is in flight.
class FakeTrack : public libwebrtc::RTCVideoTrack {
 public:
  explicit FakeTrack(std::string id) : id_(std::move(id)) {}
  void AddRenderer(Renderer* renderer) override {
    std::lock_guard<std::mutex> lock(mu_);
    renderer_ = renderer;
  }
  void RemoveRenderer(Renderer* renderer) override {
    std::lock_guard<std::mutex> lock(mu_);
    if (renderer_ == renderer) {
      renderer_ = nullptr;
    }
  }
  void SetContentHint(ContentHint) override {}
  RTCTrackState state() const override { return kLive; }
  const libwebrtc::string kind() const override { return "video"; }
  const libwebrtc::string id() const override { return id_; }
  bool enabled() const override { return true; }
  bool set_enabled(bool) override { return true; }
  void Deliver(scoped_refptr<RTCVideoFrame> frame) {
    std::lock_guard<std::mutex> lock(mu_);
    if (renderer_) {
      renderer_->OnFrame(frame);
    }
  }

 private:
  std::mutex mu_;
  Renderer* renderer_ = nullptr;
  std::string id_;
};

class FakeStream : public libwebrtc::RTCMediaStream {
 public:
  explicit FakeStream(scoped_refptr<libwebrtc::RTCVideoTrack> track)
      : track_(track) {}
  bool AddTrack(scoped_refptr<libwebrtc::RTCAudioTrack>) override {
    return false;
  }
  bool AddTrack(scoped_refptr<libwebrtc::RTCVideoTrack>) override {
    return false;
  }
  bool RemoveTrack(scoped_refptr<libwebrtc::RTCAudioTrack>) override {
    return false;
  }
  bool RemoveTrack(scoped_refptr<libwebrtc::RTCVideoTrack>) override {
    return false;
  }
  libwebrtc::vector<scoped_refptr<libwebrtc::RTCAudioTrack>> audio_tracks()
      override {
    return std::vector<scoped_refptr<libwebrtc::RTCAudioTrack>>();
  }
  libwebrtc::vector<scoped_refptr<libwebrtc::RTCVideoTrack>> video_tracks()
      override {
    return std::vector<scoped_refptr<libwebrtc::RTCVideoTrack>>{track_};
  }
  libwebrtc::vector<scoped_refptr<libwebrtc::RTCMediaTrack>> tracks()
      override {
    return std::vector<scoped_refptr<libwebrtc::RTCMediaTrack>>();
  }
  scoped_refptr<libwebrtc::RTCAudioTrack> FindAudioTrack(
      const libwebrtc::string) override {
    return nullptr;
  }
  scoped_refptr<libwebrtc::RTCVideoTrack> FindVideoTrack(
      const libwebrtc::string) override {
    return nullptr;
  }
  const libwebrtc::string label() override { return "stream"; }
  const libwebrtc::string id() override { return "stream"; }

 private:
  scoped_refptr<libwebrtc::RTCVideoTrack> track_;
};

struct Outcome {
  bool success = false;
  std::string error;
  EncodableValue value;
};

class FakeResult : public MethodResultProxy {
 public:
  explicit FakeResult(Outcome* outcome) : outcome_(outcome) {}
  void Success() override { outcome_->success = true; }
  void Success(const EncodableValue& result) override {
    outcome_->success = true;
    outcome_->value = result;
  }
  void Error(const std::string& code,
             const std::string&,
             const EncodableValue&) override {
    outcome_->error = code;
  }
  void Error(const std::string& code, const std::string&) override {
    outcome_->error = code;
  }
  void NotImplemented() override { outcome_->error = "not implemented"; }

 private:
  Outcome* outcome_;
};

// Records, per renderer event channel, the thread that tore it down: a
// renderer's destructor unregisters its channel's handler.
class RendererMessenger : public flutter::BinaryMessenger {
 public:
  void Send(const std::string&,
            const uint8_t*,
            size_t,
            flutter::BinaryReply) const override {}
  void SetMessageHandler(const std::string& channel,
                         flutter::BinaryMessageHandler handler) override {
    std::lock_guard<std::mutex> lock(mu_);
    if (handler) {
      live_.insert(channel);
    } else if (live_.erase(channel) > 0) {
      torn_down_[channel] = std::this_thread::get_id();
    }
  }
  bool TornDown(int64_t texture_id, std::thread::id* on) {
    std::lock_guard<std::mutex> lock(mu_);
    auto it = torn_down_.find("FlutterWebRTC/Texture" +
                              std::to_string(texture_id));
    if (it == torn_down_.end()) {
      return false;
    }
    if (on) {
      *on = it->second;
    }
    return true;
  }
  size_t TornDownCount() {
    std::lock_guard<std::mutex> lock(mu_);
    return torn_down_.size();
  }

 private:
  std::mutex mu_;
  std::set<std::string> live_;
  std::map<std::string, std::thread::id> torn_down_;
};

int64_t CreateRenderer(FlutterVideoRendererManager& manager) {
  Outcome outcome;
  manager.CreateVideoRendererTexture(std::make_unique<FakeResult>(&outcome));
  if (!outcome.success) {
    Fail("CreateVideoRendererTexture failed");
  }
  const auto& map = std::get<EncodableMap>(outcome.value);
  return std::get<int64_t>(map.at(EncodableValue("textureId")));
}

scoped_refptr<FakeTrack> Attach(FlutterVideoRendererManager& manager,
                                int64_t texture_id) {
  static std::atomic<int> next{0};
  std::string name = "stream" + std::to_string(next++);
  scoped_refptr<FakeTrack> track(new RefCountedObject<FakeTrack>(name));
  {
    std::lock_guard<std::mutex> lock(g_streams_mutex);
    g_streams[name] = scoped_refptr<libwebrtc::RTCMediaStream>(
        new RefCountedObject<FakeStream>(track));
  }
  manager.VideoRendererSetSrcObject(texture_id, name, "", "");
  return track;
}

Outcome Dispose(FlutterVideoRendererManager& manager, int64_t texture_id) {
  Outcome outcome;
  manager.VideoRendererDispose(texture_id,
                               std::make_unique<FakeResult>(&outcome));
  return outcome;
}

void ClearStreams() {
  std::lock_guard<std::mutex> lock(g_streams_mutex);
  g_streams.clear();
}

int RunRenderer() {
  FlTextureRegistrar* engine = NewFakeRegistrar();
  {
    flutter::TextureRegistrarImpl registrar(engine);
    RendererMessenger messenger;
    flutter_webrtc_plugin::TaskRunnerLinux runner;
    FlutterWebRTCBase base(&messenger, &registrar, &runner);
    FlutterVideoRendererManager manager(&base);
    const std::thread::id platform = std::this_thread::get_id();

    int64_t id = CreateRenderer(manager);
    auto track = Attach(manager, id);
    track->Deliver(NewFrame(1280, 720));
    FlTexture* texture = LookupTexture(engine, id);
    if (texture == nullptr) {
      Fail("the renderer's texture was never registered");
    }

    std::mutex mu;
    std::condition_variable cv;
    bool copied = false;
    bool disposed = false;
    std::atomic<bool> uploaded{false};
    std::atomic<bool> torn_down_before_upload{false};
    std::thread raster([&] {
      uint64_t sum = Populate(engine, id, [&] {
        std::unique_lock<std::mutex> lock(mu);
        copied = true;
        cv.notify_all();
        cv.wait(lock, [&] { return disposed; });
        torn_down_before_upload = messenger.TornDown(id, nullptr);
      });
      uploaded = sum > 7;
    });
    {
      std::unique_lock<std::mutex> lock(mu);
      cv.wait(lock, [&] { return copied; });
    }
    Outcome outcome = Dispose(manager, id);
    if (!outcome.success) {
      Fail("VideoRendererDispose failed");
    }
    // Between dispose and the release the engine still holds the texture
    // object; a disposed renderer must hand out nothing more.
    const uint8_t* again = nullptr;
    uint32_t w = 0;
    uint32_t h = 0;
    FL_PIXEL_BUFFER_TEXTURE_GET_CLASS(texture)->copy_pixels(
        reinterpret_cast<FlPixelBufferTexture*>(texture), &again, &w, &h,
        nullptr);
    if (again != nullptr) {
      Fail("a disposed renderer handed out its last frame again");
    }
    {
      std::lock_guard<std::mutex> lock(mu);
      disposed = true;
    }
    cv.notify_all();
    raster.join();
    if (!uploaded) {
      Fail("the raster thread uploaded nothing");
    }
    // Dispose closes the event channel at once, while the texture id is still
    // this renderer's (1.8.0); the renderer and its pixels live on until the
    // engine releases the texture. Under ASan an early free fails the copy above.
    if (!torn_down_before_upload) {
      Fail("dispose left the event channel open until the texture's release");
    }
    SpinMainLoop(2500);
    std::thread::id on;
    if (!messenger.TornDown(id, &on)) {
      Fail("the disposed renderer was never released");
    }
    if (on != platform) {
      Fail("the renderer was released off the platform thread");
    }
    if (!Dispose(manager, id).error.size()) {
      Fail("a second dispose of a released renderer succeeded");
    }
    track = nullptr;
    ClearStreams();
  }
  FreeFakeRegistrar(engine);
  std::printf("PASS renderer: outlived the copy, no frame after dispose, "
              "released on the platform thread\n");
  return 0;
}

// The Windows engine's contract: textures are looked up without a reference
// and copied on the raster thread, and UnregisterTexture's callback runs on
// that same raster thread once the texture is gone from its table.
class WindowsStyleRegistrar : public flutter::TextureRegistrar {
 public:
  WindowsStyleRegistrar() : raster_([this] { Loop(); }) {}
  ~WindowsStyleRegistrar() {
    {
      std::lock_guard<std::mutex> lock(mu_);
      stop_ = true;
    }
    cv_.notify_all();
    raster_.join();
  }
  int64_t RegisterTexture(flutter::TextureVariant* texture) override {
    std::lock_guard<std::mutex> lock(mu_);
    textures_[++next_id_] = texture;
    return next_id_;
  }
  bool MarkTextureFrameAvailable(int64_t) override { return true; }
  bool UnregisterTexture(int64_t texture_id) override {
    std::lock_guard<std::mutex> lock(mu_);
    return textures_.erase(texture_id) > 0;
  }
  void UnregisterTexture(int64_t texture_id,
                         std::function<void()> callback) override {
    std::lock_guard<std::mutex> lock(mu_);
    tasks_.push_back([this, texture_id, callback = std::move(callback)] {
      {
        std::lock_guard<std::mutex> lock(mu_);
        textures_.erase(texture_id);
      }
      if (callback) {
        callback();
      }
    });
    cv_.notify_all();
  }
  void Hold(bool hold) {
    {
      std::lock_guard<std::mutex> lock(mu_);
      held_ = hold;
    }
    cv_.notify_all();
  }
  void WaitIdle() {
    std::unique_lock<std::mutex> lock(mu_);
    idle_cv_.wait(lock, [this] { return tasks_.empty() && !busy_; });
  }
  // One raster frame: CopyPixelBuffer, then the engine reads the struct it
  // returned (size, then the pixels) after |between|.
  uint64_t Copy(int64_t texture_id, const std::function<void()>& between) {
    flutter::TextureVariant* texture = nullptr;
    {
      std::lock_guard<std::mutex> lock(mu_);
      auto it = textures_.find(texture_id);
      if (it != textures_.end()) {
        texture = it->second;
      }
    }
    if (texture == nullptr) {
      return 0;
    }
    const FlutterDesktopPixelBuffer* buffer =
        std::get<flutter::PixelBufferTexture>(*texture).CopyPixelBuffer(0, 0);
    if (between) {
      between();
    }
    if (buffer == nullptr) {
      return 0;
    }
    uint64_t sum = buffer->width + buffer->height;
    for (size_t i = 0; buffer->buffer && i < buffer->width * buffer->height * 4;
         i += 4096) {
      sum += buffer->buffer[i];
    }
    return sum;
  }

 private:
  void Loop() {
    std::unique_lock<std::mutex> lock(mu_);
    for (;;) {
      cv_.wait(lock, [this] { return stop_ || (!held_ && !tasks_.empty()); });
      if (stop_ && (held_ || tasks_.empty())) {
        return;
      }
      auto task = std::move(tasks_.front());
      tasks_.pop_front();
      busy_ = true;
      lock.unlock();
      task();
      lock.lock();
      busy_ = false;
      idle_cv_.notify_all();
    }
  }

  std::mutex mu_;
  std::condition_variable cv_;
  std::condition_variable idle_cv_;
  std::map<int64_t, flutter::TextureVariant*> textures_;
  std::deque<std::function<void()>> tasks_;
  int64_t next_id_ = 0;
  bool held_ = false;
  bool busy_ = false;
  bool stop_ = false;
  std::thread raster_;
};

int RunFirstFrame() {
  WindowsStyleRegistrar registrar;
  RendererMessenger messenger;
  QueueRunner runner;
  FlutterWebRTCBase base(&messenger, &registrar, &runner);
  {
    FlutterVideoRendererManager manager(&base);
    int64_t id = CreateRenderer(manager);
    auto first = Attach(manager, id);
    first->Deliver(NewFrame(640, 360));
    scoped_refptr<FakeTrack> second;
    uint64_t sum = registrar.Copy(id, [&] {
      // The share's track is swapped (a new watch, a re-share) while the
      // engine holds the struct; the new track's first frame lands now.
      second = Attach(manager, id);
      second->Deliver(NewFrame(640, 360));
    });
    if (sum == 0) {
      Fail("the engine copied nothing");
    }
    if (!Dispose(manager, id).success) {
      Fail("VideoRendererDispose failed");
    }
    registrar.WaitIdle();
    runner.Drain();
    first = nullptr;
    second = nullptr;
  }
  ClearStreams();
  std::printf("PASS firstframe: the pixel buffer struct survived a new "
              "track's first frame\n");
  return 0;
}

int RunWindowsRenderer() {
  WindowsStyleRegistrar registrar;
  RendererMessenger messenger;
  QueueRunner runner;
  FlutterWebRTCBase base(&messenger, &registrar, &runner);
  const std::thread::id platform = std::this_thread::get_id();
  size_t created = 0;
  {
    FlutterVideoRendererManager manager(&base);

    // Dart's dispose can run twice before the first one's callback does.
    registrar.Hold(true);
    int64_t twice = CreateRenderer(manager);
    ++created;
    if (!Dispose(manager, twice).success) {
      Fail("the first dispose failed");
    }
    if (Dispose(manager, twice).success) {
      Fail("a second dispose before the callback found the renderer again");
    }
    registrar.Hold(false);
    registrar.WaitIdle();
    runner.Drain();

    // Renderer churn (a peer toggling its camera or share) while the raster
    // thread runs earlier disposals' callbacks.
    std::vector<int64_t> live;
    for (int i = 0; i < 1500; ++i) {
      live.push_back(CreateRenderer(manager));
      ++created;
      if (live.size() > 3) {
        if (!Dispose(manager, live.front()).success) {
          Fail("a dispose during churn failed");
        }
        live.erase(live.begin());
      }
      runner.Drain();
    }
    for (int64_t id : live) {
      if (!Dispose(manager, id).success) {
        Fail("a final dispose failed");
      }
    }
    registrar.WaitIdle();
    runner.Drain();
    if (messenger.TornDownCount() != created) {
      Fail("a disposed renderer was never released");
    }
    for (int64_t id = 1; id <= static_cast<int64_t>(created); ++id) {
      std::thread::id on;
      if (!messenger.TornDown(id, &on)) {
        Fail("a renderer's channel was never torn down");
      }
      if (on != platform) {
        Fail("a renderer was released on the raster thread");
      }
    }
  }
  std::printf("PASS winrenderer: %zu renderers, double dispose refused, all "
              "released on the platform thread\n",
              created);
  return 0;
}

// The deadlock chain: a task on the platform thread waits for a WebRTC thread
// that is enqueueing a task. And a task that enqueues runs before its own.
int RunRunner() {
  std::atomic<bool> finished{false};
  std::thread watchdog([&] {
    for (int i = 0; i < 100 && !finished; ++i) {
      std::this_thread::sleep_for(std::chrono::milliseconds(50));
    }
    if (!finished) {
      std::fprintf(stderr, "FAIL: the task runner deadlocked\n");
      std::_Exit(1);
    }
  });
  auto* runner = new flutter_webrtc_plugin::TaskRunnerLinux();
  std::vector<std::string> order;
  std::mutex order_mu;
  auto note = [&](const char* what) {
    std::lock_guard<std::mutex> lock(order_mu);
    order.push_back(what);
  };

  bool reached = false;
  runner->EnqueueTask([&] {
    std::mutex mu;
    std::condition_variable cv;
    bool enqueued = false;
    std::thread webrtc([&] {
      runner->EnqueueTask([&] { note("from-webrtc"); });
      std::lock_guard<std::mutex> lock(mu);
      enqueued = true;
      cv.notify_all();
    });
    {
      std::unique_lock<std::mutex> lock(mu);
      reached = cv.wait_for(lock, std::chrono::seconds(2),
                            [&] { return enqueued; });
    }
    if (!reached) {
      std::fprintf(stderr,
                   "FAIL: a task waiting on a thread that enqueues blocked "
                   "it on the runner's lock\n");
      std::_Exit(1);
    }
    webrtc.join();
  });

  runner->EnqueueTask([&] {
    note("a-start");
    runner->EnqueueTask([&] { note("b"); });
    runner->EnqueueTask([&] { note("c"); });
    note("a-end");
  });
  SpinMainLoop(200);
  finished = true;
  watchdog.join();

  const std::vector<std::string> want = {"from-webrtc", "a-start", "a-end",
                                         "b", "c"};
  if (order != want) {
    std::string got;
    for (auto& o : order) {
      got += o + " ";
    }
    std::fprintf(stderr, "got: %s\n", got.c_str());
    Fail("tasks ran out of order or nested inside the task that queued them");
  }
  delete runner;
  std::printf("PASS runner: no lock held while a task runs, FIFO kept\n");
  return 0;
}

}  // namespace

// portable::vector (third_party/libwebrtc/include/base/portable.h) frees each
// array it made or took exactly once, and destroys each element exactly once,
// on every construct, copy, assign, move and clear path.
struct Counted {
  static int live;
  static int arrays;
  int v = 0;
  Counted() { ++live; }
  Counted(const Counted& o) : v(o.v) { ++live; }
  Counted& operator=(const Counted& o) = default;
  ~Counted() { --live; }
  static void* operator new[](size_t n) {
    ++arrays;
    return ::operator new[](n);
  }
  static void operator delete[](void* p) {
    --arrays;
    ::operator delete[](p);
  }
};
int Counted::live = 0;
int Counted::arrays = 0;

// An element whose assignment throws on the countdown-th call.
struct Thrower {
  static int live;
  static int arrays;
  static int countdown;
  int v = 0;
  Thrower() { ++live; }
  Thrower(const Thrower& o) : v(o.v) { ++live; }
  Thrower& operator=(const Thrower& o) {
    if (countdown > 0 && --countdown == 0) {
      throw std::runtime_error("element assignment");
    }
    v = o.v;
    return *this;
  }
  ~Thrower() { --live; }
  static void* operator new[](size_t n) {
    ++arrays;
    return ::operator new[](n);
  }
  static void operator delete[](void* p) {
    --arrays;
    ::operator delete[](p);
  }
};
int Thrower::live = 0;
int Thrower::arrays = 0;
int Thrower::countdown = 0;

int RunVector() {
  int failed = 0;
  auto check = [&](bool ok, const char* what) {
    if (!ok) {
      std::fprintf(stderr, "FAIL: vector: %s\n", what);
      ++failed;
    }
  };
  using CV = portable::vector<Counted>;
  auto make = [](size_t n) {
    std::vector<Counted> v(n);
    for (size_t i = 0; i < n; ++i) v[i].v = static_cast<int>(i + 1);
    return CV(v);
  };
  {
    CV empty;
    CV three = make(3);
    CV copy(three);
    check(copy.size() == 3 && copy[2].v == 3, "copy");
    CV small = make(1);
    small = three;  // grows
    check(small.size() == 3 && small[1].v == 2, "grow assign");
    three = make(2);  // shrinks
    check(three.size() == 2 && three[1].v == 2, "shrink assign");
    copy = empty;  // empties
    check(copy.size() == 0, "empty assign");
    CV& alias = small;
    small = alias;  // self
    check(small.size() == 3 && small[2].v == 3, "self assign");
    CV moved(small.move());
    check(moved.size() == 3 && small.size() == 0, "move ctor");
    CV target = make(4);
    target = moved.move();
    check(target.size() == 3 && moved.size() == 0, "move assign");
    target = target.move();  // self move
    check(target.size() == 3, "self move");
    three.clear();
    check(three.size() == 0, "clear");
    three = target;  // reuse after clear
    CV adopted(new Counted[2], size_t{2});
    CV from_converter(std::vector<int>{7, 8}, [](int x) {
      Counted c;
      c.v = x;
      return c;
    });
    check(from_converter[1].v == 8, "converter");
  }
  check(Counted::live == 0, "an element leaked or died twice");
  check(Counted::arrays == 0, "an array leaked or was freed twice");

  // A throw while a fresh array is filled frees that array, and a throwing
  // copy assignment leaves its target as it was.
  using TV = portable::vector<Thrower>;
  int throws = 0;
  {
    std::vector<Thrower> three(3);
    for (size_t i = 0; i < three.size(); ++i) three[i].v = static_cast<int>(i);
    TV a(three);
    TV b(std::vector<Thrower>(1));
    b[0].v = 9;
    Thrower::countdown = 2;
    try {
      b = a;
    } catch (const std::runtime_error&) {
      ++throws;
    }
    check(b.size() == 1 && b[0].v == 9, "a throwing copy assignment changed its target");
    Thrower::countdown = 2;
    try {
      TV c(a);
    } catch (const std::runtime_error&) {
      ++throws;
    }
    Thrower::countdown = 2;
    try {
      TV d(three);
    } catch (const std::runtime_error&) {
      ++throws;
    }
    try {
      TV e(std::vector<int>{1, 2, 3}, [](int x) {
        if (x == 2) throw std::runtime_error("converter");
        Thrower t;
        t.v = x;
        return t;
      });
    } catch (const std::runtime_error&) {
      ++throws;
    }
    try {
      auto key = [](int k) { return k; };
      auto value = [](int x) {
        if (x == 2) throw std::runtime_error("converter");
        Thrower t;
        t.v = x;
        return t;
      };
      portable::map<int, Thrower> m(std::map<int, int>{{1, 1}, {2, 2}}, key,
                                    value);
    } catch (const std::runtime_error&) {
      ++throws;
    }
    Thrower::countdown = 0;
  }
  check(throws == 5, "an element assignment or converter did not throw");
  check(Thrower::live == 0, "a throw left elements alive (array leaked)");
  check(Thrower::arrays == 0, "a throw leaked an array");
  if (failed) return 1;
  std::printf("PASS vector: every array and element freed exactly once\n");
  return 0;
}

// portable::string assignment, self-assignment included, copies the text and
// never reads a buffer it freed (ASan reports a use after free otherwise).
int RunString() {
  int failed = 0;
  auto check = [&](bool ok, const char* what) {
    if (!ok) {
      std::fprintf(stderr, "FAIL: string: %s\n", what);
      ++failed;
    }
  };
  const std::string long_text(100, 'x');
  portable::string heap(long_text);
  portable::string& heap_alias = heap;
  heap = heap_alias;
  check(heap.std_string() == long_text, "self-assignment of a heap string");
  portable::string short_one("short");
  portable::string& short_alias = short_one;
  short_one = short_alias;
  check(short_one.std_string() == "short", "self-assignment of a short string");
  portable::string other("y");
  other = heap;
  check(other.std_string() == long_text, "a heap string over a short one");
  heap = short_one;
  check(heap.std_string() == "short", "a short string over a heap one");
  other = std::string(60, 'z');
  check(other.std_string() == std::string(60, 'z'), "a std::string over a heap one");
  if (failed) return 1;
  std::printf("PASS string: assignment and self-assignment keep the text\n");
  return 0;
}

int main(int argc, char** argv) {
  const std::string mode = argc > 1 ? argv[1] : "";
  if (mode == "race") {
    return RunRace();
  }
  if (mode == "lifetime") {
    return RunLifetime();
  }
  if (mode == "events") {
    return RunEvents();
  }
  if (mode == "order") {
    return RunOrder();
  }
  if (mode == "renderer") {
    return RunRenderer();
  }
  if (mode == "firstframe") {
    return RunFirstFrame();
  }
  if (mode == "winrenderer") {
    return RunWindowsRenderer();
  }
  if (mode == "runner") {
    return RunRunner();
  }
  if (mode == "vector") {
    return RunVector();
  }
  if (mode == "string") {
    return RunString();
  }
  std::fprintf(stderr,
               "usage: %s race|lifetime|events|order|renderer|firstframe|"
               "winrenderer|runner|vector|string\n",
               argv[0]);
  return 2;
}
