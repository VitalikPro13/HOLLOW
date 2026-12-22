#include "snapshot.h"
#include "snapshot_codec.h"
#include "sd_fdstore.h"
#include "session_bounds.h"
#include "session_snapshot.h"
#include "ws_handler.h"
#include "ring_auth.h"

#include <sodium.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include <algorithm>
#include <cstdio>
#include <limits>

using Clock = std::chrono::steady_clock;

static constexpr const char* FD_NAME = "snapshot";
// Nothing legitimate is this big: the byte budget bounds a snapshot far below.
static constexpr off_t MAX_SNAPSHOT_BYTES = 16ll * 1024 * 1024 * 1024;

// Zeroes a string that held key bytes when it goes out of scope.
struct Wiped {
    std::string& s;
    explicit Wiped(std::string& str) : s(str) {}
    ~Wiped() { sodium_memzero(s.data(), s.size()); }
    Wiped(const Wiped&) = delete;
    Wiped& operator=(const Wiped&) = delete;
};

static uint32_t age_secs(Clock::time_point at, Clock::time_point now) {
    auto s = std::chrono::duration_cast<std::chrono::seconds>(now - at).count();
    if (s < 0) return 0;
    if (s > static_cast<int64_t>(std::numeric_limits<uint32_t>::max()))
        return std::numeric_limits<uint32_t>::max();
    return static_cast<uint32_t>(s);
}

static Clock::time_point at_from_age(uint32_t age, Clock::time_point now) {
    return now - std::chrono::seconds(age);
}

// Pending joins are timed on the wall clock, which the roster fold compares with.
static int64_t wall_ms() {
    return static_cast<int64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::system_clock::now().time_since_epoch()).count());
}

// Keys of `ledger` least recently used first, the order a restore puts them back in.
template <typename Map>
static std::vector<const std::string*> by_last_use(const Map& map, const FairShare<std::string>& ledger) {
    std::vector<std::pair<uint64_t, const std::string*>> order;
    for (const auto& [key, value] : map) order.push_back({ledger.last_use(key), &key});
    std::sort(order.begin(), order.end());
    std::vector<const std::string*> keys;
    for (const auto& [use, key] : order) keys.push_back(key);
    return keys;
}

// A pre-6 snapshot names no shares: each such entry becomes a share of its own, so
// none of them outweighs a flood that arrives after the restart.
struct RestoredShares {
    uint64_t next = 0;
    uint64_t operator()(uint64_t share) {
        return share != snapshot::NO_SHARE ? share : (0xffff000000000000ull | ++next);
    }
};

