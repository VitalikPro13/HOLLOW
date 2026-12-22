// Unit tests for the DM wake pace (src/wake_pace.h): a wake asked for inside a device's
// gap waits for its end, never dropped; every waiting sender gets its own wake, at most
// PER_GAP a gap; past the first thirty wakes of an hour the gap is two minutes, never
// silence; address shares take turns, so no stranger's crowd keeps a friend waiting past
// the stated bound; the table stays bounded by what it really takes, and a flood sheds only
// its own share; a stopping relay hands out every waiting wake.
//
// Build + run from relay-uws/test (header-only):
//   g++ -std=c++17 -I../src test_wake_pace.cpp -o test_wake_pace && ./test_wake_pace

#include "heap_count.h"
#include "wake_pace.h"

#include <cstdio>
#include <random>
#include <set>
#include <string>

static int failures = 0;

static void check(const std::string& label, bool ok) {
    if (ok) {
        printf("  ok   %s\n", label.c_str());
    } else {
        printf("  FAIL %s\n", label.c_str());
        failures++;
    }
}

using namespace std::chrono;
using wake_pace::Clock;
using wake_pace::Verdict;

static Verdict send_all(const std::string&, const std::string&) { return Verdict::Send; }

// The senders woken for `device` in `w`, in order.
static std::vector<std::string> senders(const wake_pace::Wakes& w, const std::string& device = "phone") {
    std::vector<std::string> out;
    for (const auto& wake : w) {
        if (wake.device == device) out.push_back(wake.sender);
    }
    return out;
}

// Thirty wakes ten seconds apart from t0; returns the time of the last.
static Clock::time_point spend_fast(wake_pace::Pace& p, Clock::time_point t0, bool* all_went = nullptr) {
    bool ok = true;
    auto t = t0;
    for (uint32_t i = 0; i < wake_pace::FAST_WAKES; i++) {
        t = t0 + seconds(10 * i);
        p.ask("phone", "alice", 1);
        ok = ok && p.due("phone", t, send_all).size() == 1;
    }
    if (all_went) *all_went = ok;
    return t;
}

