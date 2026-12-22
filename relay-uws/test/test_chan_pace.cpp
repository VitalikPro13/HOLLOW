// Unit tests for the channel push pace (src/chan_pace.h): a post that is no mention pushes
// once per two minutes a server for the first three, then once per ten; a post inside a
// gap is held, the latest standing in, so the last post of a burst always notifies; a
// mention pushes at ten seconds and waits out the five-second gap between any two pushes
// instead of being dropped; the app joining the server starts it over; the table stays
// bounded by what it really takes, and a flood sheds only its own share; whatever a
// stranger sends, a ready post waits at most the stated bound; a stopping relay hands out
// every held push.
//
// Build + run from relay-uws/test (header-only):
//   g++ -std=c++17 -I../src test_chan_pace.cpp -o test_chan_pace && ./test_chan_pace

#include "chan_pace.h"
#include "heap_count.h"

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
using chan_pace::Clock;
using chan_pace::Post;
using chan_pace::Verdict;

static Verdict send_all(const std::string&, const std::string&, const Post&) { return Verdict::Send; }

static Post post(const std::string& channel, const std::string& sender, bool mention = false) {
    return Post{channel, sender, mention};
}

// A post at `at` and what it pushes at once.
static std::vector<chan_pace::Push> posted(chan_pace::Pace& p, const std::string& server, Post what,
                                           Clock::time_point at, uint64_t share = 1) {
    p.ask("phone", server, std::move(what), share, at);
    return p.due("phone", at, send_all);
}