static snapshot::Data capture(const RelayState& st, Clock::time_point now) {
    snapshot::Data d;
    for (const auto& [target, q] : st.offline_buffer) {
        snapshot::DmQueue sq;
        sq.target = target;
        for (const auto& m : q) {
            // Live-only, and the codec has no field to keep it quiet across the restart.
            if (m.quiet) continue;
            sq.frames.push_back({m.room, m.frame, m.sender, age_secs(m.at, now),
                                 m.is_image, m.is_channel, m.seq, m.share});
        }
        if (!sq.frames.empty()) d.dm.push_back(std::move(sq));
    }
    for (const auto& [peer, retention] : st.offline_optin) d.optin.push_back({peer, retention});
    for (const auto& [key, tb] : st.topic_buffers) {
        snapshot::Topic t;
        t.key = key;
        t.accepting = tb.accepting;
        t.retention_secs = tb.retention_secs;
        t.registered_age_secs = age_secs(tb.last_registered, now);
        t.share = st.ring_ledger.share_of(key).value_or(snapshot::NO_SHARE);
        for (const auto& f : tb.frames) {
            t.frames.push_back({f.frame, f.sender, age_secs(f.at, now), f.seq, f.retention_secs, f.share});
        }
        d.topics.push_back(std::move(t));
    }
    for (const auto& [peer, tok] : st.push_tokens) d.push_tokens.push_back({peer, tok.token, tok.platform});
    for (const auto& [target, list] : st.kill_list.entries) {
        for (const auto& e : list) {
            d.kills.push_back({target, e.issuer, e.blob, e.issued_at_ms, age_secs(e.stored_at, now), e.share, false});
        }
    }
    for (const auto& [target, e] : st.kill_list.proven) {
        d.kills.push_back({target, e.issuer, e.blob, e.issued_at_ms, age_secs(e.stored_at, now), e.share, true});
    }
    for (const auto* key : by_last_use(st.join_locks.records, st.join_locks.ledger)) {
        d.locks.push_back({*key, join_lock::links_to_json(st.join_locks.records.at(*key)).dump(),
                           st.join_locks.ledger.share_of(*key).value_or(snapshot::NO_SHARE)});
    }
    const int64_t wall = wall_ms();
    for (const auto* master : by_last_use(st.roster_book.records, st.roster_book.ledger)) {
        const auto& held = st.roster_book.records.at(*master);
        snapshot::Roster r{*master, roster::to_json(held.roster).dump(),
                           st.roster_book.ledger.share_of(*master).value_or(snapshot::NO_SHARE), {}};
        for (const auto& [key, seen] : held.seen_ms) {
            int64_t age = (wall - seen) / 1000;
            r.seen.push_back({key, static_cast<uint32_t>(std::clamp<int64_t>(age, 0, UINT32_MAX))});
        }
        d.rosters.push_back(std::move(r));
    }
    {
        std::vector<std::pair<uint64_t, std::string>> order;
        for (const auto& [peer, tok] : st.push_tokens) order.push_back({st.registrations.last_use(peer), peer});
        for (const auto& [peer, prefs] : st.push_prefs) {
            if (!st.push_tokens.count(peer)) order.push_back({st.registrations.last_use(peer), peer});
        }
        for (const auto& [peer, retention] : st.offline_optin) {
            if (!st.push_tokens.count(peer) && !st.push_prefs.count(peer)) {
                order.push_back({st.registrations.last_use(peer), peer});
            }
        }
        std::sort(order.begin(), order.end());
        for (const auto& [use, peer] : order) {
            d.registrations.push_back({peer, st.registrations.share_of(peer).value_or(snapshot::NO_SHARE)});
        }
    }
    for (const auto& [peer, servers] : st.push_prefs) {
        snapshot::PushPref p;
        p.peer = peer;
        for (const auto& [server, pref] : servers) {
            snapshot::ServerPref s;
            s.server = server;
            s.level = pref.level;
            for (const auto& [cid, level] : pref.channels) s.channels.push_back({cid, level});
            p.servers.push_back(std::move(s));
        }
        d.push_prefs.push_back(std::move(p));
    }
    session_snapshot::capture(st, d);
    d.report_key = st.reports.key_bytes();
    for (const auto& [key, h] : st.reports.held) {
        if (!ReportsState::is_fingerprint(key)) continue;
        auto share = st.reports.ledger.share_of(key);
        if (share && !ReportsState::is_own_share(*share)) d.report_shares.push_back({key, *share});
    }
    // The list in force, which the next process keeps if its file is missing or unreadable.
    d.deny_servers.assign(st.deny.list.servers.begin(), st.deny.list.servers.end());
    d.deny_identities.assign(st.deny.list.identities.begin(), st.deny.list.identities.end());
    d.deny_networks.assign(st.deny.list.networks.begin(), st.deny.list.networks.end());
    d.deny_learned = st.deny.learned.entries();
    return d;
}

