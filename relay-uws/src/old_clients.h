#pragma once
// Apps before 0.14, which the relay turns away unless its operator admits them
// (OLD_CLIENTS=admit, conn_limits.h). Logins carry no version, so the relay reads two
// things every newer app does:
// - a full login asks for a session (auth v3, since 0.12.1); only the media forwarder logs
//   in full without one, under the id the relay is configured with;
// - every room join of a 0.14 app says `pv:2` (presence batches, since 0.14.0), but for
//   two: the push fetch socket's, and the forwarder's join of its own `fwd:` room.
// A fetch socket is turned away only for a device whose full socket was, until a join of
// it says `pv:2` (`Book`): a fetch socket alone shows no version. No app logs in as a
// guest (the public-channel web viewer does, with joins that say no `pv`), so a guest join
// is never an old app's. A session back from a restart resumes only if the presence
// version it fixed before is 2, which a 0.13 session's never is.
//
// Header-only so test/test_old_clients.cpp drives it without a relay.
#include <cstddef>
#include <cstdint>
#include <string_view>

#include "fair_share.h"
#include "fwd_room.h"

namespace old_clients {

// The reconnect hint a refused full socket is sent first: a 0.13 app waits it out as a
// breaker pause (it caps one at a day), 0.12.1 and 0.12.2 as a restart's drain (30 s).
inline constexpr int64_t WAIT_MS = 86'400'000;
inline constexpr std::string_view HINT = R"({"type":"reconnect","after_ms":86400000,"breaker":true})";
// Devices marked as old: one entry each, the heaviest address share's oldest out first.
inline constexpr size_t MAX_MARKED = 65'536;

// A full login without a session from anyone but the configured forwarder.
inline bool login_is_old(bool admit, bool full, bool asks_session, std::string_view peer,
                         std::string_view forwarder) {
    return !admit && full && !asks_session && (forwarder.empty() || peer != forwarder);
}

struct Join {
    bool fetch = false;
    bool guest = false;
    bool pv2 = false;
    std::string_view room;
    std::string_view peer;
};

// Whether the join is an old app's: `marked` says the device was refused as one before.
inline bool join_is_old(bool admit, const Join& j, bool marked) {
    if (admit || j.pv2 || j.guest) return false;
    if (j.fetch) return marked;
    const auto forwarder = fwd_room::forwarder_of(j.room);
    return !(forwarder && !forwarder->empty() && *forwarder == j.peer);
}

// Whether a session restored from a snapshot is an old app's: `presence_v` is the version
// its socket fixed before the restart, 0 for one that never joined or a snapshot from a
// relay before 0.15. Its device then logs in afresh, and its next join is judged.
inline bool resume_is_old(bool admit, bool restored, uint8_t presence_v) {
    return !admit && restored && presence_v != 2;
}

// Devices whose full socket was refused as old, by the relay's hash of the device id. RAM
// only, never persisted or logged: after a restart an old app is marked again when it
// joins.
class Book {
public:
    explicit Book(size_t max = MAX_MARKED) : max_(max) {}

    void mark(uint64_t device, uint64_t share) {
        table_.put(device, share, 1);
        while (table_.size() > max_) {
            auto victim = table_.victim_except(device);
            if (!victim) break;
            table_.remove(*victim);
        }
    }
    void clear(uint64_t device) { table_.remove(device); }
    bool marked(uint64_t device) const { return table_.contains(device); }
    size_t size() const { return table_.size(); }

private:
    size_t max_;
    FairShare<uint64_t> table_;
};

}  // namespace old_clients
