#include "task_runner_linux.h"

#include <glib.h>

namespace flutter_webrtc_plugin {

void TaskRunnerLinux::EnqueueTask(TaskClosure task) {
  {
    std::lock_guard<std::mutex> lock(tasks_mutex_);
    tasks_.push(std::move(task));
  }

  GMainContext* context = g_main_context_default();
  if (context) {
    g_main_context_invoke(
        context,
        [](gpointer user_data) -> gboolean {
          static_cast<TaskRunnerLinux*>(user_data)->RunTasks();
          return G_SOURCE_REMOVE;
        },
        this);
  }
}

void TaskRunnerLinux::RunTasks() {
  std::unique_lock<std::mutex> lock(tasks_mutex_);
  // A task that enqueues another runs this again inline (the platform thread
  // owns the main context); the outer loop takes it, in order, after the
  // current task returns.
  if (running_) {
    return;
  }
  running_ = true;
  while (!tasks_.empty()) {
    TaskClosure task = std::move(tasks_.front());
    tasks_.pop();
    // HOLLOW (#166): never run a task holding the lock. A task can block on
    // a WebRTC thread (a track's destruction waits for signaling, which waits
    // for capture) that is itself enqueueing a task here.
    lock.unlock();
    task();
    lock.lock();
  }
  running_ = false;
}

}  // namespace flutter_webrtc_plugin