// The previous process's denylist, held aside until deny_start judges the file. Every
// entry is read again by the file's own rules; one that no longer reads is left out.
static void carry_denylist(RelayState& st, const snapshot::Data& d) {
    if (!d.has_deny) return;
    deny::List l;
    for (const auto& e : d.deny_servers) {
        if (auto k = deny::server_key(e)) l.servers.insert(*k);
    }
    for (const auto& e : d.deny_identities) {
        if (auto k = deny::identity_key(e)) l.identities.insert(*k);
    }
    for (const auto& e : d.deny_networks) {
        if (auto k = deny::network_key(e)) l.networks.insert(*k);
    }
    st.deny.carried = std::move(l);
    for (const auto& [master, devices] : d.deny_learned) {
        std::vector<std::string> kept;
        for (const auto& dev : devices) {
            if (is_peer_id_shape(dev)) kept.push_back(dev);
        }
        if (is_peer_id_shape(master) && !kept.empty()) st.deny.carried_learned.push_back({master, std::move(kept)});
    }
}

// Only meaningful on an empty state: a fresh process, before it listens.
static void apply(RelayState& st, snapshot::Data&& d, Clock::time_point now, int64_t grace_secs) {
    RestoredShares share;
    carry_denylist(st, d);
    if (!d.report_key.empty()) st.reports.adopt_key(d.report_key);
    sodium_memzero(d.report_key.data(), d.report_key.size());
    for (auto& [key, s] : d.report_shares) st.reports.adopted_shares[std::move(key)] = s;
    for (auto& o : d.optin) st.offline_optin[o.peer] = o.retention_secs;
    for (auto& p : d.push_tokens) st.push_tokens[p.peer] = {std::move(p.token), std::move(p.platform)};
    for (auto& p : d.push_prefs) {
        auto& servers = st.push_prefs[p.peer];
        for (auto& s : p.servers) {
            RelayState::ServerPushPref pref;
            pref.level = std::move(s.level);
            for (auto& c : s.channels) pref.channels[c.channel] = std::move(c.level);
            servers[s.server] = std::move(pref);
        }
    }

    for (const auto& r : d.registrations) restore_registration(st, r.peer, share(r.share));
    for (const auto& [peer, retention] : st.offline_optin) {
        if (!st.registrations.contains(peer)) restore_registration(st, peer, share(snapshot::NO_SHARE));
    }
    for (const auto& [peer, tok] : st.push_tokens) {
        if (!st.registrations.contains(peer)) restore_registration(st, peer, share(snapshot::NO_SHARE));
    }
    for (const auto& [peer, prefs] : st.push_prefs) {
        if (!st.registrations.contains(peer)) restore_registration(st, peer, share(snapshot::NO_SHARE));
    }

    // Deposit order decides which entry a full kill list evicts first, so the
    // oldest goes back in first.
    std::sort(d.kills.begin(), d.kills.end(),
              [](const snapshot::Kill& a, const snapshot::Kill& b) { return a.age_secs > b.age_secs; });
    for (auto& k : d.kills) {
        if (k.proven) {
            st.kill_list.restore_proven(k.target, k.issuer, share(k.share), k.blob, k.issued_at_ms,
                                        at_from_age(k.age_secs, now));
        } else {
            st.kill_list.restore(k.target, k.issuer, share(k.share), k.blob, k.issued_at_ms,
                                 at_from_age(k.age_secs, now));
        }
    }
    // `marks` (device-list versions) guarded the 0.11 inbox proof, which no longer
    // opens anything: an older relay's are read and dropped.
    for (auto& l : d.locks) {
        const nlohmann::json j = nlohmann::json::parse(l.links_json, nullptr, /*allow_exceptions=*/false);
        if (auto links = join_lock::links_from_json(j)) st.join_locks.restore(l.key, std::move(*links), share(l.share));
    }
    const int64_t wall = wall_ms();
    for (auto& r : d.rosters) {
        const nlohmann::json j = nlohmann::json::parse(r.json, nullptr, /*allow_exceptions=*/false);
        auto held = roster::from_json(j);
        if (!held) continue;
        std::unordered_map<std::string, int64_t> seen;
        for (const auto& s : r.seen) seen[s.device] = wall - static_cast<int64_t>(s.age_secs) * 1000;
        st.roster_book.restore(r.master, std::move(*held), std::move(seen), share(r.share));
    }

    // The eviction index must see every frame in the order the old process
    // admitted it, DM, topic and ring interleaved, so frames are placed first and
    // stamped afterwards in ascending old-seq order.
    struct Stamp {
        uint64_t old_seq;
        bool is_topic;
        std::string key;
        size_t idx;
        uint64_t share;
        session::Frame* ring_frame = nullptr;  // a session's
        const session::Session* holder = nullptr;  // the session holding `ring_frame`
    };
    std::vector<Stamp> stamps;
    size_t dropped = 0;
    std::vector<session_snapshot::Pending> sessions = session_snapshot::prepare(d, now, grace_secs, dropped);
    for (auto& p : sessions) {
        for (auto& f : p.entries) {
            if (!f.tombstone()) stamps.push_back({f.budget_seq, false, p.s.peer_id, 0, f.share, &f, &p.s});
        }
    }

    for (auto& sq : d.dm) {
        if (sq.frames.empty()) continue;
        auto& q = st.offline_buffer[sq.target];
        for (auto& f : sq.frames) {
            const uint64_t owner_share = share(f.share);
            q.push_back({std::move(f.room), std::move(f.frame), std::move(f.sender),
                         at_from_age(f.age_secs, now), f.is_image, f.is_channel, 0, owner_share});
            stamps.push_back({f.seq, false, sq.target, q.size() - 1, owner_share});
        }
    }
    for (auto& t : d.topics) {
        auto& tb = st.topic_buffers[t.key];
        tb.accepting = t.accepting;
        tb.retention_secs = t.retention_secs;
        tb.last_registered = at_from_age(t.registered_age_secs, now);
        tb.bytes = 0;
        st.ring_ledger.put(t.key, share(t.share), 1);
        st.topic_buffers_per_room[ring_auth::ring_namespace(t.key)]++;
        for (auto& f : t.frames) {
            const uint64_t sender_share = share(f.share);
            tb.bytes += f.frame.size();
            tb.frames.push_back({std::move(f.frame), std::move(f.sender),
                                 at_from_age(f.age_secs, now), 0, f.retention_secs, sender_share});
            stamps.push_back({f.seq, true, t.key, tb.frames.size() - 1, sender_share});
        }
    }

    std::sort(stamps.begin(), stamps.end(),
              [](const Stamp& a, const Stamp& b) { return a.old_seq < b.old_seq; });
    for (const auto& s : stamps) {
        if (s.ring_frame) {
            session_bounds::detail::charge(st, *s.holder, *s.ring_frame);
        } else if (s.is_topic) {
            auto& f = st.topic_buffers[s.key].frames[s.idx];
            f.seq = st.buffer_index.stamp(s.key, true, s.share, f.frame.size());
        } else {
            auto& m = st.offline_buffer[s.key][s.idx];
            m.seq = st.buffer_index.stamp(s.key, false, s.share, m.frame.size());
        }
    }
    session_snapshot::place(st, std::move(sessions), now_unix_secs());
}

