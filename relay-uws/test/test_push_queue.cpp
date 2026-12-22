// Unit tests for the push worker queue (src/push_queue.h): shares take turns and a full
// queue drops only the heaviest one's jobs; a stop loses none; jobs reach the worker
// in order, a full queue drops its oldest job, and a process whose worker is
// parked still exits. The last one is the test that matters: a relay stop that
// hangs is a relay that is down until systemd's SIGKILL 90 s later.
// run_tests.sh runs every test under a timeout, so a hang is a failure.
//
// Build + run from relay-uws/test:
//   g++ -std=c++17 -pthread -I../src test_push_queue.cpp -o test_push_queue && ./test_push_queue

#include "push_gone.h"
#include "push_queue.h"

#include <atomic>
#include <chrono>
#include <cstdio>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

static int failures = 0;

static void check(const std::string& label, bool ok) {
    if (ok) {
        printf("  ok   %s\n", label.c_str());
    } else {
        printf("  FAIL %s\n", label.c_str());
        failures++;
    }
}

struct Job {
    int n = 0;
};

static std::mutex seen_mtx;
static std::vector<int> seen;
static std::atomic<bool> hold{false};
static std::atomic<bool> holding{false};

static void deliver(const Job& job) {
    while (hold.load()) {
        holding = true;
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    holding = false;
    std::lock_guard<std::mutex> lock(seen_mtx);
    seen.push_back(job.n);
}

static std::vector<int> delivered() {
    std::lock_guard<std::mutex> lock(seen_mtx);
    return seen;
}

static bool wait_until(size_t count) {
    for (int i = 0; i < 2000; i++) {
        if (delivered().size() >= count) return true;
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    return false;
}

// Namespace scope, like the relay's: exit() destroys it while the worker waits.
static PushQueue<Job> queue(3, deliver);

// Queues of their own below, each with the jobs it delivered.
static std::atomic<int> busy_now{0}, busy_most{0};
static void slow(const Job& job) {
    const int n = ++busy_now;
    for (int most = busy_most; n > most && !busy_most.compare_exchange_weak(most, n);) {
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(20));
    busy_now--;
    std::lock_guard<std::mutex> lock(seen_mtx);
    seen.push_back(job.n);
}

static void hold_worker(PushQueue<Job>& q) {
    hold = true;
    q.enqueue(Job{0}, 999);
    for (int i = 0; i < 2000 && !holding.load(); i++) std::this_thread::sleep_for(std::chrono::milliseconds(1));
}

static size_t among(const std::vector<int>& jobs, int from, int to) {
    size_t n = 0;
    for (int j : jobs) n += j >= from && j < to;
    return n;
}

// A crowd's burst and a friend's job: shares take turns, and a full queue drops the crowd's.
static void test_fair() {
    static PushQueue<Job> q(100, deliver);
    seen.clear();
    hold_worker(q);
    q.enqueue(Job{1}, 5);
    q.enqueue(Job{2}, 5);
    for (int n = 1000; n < 2000; n++) q.enqueue(Job{n}, 7);
    q.enqueue(Job{3}, 6);
    hold = false;
    check("(the burst drains)", q.drain(std::chrono::seconds(5)));
    const auto got = delivered();
    check("a burst of one address past the bound drops only its own jobs, its oldest",
          got.size() == 101 && among(got, 1, 4) == 3 && among(got, 1000, 1903) == 0 && got.back() == 1999);
    check("and the others wait a turn each, not the burst",
          std::vector<int>(got.begin() + 1, got.begin() + 5) == std::vector<int>({1, 1903, 3, 2}));
    // More addresses than the queue holds jobs: it stays bounded, and keeps working.
    seen.clear();
    hold_worker(q);
    for (int n = 1; n <= 300; n++) q.enqueue(Job{n}, 5000 - n);
    hold = false;
    check("a job each from three times as many addresses leaves the bound",
          q.drain(std::chrono::seconds(5)) && delivered().size() == 101);
}

// The relay's stop: more workers, no job dropped by the burst, DM wakes (the ordinary line)
// before channel pushes (the last one), and within it shares in turn.
static void test_stop() {
    static PushQueue<Job> q(100, deliver, 1);
    seen.clear();
    hold_worker(q);
    q.stop(1, 5000);
    for (int n = 0; n < 4300; n++) q.enqueue_last(Job{10000 + n}, 7);
    q.enqueue_last(Job{20000}, 8);
    for (int n = 0; n < 200; n++) q.enqueue(Job{1 + n}, n % 3);
    hold = false;
    check("(the stop's burst drains)", q.drain(std::chrono::seconds(10)));
    const auto got = delivered();
    check("every held job went out", got.size() == 4502);
    check("the DM wakes first", got.size() == 4502 && among({got.begin(), got.begin() + 201}, 1, 201) == 200);
    check("then the channel pushes, each address in turn", got.size() == 4502 && (got[201] == 20000 || got[202] == 20000));

    static PushQueue<Job> w(5000, slow, 1);
    seen.clear();
    for (int n = 0; n < 40; n++) w.enqueue(Job{n});
    check("(one worker before the stop)", !w.drain(std::chrono::milliseconds(100)) && busy_most == 1);
    w.stop(16, 5000);
    for (int n = 0; n < 160; n++) w.enqueue_last(Job{100 + n});
    const auto began = std::chrono::steady_clock::now();
    check("a stop posts over many workers at once", w.drain(std::chrono::seconds(10)) && busy_most >= 12);
    check("(so it is over in a fraction of the time)", std::chrono::steady_clock::now() - began < std::chrono::seconds(2));
    for (int n = 0; n < 400; n++) w.enqueue(Job{n});
    check("a drain out of time says so", !w.drain(std::chrono::milliseconds(50)));
    std::this_thread::sleep_for(std::chrono::milliseconds(60));
    const size_t after = delivered().size();
    std::this_thread::sleep_for(std::chrono::milliseconds(200));
    check("and no job starts after it, while the process is torn down", delivered().size() == after);
}

// One "gone" answer ends an FCM token, never a UnifiedPush endpoint: its server answers 404
// for a moment while it restarts.
static void test_gone() {
    using std::chrono::hours;
    using std::chrono::minutes;
    const push_gone::Clock::time_point t0{hours(1000)};
    std::optional<push_gone::Clock::time_point> first;
    check("an FCM token called gone ends at once",
          push_gone::ends("android", first, t0) && push_gone::ends("ios", first, t0) && !first);
    check("one 404 of a UnifiedPush server ends nothing", !push_gone::ends("unifiedpush", first, t0));
    check("nor do the ones of the same hour", !push_gone::ends("unifiedpush", first, t0 + minutes(1)) &&
                                                  !push_gone::ends("unifiedpush", first, t0 + minutes(59)));
    check("one an hour after the first does", push_gone::ends("unifiedpush", first, t0 + hours(1)));
    check("a first one more than a day old no longer counts",
          !push_gone::ends("unifiedpush", first, t0 + hours(25)) &&
              !push_gone::ends("unifiedpush", first, t0 + hours(25) + minutes(59)) &&
              push_gone::ends("unifiedpush", first, t0 + hours(26)));
}

int main() {
    queue.enqueue(Job{1});
    check("a job reaches the worker", wait_until(1) && delivered() == std::vector<int>{1});

    queue.enqueue(Job{2});
    queue.enqueue(Job{3});
    check("jobs arrive in the order they were queued",
          wait_until(3) && delivered() == std::vector<int>({1, 2, 3}));

    // The worker is held inside job 4, so 5..8 pile up behind a cap of three.
    hold = true;
    queue.enqueue(Job{4});
    for (int i = 0; i < 2000 && !holding.load(); i++) std::this_thread::sleep_for(std::chrono::milliseconds(1));
    for (int n = 5; n <= 8; n++) queue.enqueue(Job{n});
    hold = false;
    check("a full queue drops its oldest job, never the newest",
          wait_until(7) && delivered() == std::vector<int>({1, 2, 3, 4, 6, 7, 8}));

    // A stopping relay waits for the wakes it just queued, but never on a stuck sidecar.
    hold = true;
    queue.enqueue(Job{9});
    for (int i = 0; i < 2000 && !holding.load(); i++) std::this_thread::sleep_for(std::chrono::milliseconds(1));
    check("a job in a worker's hands is not delivered yet", !queue.drain(std::chrono::milliseconds(20)));
    queue.enqueue(Job{10});
    check("a stop gives up on a job that does not finish in time", !queue.drain(std::chrono::milliseconds(50)));
    hold = false;
    check("a stop waits until every queued job was delivered",
          queue.drain(std::chrono::seconds(2)) && delivered().size() == 9 && delivered().back() == 10);
    check("an idle queue drains at once", queue.drain(std::chrono::milliseconds(0)));

    test_fair();
    test_stop();
    test_gone();

    // Returning with the worker parked on the queue is the exit test itself.
    printf("%s\n", failures ? "FAILED" : "all passed");
    return failures ? 1 : 0;
}
