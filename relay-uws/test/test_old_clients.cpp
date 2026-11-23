// Unit tests for how the relay knows an app before 0.14 (src/old_clients.h): a full login
// without a session but the forwarder's, a join without `pv:2` but the fetch socket's, a
// guest's and the forwarder's own room, a restored session that took no batches, and the
// book that turns a refused device's fetch socket away until it joins with `pv:2`. test_relay_live.cpp (the refuse variant) drives the relay.
//
// Build + run from relay-uws/test (no uWebSockets, no libsodium):
//   g++ -std=c++17 -I../src test_old_clients.cpp -o test_old_clients && ./test_old_clients

#include "old_clients.h"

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
    using old_clients::Join;
    const std::string fwd = "12D3KooWForwarderAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const std::string app = "12D3KooWDeviceAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const std::string server = "0123456789abcdef0123456789abcdef01234567";

    printf("logins\n");
    check("a full login without a session is an old app",
          old_clients::login_is_old(false, true, false, app, fwd));
    check("with one it is not", !old_clients::login_is_old(false, true, true, app, fwd));
    check("the configured forwarder logs in without one",
          !old_clients::login_is_old(false, true, false, fwd, fwd));
    check("with no forwarder configured nobody does", old_clients::login_is_old(false, true, false, fwd, ""));
    check("fetch and guest logins never ask for one", !old_clients::login_is_old(false, false, false, app, fwd));
    check("admitted, nothing is old", !old_clients::login_is_old(true, true, false, app, fwd));

    printf("joins\n");
    check("a full join without pv:2 is an old app's", old_clients::join_is_old(false, {false, false, false, server, app}, false));
    check("with pv:2 it is not", !old_clients::join_is_old(false, {false, false, true, server, app}, false));
    check("nor marked", !old_clients::join_is_old(false, {false, false, true, server, app}, true));
    check("the forwarder joins its own room without pv:2",
          !old_clients::join_is_old(false, {false, false, false, "fwd:" + fwd, fwd}, false));
    check("a member joining a forwarder's room without it is old",
          old_clients::join_is_old(false, {false, false, false, "fwd:" + fwd, app}, false));
    check("an empty fwd room is no own room", old_clients::join_is_old(false, {false, false, false, "fwd:", ""}, false));
    check("a fetch socket without pv:2 passes", !old_clients::join_is_old(false, {true, false, false, server, app}, false));
    check("unless its device was refused", old_clients::join_is_old(false, {true, false, false, server, app}, true));
    check("a fetch join with pv:2 passes marked", !old_clients::join_is_old(false, {true, false, true, server, app}, true));
    check("a guest join without pv:2 passes: no app logs in as one",
          !old_clients::join_is_old(false, {false, true, false, server, app}, false));
    check("whatever the book says of its id", !old_clients::join_is_old(false, {false, true, false, server, app}, true));
    check("admitted, no join is old", !old_clients::join_is_old(true, {false, false, false, server, app}, true) &&
                                          !old_clients::join_is_old(true, {true, false, false, server, app}, true));

    printf("resumes\n");
    check("a session back from a restart resumes when its socket took batches",
          !old_clients::resume_is_old(false, true, 2));
    check("not when it took single frames", old_clients::resume_is_old(false, true, 1));
    check("nor when it never joined, or the snapshot had no version", old_clients::resume_is_old(false, true, 0));
    check("a session of this process resumes as before", !old_clients::resume_is_old(false, false, 0));
    check("admitted, every session resumes", !old_clients::resume_is_old(true, true, 1));

    printf("book\n");
    old_clients::Book book(4);
    book.mark(1, 100);
    check("a refused device is marked", book.marked(1) && !book.marked(2));
    book.clear(1);
    check("its pv:2 join clears it", !book.marked(1) && book.size() == 0);
    for (uint64_t d = 10; d < 13; d++) book.mark(d, 7);
    book.mark(20, 8);
    book.mark(21, 8);
    check("bounded", book.size() == 4);
    check("the heaviest share gives way first, its oldest entry",
          !book.marked(10) && book.marked(11) && book.marked(12) && book.marked(20) && book.marked(21));
    book.mark(22, 9);
    check("a newcomer is never its own victim", book.marked(22) && book.size() == 4 &&
                                                   (!book.marked(11) || !book.marked(20)));

    if (failures) {
        printf("%d FAILED\n", failures);
        return 1;
    }
    printf("all passed\n");
    return 0;
}