void snapshot_to_fdstore(RelayState& st) {
    if (!fdstore::available()) {
        fprintf(stderr, "[snapshot] no fd store (not under systemd): buffers end with this process\n");
        return;
    }
    auto now = Clock::now();
    snapshot::Data d = capture(st, now);
    std::string bytes = snapshot::encode(d);
    // Both hold the report key: zeroed on the way out, best effort (a copy made while
    // encoding, or a block freed by a reallocation, is not reached).
    const Wiped wipe_key(d.report_key), wipe_bytes(bytes);

    int fd = memfd_create("hollow-relay-snapshot", MFD_CLOEXEC);
    if (fd < 0) {
        perror("[snapshot] memfd_create");
        return;
    }
    size_t off = 0;
    while (off < bytes.size()) {
        ssize_t n = write(fd, bytes.data() + off, bytes.size() - off);
        if (n <= 0) {
            perror("[snapshot] write");
            close(fd);
            return;
        }
        off += static_cast<size_t>(n);
    }
    // A stale entry under the same name would make the store refuse this one.
    fdstore::remove(FD_NAME);
    bool ok = fdstore::store(fd, FD_NAME);
    close(fd);
    // Counts only: no key, room or peer id is ever printed.
    fprintf(stderr,
            "[snapshot] %s: %zu DM frames in %zu queues, %zu topic frames in %zu rings, "
            "%zu opt-ins, %zu push tokens, %zu push prefs, %zu kill entries, %zu rosters, %zu bytes\n",
            ok ? "handed to the fd store" : "fd store REFUSED (buffers end with this process)",
            d.dm_frames(), d.dm.size(), d.topic_frames(), d.topics.size(),
            d.optin.size(), d.push_tokens.size(), d.push_prefs.size(), d.kills.size(),
            d.rosters.size(), bytes.size());
}

