#pragma once
// One persistent worker that drains a bounded job queue off the event loop.
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <deque>
#include <mutex>
#include <thread>

template <typename Job>
class PushQueue {
public:
    using Deliver = void (*)(const Job&);

    PushQueue(size_t max_jobs, Deliver deliver) : max_jobs_(max_jobs), deliver_(deliver) {}

    // Past max_jobs the oldest job goes: a push is best-effort, the message
    // itself is already buffered.
    void enqueue(Job job) {
        bool expected = false;
        if (started_.compare_exchange_strong(expected, true)) {
            std::thread(&PushQueue::run, shared_, deliver_).detach();
        }
        {
            std::lock_guard<std::mutex> lock(shared_->mtx);
            if (shared_->jobs.size() >= max_jobs_) shared_->jobs.pop_front();
            shared_->jobs.push_back(std::move(job));
        }
        shared_->cv.notify_one();
    }

    // Waits up to `within` until every queued job was delivered: a process about to exit
    // would otherwise take them down with its detached worker. False when time ran out.
    bool drain(std::chrono::milliseconds within) {
        std::unique_lock<std::mutex> lock(shared_->mtx);
        return shared_->idle.wait_for(lock, within, [this] { return shared_->jobs.empty() && !shared_->busy; });
    }

private:
    struct Shared {
        std::mutex mtx;
        std::condition_variable cv;
        std::condition_variable idle;
        std::deque<Job> jobs;
        bool busy = false;
    };

    static void run(Shared* s, Deliver deliver) {
        for (;;) {
            Job job;
            {
                std::unique_lock<std::mutex> lock(s->mtx);
                s->cv.wait(lock, [s] { return !s->jobs.empty(); });
                job = std::move(s->jobs.front());
                s->jobs.pop_front();
                s->busy = true;
            }
            deliver(job);
            {
                std::lock_guard<std::mutex> lock(s->mtx);
                s->busy = false;
            }
            s->idle.notify_all();
        }
    }

    size_t max_jobs_;
    Deliver deliver_;
    std::atomic<bool> started_{false};
    // Never freed: the detached worker still waits on it when exit() runs the
    // static destructors, and glibc blocks forever destroying a condition
    // variable that has a waiter (every relay stop after a push hung until
    // systemd's SIGKILL, 90 s later).
    Shared* shared_ = new Shared;
};
