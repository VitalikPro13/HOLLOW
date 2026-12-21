// Unit tests for how the relay knows an app before 0.14 (src/old_clients.h): a full login
// without a session but the forwarder's, a join without `pv:2` but the fetch socket's, a
// guest's and the forwarder's own room, a restored session that took no batches, and the
// book that turns a refused device's fetch socket away until it joins with `pv:2`; and the
// client floor (logins naming their version since 0.16) against client_floor_vectors.json,
// which the Rust client reads too. test_relay_live.cpp (the refuse and floor variants) drives
// the relay.
//
// Build + run from relay-uws/test (no uWebSockets, no libsodium):
//   g++ -std=c++17 -I../src test_old_clients.cpp -o test_old_clients && ./test_old_clients

#include "old_clients.h"

#include "json.hpp"

#include <cstdio>
#include <fstream>
#include <sstream>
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

static nlohmann::json vectors() {
    std::ifstream file("client_floor_vectors.json");
    std::stringstream ss;
    ss << file.rdbuf();
    return nlohmann::json::parse(ss.str(), nullptr, false);
}

static void test_floor(const std::string& app, const std::string& fwd) {
    const nlohmann::json v = vectors();
    const bool loaded = v.is_object() && v["versions"].size() >= 20 && v["apps"].size() >= 10 && v["admission"].size() >= 10 &&
                        v["refusal"].size() >= 3;
    check("client_floor_vectors.json loads", loaded);
    if (!loaded) return;
    size_t bad = 0;
    for (const auto& c : v["versions"]) {
        const auto got = client_version::parse(c["text"].get<std::string>());
        const bool want = !c["rank"].is_null();
        if (got.has_value() != want || (want && *got != c["rank"].get<uint32_t>())) {
            printf("  FAIL version %s\n", c["text"].get<std::string>().c_str());
            bad++;
        } else if (want && client_version::render(*got) != c["text"].get<std::string>()) {
            printf("  FAIL render %s\n", c["text"].get<std::string>().c_str());
            bad++;
        }
    }
    check("versions read as the vectors say, and render back", bad == 0);
    bad = 0;
    for (const auto& c : v["apps"]) {
        const auto got = client_version::parse_app(c["text"].get<std::string>());
        const bool want = !c["rank"].is_null();
        if (got.has_value() != want || (want && *got != c["rank"].get<uint32_t>())) {
            printf("  FAIL app %s\n", c["text"].get<std::string>().c_str());
            bad++;
        }
    }
    for (const auto& c : v["versions"]) {
        if (c["rank"].is_null()) continue;
        if (client_version::parse_app(c["text"].get<std::string>()) != client_version::parse(c["text"].get<std::string>())) {
            printf("  FAIL app reads version %s otherwise\n", c["text"].get<std::string>().c_str());
            bad++;
        }
    }
    check("app marks read as the vectors say, every version among them", bad == 0);
    bad = 0;
    for (const auto& c : v["admission"]) {
        const std::optional<uint32_t> named =
            c["app"].is_null() ? std::nullopt : client_version::parse_app(c["app"].get<std::string>());
        const bool admitted = !old_clients::login_below_floor(c["floor"].get<uint32_t>(), false, app, fwd, named);
        if (admitted != c["admitted"].get<bool>()) {
            printf("  FAIL admission floor %u app %s\n", c["floor"].get<uint32_t>(), c["app"].dump().c_str());
            bad++;
        }
    }
    check("logins are admitted as the vectors say", bad == 0);
    bad = 0;
    for (const auto& c : v["refusal"]) {
        if (old_clients::floor_refusal(c["floor"].get<uint32_t>(), c["named"].get<bool>()) != c["text"].get<std::string>()) {
            printf("  FAIL refusal %s\n", c["text"].get<std::string>().c_str());
            bad++;
        }
    }
    check("refusals read as the vectors say", bad == 0);

    check("the default floor is 0.15", client_version::DEFAULT_FLOOR == 15 && client_version::render(15) == "0.15");
    check("an app naming no version counts as 0.14",
          old_clients::login_below_floor(15, false, app, fwd, std::nullopt) &&
              !old_clients::login_below_floor(14, false, app, fwd, std::nullopt));
    check("a guest is never judged", !old_clients::login_below_floor(15, true, app, fwd, std::nullopt));
    check("nor the configured forwarder", !old_clients::login_below_floor(15, false, fwd, fwd, std::nullopt));
    check("with no forwarder configured, an unnamed login is judged",
          old_clients::login_below_floor(15, false, fwd, "", std::nullopt) &&
              old_clients::login_below_floor(15, false, "", "", std::nullopt));
    check("a floor of 0 admits every app and every old shape",
          old_clients::admits_every_app(0) && !old_clients::admits_every_app(14) &&
              !old_clients::login_below_floor(0, false, app, fwd, std::nullopt));
    check("a device a phrase-signed destroy order waits for is let in to hear it",
          !old_clients::floor_refuses(15, false, app, fwd, std::nullopt, true) &&
              !old_clients::floor_refuses(15, false, app, fwd, client_version::parse_app("0.14"), true));
    check("any other below the floor is refused",
          old_clients::floor_refuses(15, false, app, fwd, std::nullopt, false) &&
              !old_clients::floor_refuses(15, false, app, fwd, client_version::parse_app("0.15.1"), false));
    check("the unnamed refusal waits as long as the join hint",
          old_clients::floor_refusal(15, false).find(std::to_string(old_clients::WAIT_MS)) != std::string::npos);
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
    check("an old app's login is refused", old_clients::old_login_refused(true, false));
    check("but let in to hear a phrase-signed destroy order that waits for it",
          !old_clients::old_login_refused(true, true));
    check("no other login is refused here",
          !old_clients::old_login_refused(false, false) && !old_clients::old_login_refused(false, true));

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

    printf("client floor\n");
    test_floor(app, fwd);

    if (failures) {
        printf("%d FAILED\n", failures);
        return 1;
    }
    printf("all passed\n");
    return 0;
}
