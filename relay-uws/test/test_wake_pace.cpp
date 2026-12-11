// Unit tests for the DM wake pace (src/wake_pace.h): a wake asked for inside the
// debounce is held to its end, never dropped, one per device, naming the first sender;
// a wake sent meanwhile covers it or moves it on; a stopping relay sends them all.
//
// Build + run from relay-uws/test (header-only):
//   g++ -std=c++17 -I../src test_wake_pace.cpp -o test_wake_pace && ./test_wake_pace

#include "wake_pace.h"

#include <cstdio>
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

int main() {
    using namespace std::chrono;
    using wake_pace::Clock;
    const auto t0 = Clock::now();
    const seconds debounce(10);

    check("inside the debounce", wake_pace::inside(t0, t0 + seconds(9), debounce));
    check("past it", !wake_pace::inside(t0, t0 + seconds(10), debounce));

    wake_pace::Table table;
    wake_pace::hold(table, "phone", "alice", t0 + debounce);
    wake_pace::hold(table, "phone", "bob", t0 + seconds(12));
    check("one held wake per device", table.size() == 1);
    check("a later ask keeps the first due time", table.at("phone").due == t0 + debounce);
    check("and keeps the first sender: a later depositor never renames it", table.at("phone").sender == "alice");

    wake_pace::hold(table, "tablet", "carol", t0 + seconds(15));
    check("nothing is due early", wake_pace::take_due(table, t0 + seconds(9)).empty());
    auto due = wake_pace::take_due(table, t0 + debounce);
    check("the held wake goes at the debounce's end",
          due.size() == 1 && due[0].first == "phone" && due[0].second == "alice");
    check("and leaves the table", table.count("phone") == 0 && table.size() == 1);
    due = wake_pace::take_due(table, t0 + seconds(20));
    check("the other device's goes at its own time", due.size() == 1 && due[0].first == "tablet");
    check("the table empties", table.empty());

    // A wake sent while one is held (its due time passed before the timer took it).
    wake_pace::hold(table, "phone", "alice", t0 + debounce);
    wake_pace::woke(table, "phone", "alice", t0 + seconds(20));
    check("a wake naming the held sender covers it", table.empty());
    wake_pace::hold(table, "phone", "alice", t0 + debounce);
    wake_pace::woke(table, "phone", "bob", t0 + seconds(20));
    check("one naming another moves it to the new debounce's end",
          table.size() == 1 && table.at("phone").sender == "alice" && table.at("phone").due == t0 + seconds(20));
    check("so the two never go a moment apart", wake_pace::take_due(table, t0 + seconds(11)).empty());
    wake_pace::woke(table, "tablet", "bob", t0 + seconds(20));
    check("a wake for a device holding none changes nothing", table.size() == 1 && table.count("tablet") == 0);

    // A stopping relay.
    wake_pace::hold(table, "tablet", "carol", t0 + seconds(25));
    auto all = wake_pace::take_all(table);
    check("a stop takes every held wake, due or not", all.size() == 2 && table.empty());

    printf(failures ? "FAILED: %d\n" : "all passed\n", failures);
    return failures ? 1 : 0;
}
