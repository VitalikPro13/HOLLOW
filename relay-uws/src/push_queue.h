#pragma once
// The push jobs on their way to the sidecar, posted by a few persistent workers off the
// event loop. Bounded, and fair by address share (fair_share.h says why a share): shares
// take turns, and a full queue drops the oldest job of the share holding the most, so a
// burst or a stalling endpoint of one address costs the others a turn and never their job.
#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <mutex>
#include <set>
#include <system_error>
#include <thread>
#include <unordered_map>
#include <utility>

template <typename Job>
class PushQueue {
public:
    using Deliver = void (*)(const Job&);

    PushQueue(size_t max_jobs, Deliver deliver, size_t workers = 1) : deliver_(deliver) {
        shared_->max_jobs = max_jobs;
        shared_->workers = workers;
    }

    void enqueue(Job job, uint64_t share = 0) { add(shared_->line, std::move(job), share); }

    // A job every ordinary one goes before, bounded on its own (a stopping relay's held
    // channel pushes, behind its DM wakes).
    void enqueue_last(Job job, uint64_t share = 0) { add(shared_->last, std::move(job), share); }

    // The process is about to end: what is queued and what follows goes out over `workers`
    // at once, up to `max_jobs` in each line.
    void stop(size_t workers, size_t max_jobs) {
        std::lock_guard<std::mutex> lock(shared_->mtx);
        shared_->workers = workers;
        shared_->max_jobs = max_jobs;
        staff();
    }

    // Waits up to `within` until every queued job was delivered: a process about to exit
    // would otherwise take them down with its detached workers. False when time ran out;
    // no job starts after that, since exit() takes the statics a delivery uses.
    bool drain(std::chrono::milliseconds within) {
        std::unique_lock<std::mutex> lock(shared_->mtx);
        shared_->closed = false;
        shared_->cv.notify_all();
        const bool done = shared_->idle.wait_for(lock, within, [this] { return shared_->empty() && shared_->busy == 0; });
        shared_->closed = !done;
        return done;
    }

private:
    class Line {
    public:
        size_t size() const { return size_; }
        void push(Job job, uint64_t share) {
            auto& q = of_[share];
            if (q.empty()) {
                turns_.push_back(share);
            } else {
                by_count_.erase({q.size(), share});
            }
            q.push_back(std::move(job));
            by_count_.insert({q.size(), share});
            size_++;
        }
        Job pop() {
            const uint64_t share = turns_.front();
            turns_.pop_front();
            Job job = take(share);
            if (of_.count(share)) turns_.push_back(share);
            return job;
        }
        void shed() {
            const uint64_t share = by_count_.rbegin()->second;
            take(share);
            if (!of_.count(share)) turns_.erase(std::find(turns_.begin(), turns_.end(), share));
        }

    private:
        Job take(uint64_t share) {
            auto it = of_.find(share);
            by_count_.erase({it->second.size(), share});
            Job job = std::move(it->second.front());
            it->second.pop_front();
            if (it->second.empty()) {
                of_.erase(it);
            } else {
                by_count_.insert({it->second.size(), share});
            }
            size_--;
            return job;
        }

        std::unordered_map<uint64_t, std::deque<Job>> of_;
        // Every share holding a job, once, in the order of their turns.
        std::deque<uint64_t> turns_;
        std::set<std::pair<size_t, uint64_t>> by_count_;
        size_t size_ = 0;
    };

    struct Shared {
        std::mutex mtx;
        std::condition_variable cv;
        std::condition_variable idle;
        Line line;
        Line last;
        size_t max_jobs = 0;
        size_t workers = 1;
        size_t running = 0;
        size_t busy = 0;
        bool closed = false;
        bool empty() const { return line.size() + last.size() == 0; }
    };

    void add(Line& line, Job job, uint64_t share) {
        {
            std::lock_guard<std::mutex> lock(shared_->mtx);
            line.push(std::move(job), share);
            if (line.size() > shared_->max_jobs) line.shed();
            staff();
        }
        shared_->cv.notify_one();
    }

    // Under the lock: a worker for every job none is free for. A box that gives no thread
    // keeps the workers it has, and the next job asks again.
    void staff() {
        Shared& s = *shared_;
        while (s.running < s.workers && s.running - s.busy < s.line.size() + s.last.size()) {
            try {
                std::thread(&PushQueue::run, shared_, deliver_).detach();
            } catch (const std::system_error&) {
                return;
            }
            s.running++;
        }
    }

    static void run(Shared* s, Deliver deliver) {
        std::unique_lock<std::mutex> lock(s->mtx);
        for (;;) {
            s->cv.wait(lock, [s] { return !s->closed && !s->empty(); });
            {
                const Job job = s->line.size() ? s->line.pop() : s->last.pop();
                s->busy++;
                lock.unlock();
                deliver(job);
            }
            lock.lock();
            s->busy--;
            if (s->empty() && s->busy == 0) s->idle.notify_all();
        }
    }

    Deliver deliver_;
    // Never freed: the detached workers still wait on it when exit() runs the
    // static destructors, and glibc blocks forever destroying a condition
    // variable that has a waiter (every relay stop after a push hung until
    // systemd's SIGKILL, 90 s later).
    Shared* shared_ = new Shared;
};
