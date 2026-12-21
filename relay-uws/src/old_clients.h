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
// Since 0.16 an app names its version in every auth frame (`app`, client_version.h), and the
// relay's client floor (CLIENT_FLOOR, conn_limits.h) is the oldest it admits: one value
// decides every refusal here and what `auth_ok` and `resumed` tell apps (`client_floor`), so
// an app never hears a floor the relay does not hold. A floor of 0 (OLD_CLIENTS=admit) admits
// every app and tells none.
//
// Header-only so test/test_old_clients.cpp drives it without a relay.
#include <cstddef>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>

#include "client_version.h"
#include "fair_share.h"
#include "fwd_room.h"

namespace old_clients {

// The reconnect hint a refused full socket is sent first: a 0.13 app waits it out as a
// breaker pause (it caps one at a day), 0.12.1 and 0.12.2 as a restart's drain (30 s).
inline constexpr int64_t WAIT_MS = 86'400'000;
inline constexpr std::string_view HINT = R"({"type":"reconnect","after_ms":86400000,"breaker":true})";
// Devices marked as old: one entry each, the heaviest address share's oldest out first.
inline constexpr size_t MAX_MARKED = 65'536;

// Whether `floor` lets every app in, the old checks below included.
inline bool admits_every_app(uint32_t floor) { return floor == 0; }

// Whether a login is below the floor. `app` is the version its frame names; none counts as
// client_version::UNNAMED. Guests and the configured forwarder run no app and are never judged.
inline bool login_below_floor(uint32_t floor, bool guest, std::string_view peer, std::string_view forwarder,
                              std::optional<uint32_t> app) {
    if (admits_every_app(floor) || guest || (!forwarder.empty() && peer == forwarder)) return false;
    return app.value_or(client_version::UNNAMED) < floor;
}

// Whether a login is refused below the floor: a device a phrase-signed destroy order waits
// for (kill_list.h's proven slot, which junk deposits never fill) is let in to hear it,
// since a refused login is never handed its kill signals.
inline bool floor_refuses(uint32_t floor, bool guest, std::string_view peer, std::string_view forwarder,
                          std::optional<uint32_t> app, bool proven_kill_waiting) {
    return !proven_kill_waiting && login_below_floor(floor, guest, peer, forwarder, app);
}

// The answer to a login below the floor. An app that marked its frame is told the floor, a
// mark not shaped like a version included (only apps since 0.15.1 mark one); one that marked
// none (0.14, 0.15.0) understands only the breaker's pause, and waits a day.
inline std::string floor_refusal(uint32_t floor, bool named) {
    if (!named) return R"({"type":"auth_failed","error":"cooldown","after_ms":)" + std::to_string(WAIT_MS) + "}";
    return R"({"type":"auth_failed","error":"client_outdated","client_floor":")" + client_version::render(floor) +
           R"("})";
}

// A full login without a session from anyone but the configured forwarder.
inline bool login_is_old(bool admit, bool full, bool asks_session, std::string_view peer,
                         std::string_view forwarder) {
    return !admit && full && !asks_session && (forwarder.empty() || peer != forwarder);
}

// Whether such a login (`old`) is refused: not while a phrase-signed destroy order waits for
// the device, as at the floor (floor_refuses). It is marked either way and closed at its first
// join without pv:2, so it gains nothing a v3 login of the same key does not have.
inline bool old_login_refused(bool old, bool proven_kill_waiting) { return old && !proven_kill_waiting; }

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