void restore_from_fdstore(RelayState& st, int64_t session_grace_secs) {
    int fd = fdstore::take(FD_NAME);
    if (fd < 0) return;
    // Dropped from the store BEFORE it is parsed: a snapshot that crashes the
    // reader must not come back on the next restart.
    fdstore::remove(FD_NAME);

    struct stat sb {};
    if (fstat(fd, &sb) != 0 || sb.st_size <= 0 || sb.st_size > MAX_SNAPSHOT_BYTES) {
        close(fd);
        fprintf(stderr, "[snapshot] discarded a stored snapshot with an unusable size\n");
        return;
    }
    std::string bytes;
    bytes.resize(static_cast<size_t>(sb.st_size));
    // It holds the report key, on every way out of here.
    const Wiped wipe_bytes(bytes);
    // The store's duplicate shares the file offset the writer left at the end.
    lseek(fd, 0, SEEK_SET);
    size_t off = 0;
    while (off < bytes.size()) {
        ssize_t n = read(fd, bytes.data() + off, bytes.size() - off);
        if (n <= 0) break;
        off += static_cast<size_t>(n);
    }
    close(fd);
    if (off != bytes.size()) {
        fprintf(stderr, "[snapshot] discarded a short stored snapshot (%zu of %zu bytes)\n", off, bytes.size());
        return;
    }

    snapshot::Data d;
    if (!snapshot::decode(bytes, d)) {
        fprintf(stderr, "[snapshot] discarded an unreadable stored snapshot (%zu bytes)\n", bytes.size());
        return;
    }
    sodium_memzero(bytes.data(), bytes.size());
    std::string().swap(bytes);

    size_t dm_frames = d.dm_frames(), dm_queues = d.dm.size();
    size_t topic_frames = d.topic_frames(), rings = d.topics.size();
    size_t optins = d.optin.size(), tokens = d.push_tokens.size(), prefs = d.push_prefs.size();
    size_t kills = d.kills.size(), rosters = d.rosters.size();
    apply(st, std::move(d), Clock::now(), session_grace_secs);
    // Whatever aged out while the service was down, and whatever a smaller
    // budget in this build no longer admits. Nothing about sessions is printed
    // (section 9.7), not even a count.
    sweep_offline_buffer(st);
    enforce_buffer_budget(st);
    st.kill_list.sweep(Clock::now());
    fprintf(stderr,
            "[snapshot] restored %zu DM frames in %zu queues, %zu topic frames in %zu rings, "
            "%zu opt-ins, %zu push tokens, %zu push prefs, %zu kill entries, %zu rosters; "
            "%zu frames live after expiry, %zu kill entries live\n",
            dm_frames, dm_queues, topic_frames, rings, optins, tokens, prefs, kills, rosters,
            st.buffer_index.live(), st.kill_list.size());
}
