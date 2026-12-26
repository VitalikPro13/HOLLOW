#include "flutter_common.h"
#include "task_runner.h"

#include <memory>
#include <mutex>

#if defined(_WIN32)
#include <flutter_messenger.h>
#endif

// See SetEventChannelHostMessenger() in flutter_common.h. Only ever written
// from plugin registration, which happens on the platform thread before any
// event channel exists.
static void* g_host_messenger = nullptr;

void SetEventChannelHostMessenger(void* messenger_ref) {
  g_host_messenger = messenger_ref;
}

class MethodCallProxyImpl : public MethodCallProxy {
 public:
  explicit MethodCallProxyImpl(const MethodCall& method_call)
      : method_call_(method_call) {}

  ~MethodCallProxyImpl() {}

  // The name of the method being called.

  const std::string& method_name() const override {
    return method_call_.method_name();
  }

  // The arguments to the method call, or NULL if there are none.
  const EncodableValue* arguments() const override {
    return method_call_.arguments();
  }

 private:
  const MethodCall& method_call_;
};

std::unique_ptr<MethodCallProxy> MethodCallProxy::Create(
    const MethodCall& call) {
  return std::make_unique<MethodCallProxyImpl>(call);
}

class MethodResultProxyImpl : public MethodResultProxy {
 public:
  MethodResultProxyImpl(std::unique_ptr<MethodResult> method_result,
                        TaskRunner* task_runner)
      : method_result_(std::move(method_result)), task_runner_(task_runner) {}
  ~MethodResultProxyImpl() {}

  void Success() override {
    if (!method_result_)
      return;
    if (task_runner_) {
      std::shared_ptr<MethodResult> result(std::move(method_result_));
      task_runner_->EnqueueTask([result]() { result->Success(); });
    } else {
      method_result_->Success();
    }
  }

  void Success(const EncodableValue& val) override {
    if (!method_result_)
      return;
    if (task_runner_) {
      std::shared_ptr<MethodResult> result(std::move(method_result_));
      task_runner_->EnqueueTask([result, val]() { result->Success(val); });
    } else {
      method_result_->Success(val);
    }
  }

  void Error(const std::string& error_code,
             const std::string& error_message,
             const EncodableValue& error_details) override {
    if (!method_result_)
      return;
    if (task_runner_) {
      std::shared_ptr<MethodResult> result(std::move(method_result_));
      task_runner_->EnqueueTask(
          [result, error_code, error_message, error_details]() {
            result->Error(error_code, error_message, error_details);
          });
    } else {
      method_result_->Error(error_code, error_message, error_details);
    }
  }

  void Error(const std::string& error_code,
             const std::string& error_message = "") override {
    if (!method_result_)
      return;
    if (task_runner_) {
      std::shared_ptr<MethodResult> result(std::move(method_result_));
      task_runner_->EnqueueTask([result, error_code, error_message]() {
        result->Error(error_code, error_message);
      });
    } else {
      method_result_->Error(error_code, error_message);
    }
  }

  void NotImplemented() override {
    if (!method_result_)
      return;
    if (task_runner_) {
      std::shared_ptr<MethodResult> result(std::move(method_result_));
      task_runner_->EnqueueTask([result]() { result->NotImplemented(); });
    } else {
      method_result_->NotImplemented();
    }
  }

 private:
  std::unique_ptr<MethodResult> method_result_;
  TaskRunner* task_runner_;
};

std::unique_ptr<MethodResultProxy> MethodResultProxy::Create(
    std::unique_ptr<MethodResult> method_result,
    TaskRunner* task_runner) {
  return std::make_unique<MethodResultProxyImpl>(std::move(method_result),
                                                 task_runner);
}

// Shared state for the EventChannel stream handler. The on_listen/on_cancel
// lambdas registered with Flutter's EventChannel can be invoked ASYNCHRONOUSLY
// by the BinaryMessenger AFTER the owning EventChannelProxyImpl has been
// destroyed (rapid PeerConnection create/destroy churn — valgrind caught a
// 1-byte "Invalid write" in OnCancelInternal writing on_listen_called_ into a
// freed proxy, which smashed an adjacent heap chunk -> "corrupted size vs
// prev_size"). Holding the state in a shared_ptr that the lambdas capture by
// value means a late callback writes into still-live state instead of freed
// memory. The proxy resets the handler in its destructor so callbacks stop
// promptly, but this is the load-bearing safety net.
struct EventChannelState {
  // HOLLOW (#166): Success runs on WebRTC threads (a renderer's frame size
  // event, every resize of a shared window) while listen and cancel run on
  // the platform thread; an unguarded `sink` read raced its reset.
  std::mutex mutex;
  std::shared_ptr<flutter::EventSink<flutter::EncodableValue>> sink;
  std::list<EncodableValue> event_queue;
  bool on_listen_called = false;
  // Set while listen hands the queued events to the sink outside `mutex`; an
  // event arriving then joins the queue, else it could reach Dart first.
  bool draining = false;
  TaskRunner* task_runner = nullptr;