static void test_debounce_holds() {
    printf("a wake inside the debounce waits for its end, once\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "alice", 1);
    check("the first ask wakes at once", senders(p.due("phone", t0, send_all)) == std::vector<std::string>{"alice"});
    p.ask("phone", "alice", 1);
    check("a second inside the debounce sends nothing at once", p.due("phone", t0 + seconds(1), send_all).empty());
    check("and waits", p.waiting("phone") == 1);
    p.ask("phone", "alice", 1);
    check("the same sender waits once", p.waiting("phone") == 1);
    check("nothing is due early", p.due_all(t0 + seconds(9), send_all).empty());
    check("the wait goes at the debounce's end",
          senders(p.due_all(t0 + seconds(10), send_all)) == std::vector<std::string>{"alice"});
    check("once", p.due_all(t0 + seconds(30), send_all).empty() && p.waiting("phone") == 0);
}

static void test_each_sender_woken() {
    printf("every sender waiting at a gap's end gets its own wake\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "alice", 1);
    p.due("phone", t0, send_all);
    p.ask("phone", "bob", 2);
    p.ask("phone", "carol", 3);
    check("both wait", p.due("phone", t0 + seconds(2), send_all).empty() && p.waiting("phone") == 2);
    check("each is woken at the gap's end, in order",
          senders(p.due_all(t0 + seconds(10), send_all)) == std::vector<std::string>{"bob", "carol"});
}

static void test_per_gap_cap() {
    printf("at most PER_GAP wakes a gap; the rest wait in order for the next\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "s0", 1);
    p.due("phone", t0, send_all);
    for (int i = 1; i <= 5; i++) p.ask("phone", "s" + std::to_string(i), 1);
    check("three at the first gap's end",
          senders(p.due_all(t0 + seconds(10), send_all)) == std::vector<std::string>{"s1", "s2", "s3"});
    check("none before the next gap ends", p.due_all(t0 + seconds(19), send_all).empty());
    check("the other two at the next",
          senders(p.due_all(t0 + seconds(20), send_all)) == std::vector<std::string>{"s4", "s5"});
    // The ask that starts a fresh gap is capped the same way.
    wake_pace::Pace q;
    for (int i = 0; i < 5; i++) q.ask("phone", "f" + std::to_string(i), 1);
    check("asks that arrive together outside a gap wake three, not five",
          q.due("phone", t0, send_all).size() == 3 && q.waiting("phone") == 2);
}

static void test_slow_not_silent() {
    printf("past thirty wakes an hour, one wake a conversation every two minutes, never silence\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    bool fast = false;
    const auto last = spend_fast(p, t0, &fast);
    check("the first thirty go at the debounce", fast);
    p.ask("phone", "alice", 1);
    p.ask("phone", "bob", 2);
    check("the 31st is held, not dropped",
          p.due("phone", last + seconds(10), send_all).empty() && p.waiting("phone") == 2);
    check("the debounce alone no longer frees it", p.due_all(last + seconds(119), send_all).empty());
    check("both conversations are woken two minutes after the last wake",
          senders(p.due_all(last + seconds(120), send_all)) == std::vector<std::string>{"alice", "bob"});
    // A friend writing every five seconds for the next forty minutes keeps waking the phone.
    size_t woke = 0;
    auto at = last + seconds(120);
    auto prev = at;
    bool spaced = true;
    for (int i = 1; i <= 480; i++) {
        at += seconds(5);
        p.ask("phone", "alice", 1);
        auto w = p.due_all(at, send_all);
        if (!w.empty()) {
            spaced = spaced && at - prev >= seconds(120);
            prev = at;
            woke += w.size();
        }
    }
    check("every two minutes, never more often", spaced);
    check("and never silent (20 wakes in 40 minutes)", woke == 20);
}

static void test_window_resets() {
    printf("the hour's budget starts over with the window, and with each offline stretch\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    spend_fast(p, t0);
    p.ask("phone", "alice", 1);
    check("(a slow wake shortly before the hour ends)", p.due("phone", t0 + seconds(3550), send_all).size() == 1);
    p.ask("phone", "alice", 1);
    check("(the next waits on the two-minute gap)", p.due_all(t0 + seconds(3599), send_all).empty());
    check("the window ending frees it at the debounce", p.due_all(t0 + seconds(3600), send_all).size() == 1);
    p.ask("phone", "alice", 1);
    check("and the debounce is ten seconds again", p.due_all(t0 + seconds(3610), send_all).size() == 1);
    // The new window has its own thirty, then slows down again.
    bool fast_again = true;
    for (int i = 2; i < 30; i++) {
        p.ask("phone", "alice", 1);
        fast_again = fast_again && p.due_all(t0 + seconds(3600 + 10 * i), send_all).size() == 1;
    }
    check("the new window wakes thirty times at the debounce", fast_again);
    p.ask("phone", "alice", 1);
    check("then two minutes again", p.due_all(t0 + seconds(3600 + 300), send_all).empty() &&
                                        p.due_all(t0 + seconds(3600 + 290 + 120), send_all).size() == 1);

    wake_pace::Pace q;
    const auto q_last = spend_fast(q, t0);
    q.forget("phone");
    check("going offline forgets the pace", !q.woken("phone") && q.devices() == 0);
    q.ask("phone", "alice", 1);
    check("so the next stretch wakes at once", q.due("phone", q_last + seconds(1), send_all).size() == 1);
    q.ask("phone", "alice", 1);
    check("at the ten-second debounce", q.due_all(q_last + seconds(11), send_all).size() == 1);
}

static void test_verdicts() {
    printf("a device back online or without a token drops its waits; a muted sender is skipped\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "s0", 1);
    p.due("phone", t0, send_all);
    for (const char* s : {"muted", "a", "b", "c"}) p.ask("phone", s, 1);
    auto skip_muted = [](const std::string&, const std::string& s) { return s == "muted" ? Verdict::Skip : Verdict::Send; };
    check("a muted sender spends none of the gap's three",
          senders(p.due_all(t0 + seconds(10), skip_muted)) == std::vector<std::string>{"a", "b", "c"});
    p.ask("phone", "x", 1);
    p.ask("phone", "y", 1);
    auto online = [](const std::string&, const std::string&) { return Verdict::Drop; };
    check("a device back online wakes for nothing", p.due_all(t0 + seconds(20), online).empty());
    check("and every wait it had goes", p.waiting("phone") == 0 && p.bytes() == 0);
}

static void test_stop() {
    printf("a stopping relay sends every waiting wake, gap and cap aside\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "s0", 1);
    p.due("phone", t0, send_all);
    for (int i = 1; i <= 5; i++) p.ask("phone", "s" + std::to_string(i), 1);
    p.ask("tablet", "t1", 1);
    p.due("tablet", t0, send_all);
    p.ask("tablet", "t2", 1);
    std::multiset<std::string> all;
    for (const auto& w : p.stop(send_all)) all.insert(w.device + "/" + w.sender);
    check("all six waits go, inside their gaps",
          all == std::multiset<std::string>{"phone/s1", "phone/s2", "phone/s3", "phone/s4", "phone/s5", "tablet/t2"});
    auto skip = [](const std::string&, const std::string& s) { return s == "s1" ? Verdict::Skip : Verdict::Send; };
    check("but none its settings refuse", p.stop(skip).size() == 5);
}

static void test_login_that_dies() {
    printf("a login that died before it read anything ends no wait\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "s0", 1);
    p.due("phone", t0, send_all);
    for (const char* s : {"read", "unread", "image"}) p.ask("phone", s, 1);
    auto fresh = [](const std::string&, const std::string&) { return Verdict::Hold; };
    check("nothing is woken while it is online", p.due_all(t0 + seconds(10), fresh).empty());
    check("and all three wait on", p.waiting("phone") == 3);
    p.restart("phone", [](const std::string& s) { return s != "read"; });
    check("offline again, the senders it did not read are woken at once",
          senders(p.due_all(t0 + seconds(11), send_all)) == std::vector<std::string>{"unread", "image"});
    p.ask("phone", "read", 1);
    check("(a new debounce)", p.due_all(t0 + seconds(20), send_all).empty());
    p.restart("phone", [](const std::string&) { return false; });
    check("a login that read everything leaves nothing", p.devices() == 0 && p.bytes() == 0);

    {
        // A push fetch took the copy and died with it: nothing names that sender as unread.
        wake_pace::Pace f;
        f.ask("phone", "alice", 1, 1);
        f.due("phone", t0, send_all);
        f.ask("phone", "alice", 1, 2);
        f.ask("phone", "bob", 1, 3);
        f.taken("phone", "alice");
        f.taken("phone", "nobody");
        f.taken("tablet", "alice");
        f.restart("phone", [](const std::string&) { return false; });
        check("a sender whose copies a fetch took is still woken for, and only he",
              senders(f.due_all(t0 + seconds(11), send_all)) == std::vector<std::string>{"alice"});
        f.ask("phone", "alice", 1, 4);
        f.restart("phone", [](const std::string&) { return false; });
        check("the next wait starts unmarked", f.waiting("phone") == 0 && f.bytes() == 0);
        f.ask("phone", "alice", 1, 5);
        f.taken("phone", "alice");
        f.fetched("phone", {5}, true);
        check("and a fetch that read what it took ends the wait", f.waiting("phone") == 0 && f.bytes() == 0);
    }

    wake_pace::Pace q;
    const auto last = spend_fast(q, t0);
    q.ask("phone", "alice", 1);
    q.restart("phone", [](const std::string&) { return true; });
    q.due_all(last + seconds(1), send_all);
    q.ask("phone", "alice", 1);
    check("the offline stretch starts at the ten-second debounce again", q.due_all(last + seconds(11), send_all).size() == 1);
}

static void test_bounds() {
    printf("a stranger's flood sheds only its own share\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "s0", 9);
    p.due("phone", t0, send_all);
    p.ask("phone", "friend-a", 100);
    p.ask("phone", "friend-b", 200);
    for (int i = 0; i < 500; i++) p.ask("phone", "fresh-" + std::to_string(i), 7);
    check("a device's waits stay capped", p.waiting("phone") == wake_pace::MAX_WAITING_PER_DEVICE);
    check("its friends still wait", p.waits("phone", "friend-a") && p.waits("phone", "friend-b"));
    check("the flood kept its newest, not its first", p.waits("phone", "fresh-499") && !p.waits("phone", "fresh-0"));

    // The whole table: a flood across many devices stays under the byte budget, and a
    // friend of another share keeps waiting.
    wake_pace::Pace q;
    q.ask("victim", "s0", 9);
    q.due("victim", t0, send_all);
    q.ask("victim", "friend", 100);
    const std::string pad(60, 'x');
    for (int d = 0; d < 4000; d++) {
        const std::string dev = "dev-" + std::to_string(d) + pad;
        for (int s = 0; s < 20; s++) q.ask(dev, "fresh-" + std::to_string(s) + pad, 7);
    }
    check("the table stays under its byte budget", q.bytes() <= wake_pace::MAX_WAITING_BYTES);
    check("(the flood reached the budget)", q.bytes() + 1024 > wake_pace::MAX_WAITING_BYTES);
    check("a friend of another share still waits", q.waits("victim", "friend"));
}

static void test_share_turns() {
    printf("a crowd from one address block never keeps a friend waiting\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "s0", 9);
    p.due("phone", t0, send_all);
    for (int i = 0; i < 20; i++) p.ask("phone", "fresh-" + std::to_string(i), 7);
    p.ask("phone", "friend", 100);
    p.ask("phone", "other", 200);
    auto w = senders(p.due_all(t0 + seconds(10), send_all));
    check("the friend and the other block are woken at the next gap's end, with the crowd's oldest",
          w == std::vector<std::string>{"fresh-0", "friend", "other"});
    w = senders(p.due_all(t0 + seconds(20), send_all));
    check("then the crowd in order", w == std::vector<std::string>{"fresh-1", "fresh-2", "fresh-3"});
}

// How long a friend's one wait takes in the slow gaps while a stranger keeps the device's
// list as full as his `addresses` let him, in gaps; -1 when he was shed or never woken.
static int gaps_for_friend(int addresses, int preloaded, bool keeps_asking) {
    wake_pace::Pace p;
    const auto last = spend_fast(p, Clock::now());
    int n = 0;
    auto ask = [&] {
        p.ask("phone", "x" + std::to_string(n), 1000 + n % addresses);
        n++;
    };
    for (int i = 0; i < preloaded; i++) ask();
    p.ask("phone", "friend", 100);
    for (int gap = 1; gap <= 40; gap++) {
        for (int i = 0; keeps_asking && i < 12; i++) ask();
        if (!p.waits("phone", "friend")) return -1;
        for (const auto& w : p.due_all(last + seconds(120 * gap), send_all)) {
            if (w.sender == "friend") return gap;
        }
    }
    return -1;
}

static void test_no_share_holds_another_back() {
    printf("whatever a stranger asks for, a friend waits ceil((N + 1) / 3) gaps at most\n");
    for (int addresses : {1, 2, 3, 10, 30}) {
        const int bound = (addresses + 1 + 2) / 3;
        for (bool keeps : {false, true}) {
            const int at = gaps_for_friend(addresses, 31, keeps);
            check(std::to_string(addresses) + " addresses, 31 waits before his" + (keeps ? " and more coming" : "") + ": gap " +
                      std::to_string(at) + " of at most " + std::to_string(bound),
                  at >= 1 && at <= bound);
        }
    }
}

static void test_fetch_reads_a_wait() {
    printf("a fetch the phone proved it read ends the wakes waiting for nothing else\n");
    const auto t0 = Clock::now();
    // Two DMs of one friend, stamps 1 and 2: the first wakes, its fetch is sent both.
    auto two_dms = [&](wake_pace::Pace& p) {
        p.ask("phone", "alice", 1, 1);
        p.due("phone", t0, send_all);
        p.ask("phone", "alice", 1, 2);
    };
    {
        wake_pace::Pace p;
        two_dms(p);
        p.fetching("phone", {1, 2}, t0 + seconds(32));
        check("no wake while the fetch reads", p.due_all(t0 + seconds(10), send_all).empty());
        p.fetched("phone", {1, 2}, true);
        check("none after it read them", p.due_all(t0 + seconds(60), send_all).empty() && p.bytes() == 0);
        check("the pace stays", p.woken("phone"));
        p.ask("phone", "alice", 1, 3);
        check("a DM after that wakes as usual", p.due("phone", t0 + seconds(60), send_all).size() == 1);
    }
    {
        wake_pace::Pace p;
        two_dms(p);
        p.fetching("phone", {1, 2}, t0 + seconds(32));
        p.fetched("phone", {1, 2}, false);
        check("a fetch that died proves nothing: the wake goes", p.due_all(t0 + seconds(10), send_all).size() == 1);
    }
    {
        wake_pace::Pace p;
        two_dms(p);
        p.fetching("phone", {1, 2}, t0 + seconds(32));
        check("a fetch that hangs holds it no longer than its time",
              p.due_all(t0 + seconds(31), send_all).empty() && p.due_all(t0 + seconds(32), send_all).size() == 1);
    }
    {
        wake_pace::Pace p;
        two_dms(p);
        p.fetching("phone", {1}, t0 + seconds(32));
        check("a fetch of something else holds nothing back", p.due_all(t0 + seconds(10), send_all).size() == 1);
    }
    {
        wake_pace::Pace p;
        two_dms(p);
        p.fetching("phone", {1, 2}, t0 + seconds(32));
        p.ask("phone", "alice", 1, 3);
        check("a DM the fetch was not sent takes the wake back", p.due_all(t0 + seconds(10), send_all).size() == 1);
        p.ask("phone", "alice", 1, 4);
        p.ask("phone", "alice", 1, 5);
        const size_t both = p.bytes();
        p.fetched("phone", {4}, true);
        check("a fetch that read one of two leaves the wake", p.waits("phone", "alice"));
        check("with a copy less to pay for", p.bytes() < both);
        p.fetched("phone", {5}, true);
        check("one that reads the other ends it", !p.waits("phone", "alice") && p.due_all(t0 + seconds(60), send_all).empty());
    }
    {
        wake_pace::Pace p;
        two_dms(p);
        p.ask("phone", "alice", 1, 3);
        p.fetched("phone", {1, 2}, true);
        check("a DM the fetch had on its way out keeps the wake", p.waits("phone", "alice") && p.waiting("phone") == 1);
        wake_pace::Pace q;
        q.ask("phone", "alice", 1, 1);
        q.due("phone", t0, send_all);
        q.ask("phone", "alice", 1);
        q.fetched("phone", {0, 1}, true);
        check("so does one with no copy here", q.waits("phone", "alice"));
    }
    {
        // Live to the fetch, with no earlier wake to wait behind: marked before the first due.
        wake_pace::Pace p;
        const std::vector<uint64_t> written = {5, 9};
        p.ask("phone", "alice", 1, 9);
        p.reading("phone", "alice", FetchReading{&written, t0 + seconds(30)});
        p.reading("phone", "nobody", FetchReading{&written, t0 + seconds(30)});
        p.reading("tablet", "alice", FetchReading{&written, t0 + seconds(30)});
        check("a DM handed to a fetch wakes nothing at once", p.due("phone", t0, send_all).empty() && p.waiting("phone") == 1);
        p.ask("phone", "bob", 2, 11);
        p.reading("phone", "bob", FetchReading{&written, t0 + seconds(30)});
        p.ask("phone", "carol", 3, 5);
        p.reading("phone", "carol", FetchReading{});
        auto w = senders(p.due("phone", t0, send_all));
        check("one that fetch was not written, or no fetch, does", w.size() == 2 && p.waits("phone", "alice"));
        p.fetched("phone", {9}, true);
        check("the fetch read it: nothing is left", p.waiting("phone") == 0 && p.bytes() == 0);
    }
    {
        // Another conversation is woken meanwhile.
        wake_pace::Pace p;
        two_dms(p);
        p.ask("phone", "bob", 2, 7);
        p.fetching("phone", {1, 2}, t0 + seconds(32));
        check("the fetch holds back only what it reads",
              senders(p.due_all(t0 + seconds(10), send_all)) == std::vector<std::string>{"bob"} && p.waits("phone", "alice"));
    }
    {
        wake_pace::Pace p;
        p.ask("phone", "alice", 1, 1);
        std::vector<uint64_t> all;
        for (uint64_t s = 1; s <= 200; s++) {
            p.ask("phone", "alice", 1, s);
            all.push_back(s);
        }
        check("what one wait remembers is bounded", p.bytes() < 4096);
        p.fetched("phone", all, true);
        check("and past the bound it waits on", p.waits("phone", "alice"));
    }
}

static void test_fetch_proof() {
    printf("what a fetch proved it read\n");
    const auto t0 = FetchProof::Clock::now();
    {
        const size_t before = heap_count::allocations;
        const FetchProof idle;
        const bool free = heap_count::allocations == before;
        check("a socket that is no fetch pays nothing for it", free && idle.read().empty());
    }
    {
        FetchProof p;
        check("an empty batch asks nothing", !p.wrote({}, t0) && p.written().empty());
        const auto a = p.wrote({7, 8}, t0), b = p.wrote({3}, t0 + seconds(1)), c = p.wrote({9}, t0 + seconds(2));
        check("each batch asks with a ping of its own", a && b && c && *a != *b && *b != *c && *a != *c);
        check("what was written is kept in order", p.written() == std::vector<uint64_t>{3, 7, 8, 9});
        check("written is not read", p.read().empty() && p.owes_since(t0 + seconds(9)) == t0);
        p.answered("");
        p.answered("read:99");
        check("another pong proves nothing", p.read().empty());
        p.answered(*b);
        check("an answer proves its batch and those before it, no later one", p.read() == std::vector<uint64_t>{3, 7, 8});
        check("the phone then owes the rest", p.owes_since(t0 + seconds(9)) == t0 + seconds(2));
        p.answered(*a);
        check("an answer that comes late changes nothing", p.read().size() == 3);
        p.answered(*c);
        check("and owes nothing once all are answered", p.read() == p.written() && p.owes_since(t0 + seconds(9)) == t0 + seconds(9));
    }
    {
        FetchProof p;
        size_t taken = 0;
        std::string last;
        for (uint64_t s = 1; s <= 100; s++) {
            if (const auto ping = p.wrote({s}, t0)) {
                taken++;
                last = *ping;
            }
        }
        check("a fetch that answers nothing is asked so often and no more", taken == FetchProof::MAX_OPEN && p.written().size() == taken);
        p.answered(last);
        check("an answer makes room again", p.wrote({200}, t0).has_value() && p.read().size() == taken);
        FetchProof q;
        std::vector<uint64_t> all(FetchProof::MAX_STAMPS);
        for (size_t i = 0; i < all.size(); i++) all[i] = i + 1;
        check("a whole ring and queue fit", q.wrote(all, t0).has_value());
        check("and what is remembered is bounded", !q.wrote({99999}, t0) && q.written().size() == all.size());
    }
}

static void test_turns_table() {
    printf("the table of served shares forgets the one served longest ago, and what no wait needs\n");
    Turns<uint64_t> t;
    for (uint64_t share = 1; share <= 33; share++) t.serve(share, 100 + share);
    check("it stays at its bound", t.size() == Turns<uint64_t>::MAX_SHARES);
    check("the newest stay", t.since(33, 5) == 133 && t.since(2, 5) == 102);
    check("the oldest went", t.since(1, 5) == 5);
    t.forget_until(130);
    check("turns older than the oldest wait go", t.size() == 3 && t.since(130, 5) == 5 && t.since(31, 5) == 131);
}

static void test_budget_is_honest() {
    printf("the byte budget bounds what the table really takes\n");
    const std::string pad(46, 'a');
    for (int per : {1, 8}) {
        for (bool many : {false, true}) {
            const size_t before = heap_count::live;
            wake_pace::Pace p;
            uint64_t share = 1;
            for (int d = 0; p.bytes() + 16384 < wake_pace::MAX_WAITING_BYTES; d++) {
                const std::string dev = std::to_string(100000 + d) + pad;
                for (int s = 0; s < per; s++) p.ask(dev, std::to_string(100000 + s) + pad, many ? ++share : 1, 1 + s);
            }
            const double r = static_cast<double>(heap_count::live - before) / wake_pace::MAX_WAITING_BYTES;
            check("full with " + std::to_string(per) + " a device, " + (many ? "every share its own" : "one share") +
                      ": the heap holds " + std::to_string(r) + " of the budget",
                  r <= 1.0 && r > 0.3);
        }
    }
}

// Every operation in random order over few devices: whatever happens, each wait is charged
// once and let go once, which the ledger shows by ending empty with the table.
static void test_random_operations() {
    printf("the ledger follows the table through any order of operations\n");
    std::mt19937 r(7);
    bool empty = true, capped = true;
    for (int round = 0; round < 20; round++) {
        wake_pace::Pace p;
        auto t = Clock::now();
        auto judge = [&](const std::string&, const std::string&) {
            const auto v = r() % 10;
            return v == 0 ? Verdict::Drop : v == 1 ? Verdict::Hold : v < 4 ? Verdict::Skip : Verdict::Send;
        };
        for (int i = 0; i < 5000; i++) {
            const std::string dev = "t" + std::to_string(r() % 6);
            t += milliseconds(r() % 3000);
            std::vector<uint64_t> read;
            for (uint64_t s = r() % 40; s < 400; s += 1 + r() % 4) read.push_back(s);
            switch (r() % 28) {
                case 27: p.taken(dev, "s" + std::to_string(r() % 60)); break;
                case 24: p.fetching(dev, read, t + seconds(30)); break;
                case 25: p.fetched(dev, read, r() % 2); break;
                case 26: p.reading(dev, "s" + std::to_string(r() % 60), FetchReading{&read, t + seconds(30)}); break;
                case 0: if (r() % 10 == 0) p.forget(dev); break;
                case 1: p.restart(dev, [&](const std::string&) { return r() % 2 == 0; }); break;
                case 2: p.due_all(t, judge); break;
                case 3: p.sweep(t); break;
                default:
                    p.ask(dev, "s" + std::to_string(r() % 60), r() % 9, r() % 400);
                    if (r() % 2) p.due(dev, t, judge);
            }
            capped = capped && p.waiting(dev) <= wake_pace::MAX_WAITING_PER_DEVICE;
        }
        for (int d = 0; d < 6; d++) p.forget("t" + std::to_string(d));
        empty = empty && p.bytes() == 0 && p.devices() == 0 && p.due_all(t + hours(1), send_all).empty();
    }
    check("every wait charged was let go", empty);
    check("no device past its cap", capped);
}

static void test_sweep() {
    printf("an idle pace is swept once its window ran out\n");
    wake_pace::Pace p;
    const auto t0 = Clock::now();
    p.ask("phone", "alice", 1);
    p.due("phone", t0, send_all);
    p.ask("tablet", "bob", 1);
    p.due("tablet", t0, send_all);
    p.ask("tablet", "carol", 1);
    p.sweep(t0 + seconds(3599));
    check("a pace inside its window stays", p.woken("phone"));
    p.sweep(t0 + seconds(3600));
    check("a pace past it goes", !p.woken("phone"));
    check("one with a wait stays", p.woken("tablet") && p.waiting("tablet") == 1);
}

int main() {
    test_debounce_holds();
    test_each_sender_woken();
    test_per_gap_cap();
    test_slow_not_silent();
    test_window_resets();
    test_verdicts();
    test_stop();
    test_login_that_dies();
    test_bounds();
    test_share_turns();
    test_no_share_holds_another_back();
    test_fetch_reads_a_wait();
    test_fetch_proof();
    test_turns_table();
    test_budget_is_honest();
    test_random_operations();
    test_sweep();
    printf(failures ? "FAILED: %d\n" : "all passed\n", failures);
    return failures ? 1 : 0;
}