static void test_burst_last_post_notifies() {
    printf("a burst pushes once, then its last post when the gap ends\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    check("the first post pushes at once", posted(p, "srv", post("general", "alice"), t0).size() == 1);
    bool quiet = true;
    for (int i = 1; i <= 10; i++) quiet = quiet && posted(p, "srv", post(i % 2 ? "general" : "memes", "u" + std::to_string(i)), t0 + seconds(10 * i)).empty();
    check("the rest of the burst sends nothing at once", quiet);
    check("and is held, not dropped", p.holding("phone", "srv"));
    check("nothing before two minutes", p.due_all(t0 + seconds(119), send_all).empty());
    auto w = p.due_all(t0 + seconds(120), send_all);
    check("the last post of the burst notifies at two minutes",
          w.size() == 1 && w[0].post.sender == "u10" && w[0].post.channel == "memes" && !w[0].post.mention);
    check("once", p.due_all(t0 + seconds(400), send_all).empty() && !p.holding("phone", "srv"));
}

static void test_fourth_waits_ten_minutes() {
    printf("after three pushes a server pushes once per ten minutes, never silent\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    bool first3 = true;
    for (int i = 0; i < 3; i++) first3 = first3 && posted(p, "srv", post("c", "s"), t0 + seconds(120 * i)).size() == 1;
    check("the first three go two minutes apart", first3);
    check("the fourth is held", posted(p, "srv", post("c", "late"), t0 + seconds(360)).empty() && p.holding("phone", "srv"));
    check("not at two minutes", p.due_all(t0 + seconds(240 + 120), send_all).empty());
    check("not just before ten", p.due_all(t0 + seconds(240 + 599), send_all).empty());
    auto w = p.due_all(t0 + seconds(240 + 600), send_all);
    check("it goes ten minutes after the third", w.size() == 1 && w[0].post.sender == "late");
    // And keeps going while posts keep coming.
    size_t pushes = 0;
    for (int i = 1; i <= 360; i++) {
        p.ask("phone", "srv", post("c", "chatty"), 1, t0 + seconds(840 + 10 * i));
        pushes += p.due_all(t0 + seconds(840 + 10 * i), send_all).size();
    }
    check("an hour of posts pushes every ten minutes (6)", pushes == 6);
}

static void test_mentions() {
    printf("a mention pushes at ten seconds and waits out the five-second gap\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    check("(a post in one server pushes)", posted(p, "a", post("c", "x"), t0).size() == 1);
    check("a mention in another inside five seconds is held, not dropped",
          posted(p, "b", post("c", "y", true), t0 + seconds(2)).empty() && p.holding("phone", "b"));
    auto w = p.due_all(t0 + seconds(5), send_all);
    check("it goes when the five seconds end", w.size() == 1 && w[0].server == "b" && w[0].post.mention);
    check("a second mention in that server waits for its ten seconds",
          posted(p, "b", post("c", "z", true), t0 + seconds(8)).empty());
    check("(not before)", p.due_all(t0 + seconds(14), send_all).empty());
    check("and goes at them", p.due_all(t0 + seconds(15), send_all).size() == 1);
    // A mention after a non-mention push of the same server: the ten seconds, not two minutes.
    check("(a post in server a is held)", posted(p, "a", post("c", "x2"), t0 + seconds(30)).empty());
    p.ask("phone", "a", post("c", "m", true), 1, t0 + seconds(31));
    w = p.due_all(t0 + seconds(31), send_all);
    check("a mention replaces a held post and goes at the mention gap",
          w.size() == 1 && w[0].server == "a" && w[0].post.mention && w[0].post.sender == "m");
    // A held mention is never turned into a plain post by a later one.
    check("(a mention is held)", posted(p, "a", post("c", "m2", true), t0 + seconds(35)).empty());
    p.ask("phone", "a", post("c", "plain"), 1, t0 + seconds(36));
    w = p.due_all(t0 + seconds(41), send_all);
    check("a later plain post leaves a held mention a mention",
          w.size() == 1 && w[0].post.mention && w[0].post.sender == "m2");
    check("mentions spend none of the three", p.due_all(t0 + seconds(500), send_all).empty() &&
                                                  posted(p, "a", post("c", "q"), t0 + seconds(500)).size() == 1);
}

static void test_any_gap_holds() {
    printf("two servers posting at once both push, five seconds apart\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    check("one now", posted(p, "a", post("c", "x"), t0).size() == 1);
    check("the other is held", posted(p, "b", post("c", "y"), t0).empty() && p.holding("phone", "b"));
    auto w = p.due_all(t0 + seconds(5), send_all);
    check("and goes five seconds later", w.size() == 1 && w[0].server == "b");
    // Mentions go first when several are due, whatever order the servers sit in.
    bool mention_first = true, then_oldest = true;
    for (int trial = 0; trial < 16; trial++) {
        chan_pace::Pace q;
        const std::string tag = std::to_string(trial);
        posted(q, "x" + tag, post("c", "x"), t0);
        for (int i = 0; i < 4; i++) q.ask("phone", "p" + std::to_string(i) + tag, post("c", "plain"), 1, t0 + seconds(1 + i));
        q.ask("phone", "m" + tag, post("c", "ment", true), 1, t0 + seconds(6));
        w = q.due_all(t0 + seconds(6), send_all);
        mention_first = mention_first && w.size() == 1 && w[0].server == "m" + tag;
        w = q.due_all(t0 + seconds(11), send_all);
        then_oldest = then_oldest && w.size() == 1 && w[0].server == "p0" + tag;
    }
    check("a due mention goes before posts held longer", mention_first);
    check("then the post held longest", then_oldest);
}

static void test_reset_on_rejoin() {
    printf("the app joining a server room starts that server over\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    for (int i = 0; i < 3; i++) posted(p, "srv", post("c", "s"), t0 + seconds(120 * i));
    posted(p, "srv", post("c", "held"), t0 + seconds(300));
    p.reset("phone", "srv");
    check("its throttle and held post go", !p.known("phone", "srv"));
    check("so the next post pushes at once", posted(p, "srv", post("c", "s"), t0 + seconds(310)).size() == 1);
    check("another server keeps its pace", posted(p, "other", post("c", "o"), t0 + seconds(311)).empty());
}

static void test_verdicts() {
    printf("a device back online drops its held pushes; one its settings now refuse is skipped\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "a", post("c", "x"), t0);
    posted(p, "a", post("c", "x2"), t0 + seconds(1));
    posted(p, "b", post("c", "y"), t0 + seconds(1));
    auto skip_a = [](const std::string&, const std::string& server, const Post&) {
        return server == "a" ? Verdict::Skip : Verdict::Send;
    };
    auto w = p.due_all(t0 + seconds(120), skip_a);
    check("a refused push spends no gap: the next server goes", w.size() == 1 && w[0].server == "b");
    posted(p, "b", post("c", "y2"), t0 + seconds(121));
    auto online = [](const std::string&, const std::string&, const Post&) { return Verdict::Drop; };
    check("a device back online is pushed nothing", p.due_all(t0 + seconds(400), online).empty());
    check("and holds nothing", !p.holding("phone", "a") && !p.holding("phone", "b"));
}

static void test_login_that_dies() {
    printf("a login too young to have joined its rooms ends no held push\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "a", post("c", "x"), t0);
    posted(p, "b", post("c", "y"), t0 + seconds(1));
    auto fresh = [](const std::string&, const std::string&, const Post&) { return Verdict::Hold; };
    check("nothing is pushed while it is online", p.due_all(t0 + seconds(5), fresh).empty());
    check("and the push is still held", p.holding("phone", "b"));
    check("so it goes once the login died", p.due_all(t0 + seconds(6), send_all).size() == 1);
    posted(p, "b", post("c", "y2"), t0 + seconds(10));
    p.drop_held("phone");
    check("a device up long enough holds nothing more", !p.holding("phone", "b") && p.due_all(t0 + seconds(900), send_all).empty());
    check("and its servers keep their pace", posted(p, "b", post("c", "y3"), t0 + seconds(20)).empty());
}

static void test_fetch_reads_a_hold() {
    printf("a fetch the phone proved it read ends the pushes held for nothing else\n");
    const auto t0 = Clock::now();
    // Two quick posts, stamps 1 and 2: the first pushes, its fetch is sent both by its join.
    const std::vector<uint64_t> both = {1, 2};
    auto two_posts = [&](chan_pace::Pace& p) {
        p.ask("phone", "srv", post("c", "alice"), 1, t0, 1);
        p.due("phone", t0, send_all);
        p.ask("phone", "srv", post("c", "bob"), 1, t0 + seconds(1), 2);
    };
    {
        chan_pace::Pace p;
        two_posts(p);
        p.reading("phone", "srv", FetchReading{&both, t0 + seconds(30)});
        p.fetched("phone", {1, 2}, true);
        check("nothing is pushed for what it read", !p.holding("phone", "srv") && p.due_all(t0 + seconds(700), send_all).empty());
        p.ask("phone", "srv", post("c", "carol"), 1, t0 + seconds(60), 3);
        check("a later post is held to the same gap: a fetch is not the app opening",
              p.due_all(t0 + seconds(119), send_all).empty() && p.due_all(t0 + seconds(120), send_all).size() == 1);
        p.ask("phone", "srv", post("c", "dan"), 1, t0 + seconds(240), 4);
        check("(the third)", p.due_all(t0 + seconds(240), send_all).size() == 1);
        p.ask("phone", "srv", post("c", "dan"), 1, t0 + seconds(241), 5);
        check("and the count of early pushes stays: the fourth waits ten minutes",
              p.due_all(t0 + seconds(839), send_all).empty() && p.due_all(t0 + seconds(840), send_all).size() == 1);
    }
    {
        chan_pace::Pace p;
        two_posts(p);
        p.reading("phone", "srv", FetchReading{&both, t0 + seconds(130)});
        check("no push while the fetch reads", p.due_all(t0 + seconds(120), send_all).empty());
        p.fetched("phone", {1, 2}, false);
        check("a fetch that died proves nothing: the push goes", p.due_all(t0 + seconds(121), send_all).size() == 1);
    }
    {
        chan_pace::Pace p;
        two_posts(p);
        p.reading("phone", "srv", FetchReading{&both, t0 + seconds(130)});
        check("a fetch that hangs holds it no longer than its time",
              p.due_all(t0 + seconds(129), send_all).empty() && p.due_all(t0 + seconds(130), send_all).size() == 1);
    }
    {
        chan_pace::Pace p;
        two_posts(p);
        p.ask("phone", "srv", post("c", "carol"), 1, t0 + seconds(5), 3);
        p.fetched("phone", {1, 2}, true);
        auto w = p.due_all(t0 + seconds(120), send_all);
        check("a post deposited after the drain is pushed", w.size() == 1 && w[0].post.sender == "carol");
        p.ask("phone", "srv", post("c", "dan"), 1, t0 + seconds(121), 4);
        p.fetched("phone", {4}, true);
        check("and the next hold remembers only its own posts", !p.holding("phone", "srv"));
    }
    {
        chan_pace::Pace p;
        two_posts(p);
        p.fetched("phone", {1, 9}, true);
        p.fetched("tablet", {1, 2}, true);
        check("a fetch of another room or device ends nothing", p.holding("phone", "srv"));
        p.ask("phone", "srv", post("c", "carol"), 1, t0 + seconds(2), 3);
        p.fetched("phone", {1, 2}, true);
        check("a post that met a fetch on its way out keeps the push", p.holding("phone", "srv"));
        chan_pace::Pace q;
        two_posts(q);
        q.ask("phone", "srv", post("c", "carol"), 1, t0 + seconds(2));
        q.fetched("phone", {0, 1, 2}, true);
        check("so does a post with no copy here", q.holding("phone", "srv"));
    }
    {
        chan_pace::Pace p;
        two_posts(p);
        p.ask("phone", "other", post("c", "eve"), 2, t0 + seconds(1), 7);
        p.reading("phone", "srv", FetchReading{&both, t0 + seconds(300)});
        auto w = p.due_all(t0 + seconds(120), send_all);
        check("the fetch holds back only what it reads", w.size() == 1 && w[0].server == "other" && p.holding("phone", "srv"));
        p.fetched("phone", {1, 2}, true);
        p.forget("phone");
        check("(the ledger is empty with the table)", p.bytes() == 0);
    }
    {
        // Live to the fetch, with no earlier push to wait behind: marked before the first due.
        chan_pace::Pace p;
        const std::vector<uint64_t> written = {5, 9};
        const FetchReading reading{&written, t0 + seconds(30)};
        p.ask("phone", "srv", post("c", "alice"), 1, t0, 9);
        p.reading("phone", "srv", reading);
        p.reading("phone", "nowhere", reading);
        p.reading("tablet", "srv", reading);
        check("a post handed to a fetch pushes nothing at once", p.due("phone", t0, send_all).empty() && p.holding("phone", "srv"));
        p.ask("phone", "other", post("c", "bob"), 2, t0, 11);
        p.reading("phone", "other", reading);
        check("one that fetch was not written does", p.due("phone", t0, send_all).size() == 1 && !p.holding("phone", "other"));
        p.ask("phone", "none", post("c", "bob"), 2, t0 + seconds(5), 5);
        p.reading("phone", "none", FetchReading{});
        check("nor does no fetch hold one back", p.due("phone", t0 + seconds(5), send_all).size() == 1);
        check("a fetch that hangs holds it no longer than its time",
              p.due_all(t0 + seconds(29), send_all).empty() && p.holding("phone", "srv"));
        p.fetched("phone", {9}, true);
        check("the fetch read it: nothing is pushed", !p.holding("phone", "srv") && p.due_all(t0 + seconds(60), send_all).empty());
    }
    {
        // A full set of servers held, as many copies behind each, and the phone read it all.
        chan_pace::Pace p;
        std::vector<uint64_t> all;
        for (uint64_t s = 1; s <= chan_pace::MAX_SERVERS_PER_TARGET * Unread::MAX; s++) {
            p.ask("phone", "s" + std::to_string(s % chan_pace::MAX_SERVERS_PER_TARGET), post("c", "x"), 1, t0, s);
            all.push_back(s);
        }
        const size_t full = p.bytes();
        p.fetched("phone", {}, false);
        check("a fetch that read nothing changes no charge", p.bytes() == full);
        p.fetched("phone", {1}, true);
        check("a copy read is a copy less to pay for", p.bytes() < full && p.holding("phone", "s1"));
        p.fetched("phone", all, true);
        check("and all read, only the paces are paid for",
              p.due_all(t0 + hours(1), send_all).empty() && p.servers("phone") == chan_pace::MAX_SERVERS_PER_TARGET);
    }
}

static void test_stop() {
    printf("a stopping relay sends every held push, gaps aside\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "a", post("c", "x"), t0);
    posted(p, "a", post("c", "x2"), t0 + seconds(1));
    posted(p, "b", post("c", "y"), t0 + seconds(1));
    p.ask("tablet", "a", post("c", "z"), 1, t0);
    p.due("tablet", t0, send_all);
    p.ask("tablet", "a", post("c", "z2"), 1, t0 + seconds(2));
    std::multiset<std::string> all;
    for (const auto& w : p.stop(send_all)) all.insert(w.target + "/" + w.server + "/" + w.post.sender);
    check("all three held pushes go at once", all == std::multiset<std::string>{"phone/a/x2", "phone/b/y", "tablet/a/z2"});
    auto skip_a = [](const std::string&, const std::string& server, const Post&) {
        return server == "a" ? Verdict::Skip : Verdict::Send;
    };
    check("but none its settings refuse", p.stop(skip_a).size() == 1);
}

static void test_bounds() {
    printf("a stranger's flood of servers sheds only its own share\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "real-1", post("c", "f"), t0, 100);
    posted(p, "real-2", post("c", "f"), t0, 200);
    posted(p, "real-2", post("c", "f2"), t0 + seconds(1), 200);
    for (int i = 0; i < 1000; i++) p.ask("phone", "fake-" + std::to_string(i), post("c", "s"), 7, t0 + seconds(2));
    check("a device's servers stay capped", p.servers("phone") == chan_pace::MAX_SERVERS_PER_TARGET);
    check("its real servers stay, the held post too",
          p.known("phone", "real-1") && p.holding("phone", "real-2"));
    check("the flood kept its newest", p.known("phone", "fake-999") && !p.known("phone", "fake-0"));

    chan_pace::Pace q;
    posted(q, "real", post("c", "f"), t0, 100);
    posted(q, "real", post("c", "f2"), t0 + seconds(1), 100);
    const std::string pad(80, 'x');
    q.ask("dev-first", "fake", post("c", "s"), 7, t0);
    q.ask("phone", "real", post("c", "s"), 7, t0 + seconds(2));  // the flooder posts there too
    for (int d = 0; d < 1000; d++) {
        const std::string dev = "dev-" + std::to_string(d) + pad;
        for (int s = 0; s < 120; s++) q.ask(dev, "fake-" + std::to_string(s) + pad, post("c", pad), 7, t0);
    }
    check("the table stays under its byte budget", q.bytes() <= chan_pace::MAX_BYTES);
    check("(the flood reached the budget)", q.bytes() + 4096 > chan_pace::MAX_BYTES);
    check("a real server of another share keeps its held post", q.holding("phone", "real"));

    // Someone flooding this phone posts in the real server too.
    chan_pace::Pace r;
    r.ask("phone", "real", post("c", "f"), 100, t0);
    for (int i = 0; i < 200; i++) r.ask("phone", "fake-" + std::to_string(i), post("c", "s"), 7, t0);
    r.ask("phone", "real", post("c", "s"), 7, t0);
    for (int i = 200; i < 1000; i++) r.ask("phone", "fake-" + std::to_string(i), post("c", "s"), 7, t0);
    check("posting in a real server never drags it into the flood's share", r.holding("phone", "real"));

    // A member whose address holds nothing yet takes the real server's charge by posting
    // there first, and only then makes his rooms.
    chan_pace::Pace m;
    m.ask("phone", "busy", post("c", "f"), 100, t0);
    m.ask("phone", "real", post("c", "f"), 100, t0);
    m.ask("phone", "real", post("c", "s"), 7, t0);
    for (int i = 0; i < 600; i++) m.ask("phone", "fake-" + std::to_string(i), post("c", "s"), 7, t0 + seconds(1));
    check("nor does posting there before the flood", m.holding("phone", "real") && m.servers("phone") == chan_pace::MAX_SERVERS_PER_TARGET);
    chan_pace::Pace b;
    for (int i = 0; i < 600; i++) {
        b.ask("phone", "both-" + std::to_string(i), post("c", "s"), 7, t0);
        b.ask("phone", "both-" + std::to_string(i), post("c", "s"), 8, t0);
    }
    check("a set full of rooms two addresses wrote in still sheds its oldest",
          b.servers("phone") == chan_pace::MAX_SERVERS_PER_TARGET && b.known("phone", "both-599") && !b.known("phone", "both-0"));
}

// What the table takes from the heap, filled to its budget with `per` servers a device.
static double heap_per_budget(int per, bool many_shares) {
    const std::string pad(46, 'a'), room(40, 'b');
    const auto t0 = Clock::now();
    const size_t before = heap_count::live;
    chan_pace::Pace p;
    uint64_t share = 1;
    for (int d = 0; p.bytes() + 4096 < chan_pace::MAX_BYTES; d++) {
        const std::string dev = std::to_string(100000 + d) + pad;
        for (int s = 0; s < per; s++) {
            p.ask(dev, std::to_string(100 + s) + room, post(std::string(36, 'c'), std::string(52, 's')), many_shares ? ++share : 1, t0, 1 + s);
        }
    }
    return static_cast<double>(heap_count::live - before) / chan_pace::MAX_BYTES;
}

static void test_budget_is_honest() {
    printf("the byte budget bounds what the table really takes\n");
    for (int per : {1, 4}) {
        for (bool many : {false, true}) {
            const double r = heap_per_budget(per, many);
            check("full with " + std::to_string(per) + " a device, " + (many ? "every share its own" : "one share") +
                      ": the heap holds " + std::to_string(r) + " of the budget",
                  r <= 1.0 && r > 0.4);
        }
    }
}

static void test_full_set_is_cheap() {
    printf("a post from a server a full set does not hold costs a few allocations\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    const std::string pad(40, 'x');
    for (size_t i = 0; i < chan_pace::MAX_SERVERS_PER_TARGET; i++) p.ask("phone", std::to_string(i) + pad, post("c", "s", true), 7, t0);
    p.due("phone", t0, send_all);
    const size_t before = heap_count::allocations;
    for (int i = 0; i < 100; i++) posted(p, "fresh-" + std::to_string(i) + pad, post("c", "s", true), t0 + seconds(1), 7);
    const size_t each = (heap_count::allocations - before) / 100;
    check("(" + std::to_string(each) + ", never one a server held)", each < 64);
}

static void test_sweep() {
    printf("a server nothing was pushed for in a day is swept\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "old", post("c", "x"), t0);
    posted(p, "muted", post("c", "x"), t0 + seconds(5));
    p.ask("phone", "held", post("c", "x"), 1, t0 + seconds(6));
    p.ask("tablet", "never", post("c", "x"), 1, t0);
    p.due("tablet", t0, [](const std::string&, const std::string&, const Post&) { return Verdict::Skip; });
    p.sweep(t0 + hours(24) - seconds(1));
    check("not before", p.known("phone", "old") && p.known("phone", "muted"));
    check("one nothing was ever pushed for goes at once", p.targets() == 1);
    p.sweep(t0 + hours(24));
    check("at a day it goes", !p.known("phone", "old") && p.known("phone", "muted"));
    p.sweep(t0 + hours(48));
    check("one holding a push stays", p.holding("phone", "held") && p.servers("phone") == 1);
    p.reset("phone", "held");
    check("and the ledger is empty with the table", p.bytes() == 0 && p.targets() == 0);
}

// One hour of a stranger doing his worst to one phone from `addresses` address blocks, and
// when the real server's push went, in seconds after its own gap let it; -1 for never.
struct Flood {
    int addresses = 1;
    bool claims_mentions = true;
    int rooms = 2;         // rooms of his kept waiting per address
    int churn = 0;         // fresh rooms an address makes every second besides
    bool member = false;   // he also posts in the real server
    bool mention = false;  // the real post is one
    int pushed_before = 0; // pushes the real server already had: three make its own gap the long one
};
static int waits(const Flood& f) {
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    auto real = [](const std::vector<chan_pace::Push>& w) { return w.size() == 1 && w[0].server == "real"; };
    for (int i = 0; i < f.pushed_before; i++) posted(p, "real", post("c", "friend"), t0 - seconds(120 * (f.pushed_before - i)), 100);
    const int ready = f.pushed_before ? 600 - 120 : 2;
    int fresh = 0;
    auto flood = [&](int s) {
        for (int a = 0; a < f.addresses; a++) {
            for (int r = 0; r < f.rooms; r++) {
                p.ask("phone", "fake-" + std::to_string(a) + "-" + std::to_string(r), post("c", "s", f.claims_mentions), 1000 + a, t0 + seconds(s));
            }
            for (int c = 0; c < f.churn; c++) {
                p.ask("phone", "churn-" + std::to_string(fresh++), post("c", "s", f.claims_mentions), 1000 + a, t0 + seconds(s));
            }
            if (f.member && s > 2) p.ask("phone", "real", post("c", "s"), 1000 + a, t0 + seconds(s));
        }
    };
    for (int s = 0; s <= 3600; s++) {
        flood(s);
        if (s == 2) p.ask("phone", "real", post("c", "friend", f.mention), 100, t0 + seconds(s));
        if (real(p.due_all(t0 + seconds(s), send_all))) return s - ready;
    }
    return -1;
}

static void test_no_share_holds_another_back() {
    printf("whatever a stranger sends, a ready push goes within the stated bound\n");
    const int head = static_cast<int>(chan_pace::MENTION_HEAD.count()), slot = static_cast<int>(chan_pace::ANY_GAP.count());
    auto within = [](const std::string& label, const Flood& f, int bound) {
        const int at = waits(f);
        check(label + " (" + std::to_string(at) + " s, at most " + std::to_string(bound) + ")", at >= 0 && at <= bound);
    };
    Flood f;
    f.rooms = 1;
    f.claims_mentions = false;
    within("a post against one entry of one address, kept waiting", f, 2 * slot);
    f.claims_mentions = true;
    f.rooms = 2;
    within("a post against one address streaming claimed mentions", f, head + 2 * slot);
    f.mention = true;
    within("a mention against the same stream", f, 2 * slot);
    f.mention = false;
    f.pushed_before = 3;
    within("a post past its server's first three, after its ten minutes", f, head + 2 * slot);
    f.pushed_before = 0;
    f.churn = 100;
    within("a post against one address making a hundred rooms a second", f, head + 2 * slot);
    f.member = true;
    within("a post in a server the stranger posts in too", f, head + 2 * slot);
    f.churn = 0;
    f.rooms = 120;
    within("a post against a crowd of rooms of one address", f, head + 2 * slot);
    f.addresses = 10;
    f.rooms = 2;
    within("a post against ten addresses streaming claimed mentions", f, head + 11 * slot);
    f.mention = true;
    within("a mention against ten addresses", f, 11 * slot);
    f.mention = false;
    f.rooms = 20;
    within("a post against ten addresses with twenty rooms each", f, head + 11 * slot);

    // The friend's own second server waits for his address's next turn, no longer.
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "fake-0", post("c", "s"), t0, 7);
    p.ask("phone", "real-1", post("c", "friend"), 100, t0 + seconds(1));
    p.ask("phone", "real-2", post("c", "friend"), 100, t0 + seconds(1));
    int second = -1, seen = 0;
    for (int s = 5; s <= 600 && second < 0; s += 5) {
        p.ask("phone", "fake-" + std::to_string(s), post("c", "s"), 7, t0 + seconds(s));
        for (const auto& w : p.due_all(t0 + seconds(s), send_all)) {
            if (w.server.rfind("real-", 0) == 0 && ++seen == 2) second = s;
        }
    }
    check("both servers of one friend go against a one-entry stream (" + std::to_string(second) + " s)", second >= 0 && second <= 20);
}

static void test_share_turns() {
    printf("a crowd of servers from one address block takes one turn before a real one\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "first", post("c", "x"), t0, 9);
    for (int i = 0; i < 50; i++) p.ask("phone", "fake-" + std::to_string(i), post("c", "s"), 7, t0 + seconds(1));
    p.ask("phone", "real", post("c", "friend"), 100, t0 + seconds(2));
    auto w = p.due_all(t0 + seconds(5), send_all);
    check("the crowd waited longer, so one of it goes", w.size() == 1 && w[0].server.rfind("fake-", 0) == 0);
    w = p.due_all(t0 + seconds(10), send_all);
    check("then the real server's post, not the crowd's next", w.size() == 1 && w[0].server == "real");
    check("charged to who wrote it", w.size() == 1 && w[0].share == 100);

    // A mention passes posts that became ready shortly before it, never ones already waiting
    // longer than its head start.
    chan_pace::Pace q;
    posted(q, "first", post("c", "x"), t0, 9);
    for (int i = 0; i < 8; i++) q.ask("phone", "busy-" + std::to_string(i), post("c", "p"), 20 + i, t0 + seconds(1 + i));
    std::string order;
    for (int s = 5; s <= 50; s += 5) {
        if (s == 35) q.ask("phone", "m", post("c", "ment", true), 50, t0 + seconds(s));
        for (const auto& push : q.due_all(t0 + seconds(s), send_all)) order += push.server == "m" ? 'M' : push.server.back();
    }
    check("at 35 s a mention passes the posts ready since 7 and 8 s; those before them went first (" + order + ")",
          order == "012345M67");
}

// Every operation in random order over few devices: whatever happens, each entry is charged
// once and let go once, which the ledger shows by ending empty with the table.
static void test_random_operations() {
    printf("the ledger follows the table through any order of operations\n");
    std::mt19937 r(7);
    bool empty = true, capped = true;
    for (int round = 0; round < 20; round++) {
        chan_pace::Pace p;
        auto t = Clock::now();
        auto judge = [&](const std::string&, const std::string&, const Post&) {
            const auto v = r() % 10;
            return v == 0 ? Verdict::Drop : v == 1 ? Verdict::Hold : v < 4 ? Verdict::Skip : Verdict::Send;
        };
        for (int i = 0; i < 5000; i++) {
            const std::string dev = "t" + std::to_string(r() % 6), srv = "s" + std::to_string(r() % 600);
            t += milliseconds(r() % 60000);
            std::vector<uint64_t> read;
            for (uint64_t s = r() % 40; s < 400; s += 1 + r() % 4) read.push_back(s);
            switch (r() % 26) {
                case 25: p.fetched(dev, read, r() % 2); break;
                case 24: p.reading(dev, srv, FetchReading{&read, t + seconds(30)}); break;
                case 0: p.reset(dev, srv); break;
                case 1: p.drop_held(dev); break;
                case 2: p.due_all(t, judge); break;
                case 3: p.sweep(t); break;
                case 4: if (r() % 50 == 0) p.forget(dev); break;
                case 5: p.forget_servers([&](const std::string& s) { return s == srv; }); break;
                default:
                    p.ask(dev, srv, post("c" + std::to_string(r() % 1000), "x", r() % 4 == 0), r() % 9, t, r() % 400);
                    if (r() % 2) p.due(dev, t, judge);
            }
            capped = capped && p.servers(dev) <= chan_pace::MAX_SERVERS_PER_TARGET;
        }
        for (int d = 0; d < 6; d++) p.forget("t" + std::to_string(d));
        empty = empty && p.bytes() == 0 && p.targets() == 0 && p.due_all(t + hours(1), send_all).empty();
    }
    check("every entry charged was let go", empty);
    check("no device past its cap", capped);
}

static void test_deny() {
    printf("a listed server goes from every device\n");
    chan_pace::Pace p;
    const auto t0 = Clock::now();
    posted(p, "bad", post("c", "x"), t0);
    posted(p, "bad", post("c", "x2"), t0 + seconds(1));
    posted(p, "good", post("c", "y"), t0 + seconds(1));
    p.forget_servers([](const std::string& s) { return s == "bad"; });
    check("its entries go", !p.known("phone", "bad"));
    auto w = p.due_all(t0 + seconds(6), send_all);
    check("the others stay", w.size() == 1 && w[0].server == "good");
    p.forget("phone");
    check("forgetting a device clears it", p.targets() == 0 && p.bytes() == 0);
}

int main() {
    test_burst_last_post_notifies();
    test_fourth_waits_ten_minutes();
    test_mentions();
    test_any_gap_holds();
    test_reset_on_rejoin();
    test_verdicts();
    test_login_that_dies();
    test_fetch_reads_a_hold();
    test_stop();
    test_bounds();
    test_budget_is_honest();
    test_full_set_is_cheap();
    test_sweep();
    test_share_turns();
    test_no_share_holds_another_back();
    test_random_operations();
    test_deny();
    printf(failures ? "FAILED: %d\n" : "all passed\n", failures);
    return failures ? 1 : 0;
}