  // Called without `mutex`: EnqueueTask may run queued tasks inline.
  void PostEvent(const std::weak_ptr<EventSink>& weak_sink,
                 const EncodableValue& event) {
    if (task_runner) {
      task_runner->EnqueueTask([weak_sink, event]() {
        auto s = weak_sink.lock();
        if (s) {
          s->Success(event);
        }
      });
    } else if (auto s = weak_sink.lock()) {
      s->Success(event);
    }
  }
};

class EventChannelProxyImpl : public EventChannelProxy {
  public:
   EventChannelProxyImpl(BinaryMessenger* messenger,
                         TaskRunner* task_runner,
                         const std::string& channelName)
       : channel_(std::make_unique<EventChannel>(
             messenger,
             channelName,
             &flutter::StandardMethodCodec::GetInstance())),
         state_(std::make_shared<EventChannelState>()) {
     state_->task_runner = task_runner;
#if defined(_WIN32)
     // Each proxy keeps its own reference so that the handle outlives the
     // engine it belongs to and the Release() below stays balanced.
     if (g_host_messenger) {
       host_messenger_ = FlutterDesktopMessengerAddRef(
           static_cast<FlutterDesktopMessengerRef>(g_host_messenger));
     }
#endif
   }

   void Register() override {
     std::shared_ptr<EventChannelState> state = state_;
     auto handler = std::make_unique<
         flutter::StreamHandlerFunctions<EncodableValue>>(
         [state](const EncodableValue* arguments,
             std::unique_ptr<flutter::EventSink<EncodableValue>>&& events)
             -> std::unique_ptr<flutter::StreamHandlerError<EncodableValue>> {
           std::unique_lock<std::mutex> lock(state->mutex);
           state->sink = std::move(events);
           state->on_listen_called = true;
           state->draining = true;
           while (state->on_listen_called && !state->event_queue.empty()) {
             std::list<EncodableValue> queued;
             queued.swap(state->event_queue);
             std::weak_ptr<EventSink> sink = state->sink;
             lock.unlock();
             for (auto& event : queued) {
               state->PostEvent(sink, event);
             }
             lock.lock();
           }
           state->draining = false;
           return nullptr;
         },
         [state](const EncodableValue* arguments)
             -> std::unique_ptr<flutter::StreamHandlerError<EncodableValue>> {
           std::lock_guard<std::mutex> lock(state->mutex);
           state->on_listen_called = false;
           state->draining = false;
           state->sink = nullptr;
           return nullptr;
         });

     channel_->SetStreamHandler(std::move(handler));
     registered_ = true;
   }

   virtual ~EventChannelProxyImpl() {
     // Explicitly unregister the stream handler WHILE the channel is still alive
     // so Flutter's EventChannel detaches its BinaryMessenger message handler in
     // an orderly way, then destroy the channel. The shared_ptr state outlives
     // any in-flight callback regardless. On Windows only while the messenger
     // still references a running engine: during engine teardown
     // (PluginRegistrar::ClearPlugins) SetStreamHandler reaches the detached
     // engine (upstream #2152), and the registration dies with it anyway.
     if (registered_) {
#if defined(_WIN32)
       if (host_messenger_) {
         FlutterDesktopMessengerLock(host_messenger_);
         if (FlutterDesktopMessengerIsAvailable(host_messenger_)) {
           channel_->SetStreamHandler(nullptr);
         }
         FlutterDesktopMessengerUnlock(host_messenger_);
       } else {
         channel_->SetStreamHandler(nullptr);
       }
#else
       channel_->SetStreamHandler(nullptr);
#endif
     }
     channel_.reset();
#if defined(_WIN32)
     if (host_messenger_) {
       FlutterDesktopMessengerRelease(host_messenger_);
     }
#endif
   }

   void Success(const EncodableValue& event, bool cache_event = true) override {
     std::weak_ptr<EventSink> sink;
     {
       std::lock_guard<std::mutex> lock(state_->mutex);
       if (state_->draining) {
         state_->event_queue.push_back(event);
         return;
       }
       if (!state_->on_listen_called) {
         if (cache_event) {
           state_->event_queue.push_back(event);
         }
         return;
       }
       sink = state_->sink;
     }
     state_->PostEvent(sink, event);
   }

  private:
   std::unique_ptr<EventChannel> channel_;
   std::shared_ptr<EventChannelState> state_;
   bool registered_ = false;
#if defined(_WIN32)
   FlutterDesktopMessengerRef host_messenger_ = nullptr;
#endif
 };

std::unique_ptr<EventChannelProxy> EventChannelProxy::Create(
    BinaryMessenger* messenger,
    TaskRunner* task_runner,
    const std::string& channelName) {
  auto proxy = CreateUnregistered(messenger, task_runner, channelName);
  proxy->Register();
  return proxy;
}

std::unique_ptr<EventChannelProxy> EventChannelProxy::CreateUnregistered(
    BinaryMessenger* messenger,
    TaskRunner* task_runner,
    const std::string& channelName) {
  return std::make_unique<EventChannelProxyImpl>(messenger, task_runner, channelName);
}