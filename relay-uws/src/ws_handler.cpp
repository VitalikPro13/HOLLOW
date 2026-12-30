#include "ws_handler.h"
#include "server_stats.h"
#include "auth_frame.h"
#include "binary_frame.h"
#include "client_json.h"
#include "drain.h"
#include "msg_plan.h"
#include "ring_evict.h"
#include "ring_auth.h"
#include "crypto.h"
#include "fwd_room.h"
#include "ip_key.h"
#include "kill_order.h"
#include "presence_view.h"
#include "roster_check.h"
#include "roster_crypto.h"
#include "validate.h"
#include "turn_uris.h"
#include "push_gone.h"
#include "push_queue.h"
#include "push_pref.h"
#include "session_bounds.h"
#include "sib_mute.h"
#include "json.hpp"
#include <cstdio>
#include <cstring>
#include <algorithm>
#include <atomic>
#include <memory>
#include <optional>
#include <sys/socket.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <unistd.h>

using json = nlohmann::json;

static constexpr size_t MAX_ROOMS_PER_PEER = 10000;
// The live tests (test/run_live.sh) fill an address with a few sockets.
// check_peers bounds (RELAY-3). The client asks about its offline friends, so a
// few dozen ids is the real shape of a query; 256 is generous headroom. The
// scan budget bounds the co-member pass for a peer sitting in many rooms.
static constexpr size_t MAX_CHECK_PEERS_QUERY = 256;
static constexpr size_t MAX_CHECK_PEERS_SCAN = 65536;

// The operator denylist's refusals (deny_list.h): no reason on the wire, only that this
// relay does not carry the account, the network or the room.
static constexpr std::string_view ACCOUNT_DENIED = R"({"type":"auth_failed","error":"account_denied"})";
static constexpr std::string_view NETWORK_DENIED = R"({"type":"auth_failed","error":"network_denied"})";
static json room_denied(const std::string& room) { return {{"type", "room_denied"}, {"room", room}}; }

// The share a socket's writes are charged to: its address block hashed under the
// current hour's key.
static uint64_t socket_share(RelayState& state, const PerSocketData* data) {
    auto now = std::chrono::steady_clock::now();
    if (state.share_key.empty() ||
        now - state.share_key_since >= std::chrono::seconds(SHARE_KEY_LIFETIME_SECS)) {
        state.share_key = random_hex(32);
        state.share_key_since = now;
    }
    return share_id(state.share_key, data->share_block);
}

static bool is_guest_peer(const RelayState& state, const std::string& peer_id) {
    auto it = state.peer_sockets.find(peer_id);
    if (it == state.peer_sockets.end()) return false;
    return it->second->getUserData()->is_guest;
}

// Check if a peer in a room is invisible (guest, fetch-mode, or hidden while inactive).
// Looks up the room peers map since fetch-mode peers aren't in peer_sockets.
static bool is_invisible_in_room(const RelayState& state, const std::string& peer_id,
                                  const std::string& room) {
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return true;
    auto pit = rit->second.peers.find(peer_id);
    if (pit == rit->second.peers.end()) return true;
    auto* d = pit->second->getUserData();
    return d->is_guest || d->is_fetch || d->hidden;
}

static bool is_valid_nickname(std::string_view nick) {
    if (nick.size() < 3 || nick.size() > 20) return false;
    for (char c : nick) {
        if (!std::islower(static_cast<unsigned char>(c)) &&
            !std::isdigit(static_cast<unsigned char>(c)) && c != '_') {
            return false;
        }
    }
    return true;
}

static std::string to_lowercase(std::string_view s) {
    std::string result(s);
    for (char& c : result) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
    return result;
}

static bool is_inbox_room(const std::string& room);

static int64_t steady_ms() {
    return std::chrono::duration_cast<std::chrono::milliseconds>(
               std::chrono::steady_clock::now().time_since_epoch())
        .count();
}

// The newest join lock of a self-certifying server room, or null: a room with one is
// door-locked (door_room.h). A legacy id's chain is kept per owner, which a room
// name does not say, so a legacy room stays open.
static const LockLink* room_lock(const RelayState& state, const std::string& room) {
    if (!join_lock::is_genesis_id(room)) return nullptr;
    auto it = state.join_locks.records.find(room);
    return it == state.join_locks.records.end() || it->second.empty() ? nullptr : &it->second.back();
}

// Who in one room sees it (the roster, presence, broadcasts and rings) and whom a
// direct may reach. An inbox shows its owners only, to each other and to nobody
// else; a door-locked server room shows its provers only, but a direct still reaches
// anyone in it, because a member chooses whom to address. A forwarder's room pairs
// each member with the forwarder alone (fwd_room.h).
struct Audience {
    const WsRoom& room;
    bool inbox = false;
    bool locked = false;
    int64_t now_ms = 0;
    std::string_view name;

    bool sees(const std::string& peer) const {
        if (inbox) return room.owners.count(peer) != 0;
        return !locked || room.doors.sees(peer, now_ms);
    }

    // Whether `pid` sees the room and may know of `other` there: list it, be told it
    // came or went, hear its broadcasts.
    bool shares(const std::string& pid, const std::string& other) const {
        return sees(pid) && fwd_room::paired(name, pid, other);
    }

    bool reachable(const std::string& peer) const { return !inbox || room.owners.count(peer) != 0; }
};

static Audience audience(const RelayState& state, const WsRoom& room, const std::string& name) {
    return Audience{room, is_inbox_room(name), room_lock(state, name) != nullptr, steady_ms(), name};
}
// Audience keeps a view of the name: a temporary would dangle (stack-use-after-scope).
static Audience audience(const RelayState& state, const WsRoom& room, std::string&& name) = delete;

// "Is `x` in one of the same rooms as `caller`" is the only relationship the
// relay can verify between two peers, so it is what gates the answers one peer
// may ask for about another (see check_peers). Answered for a whole query in
// ONE pass rather than per queried id: `peer_rooms` is already the peer -> rooms
// index, so this walks the caller's rooms once and hands back the set of peers
// it may be told about. Per-id membership is then a hash lookup, which keeps a
// 256-id query from turning into 256 room walks on the event loop.
//
// `budget` caps the insertions so a peer sitting in thousands of rooms cannot
// make each query expensive; truncation can only ever WITHHOLD an answer.
static std::unordered_set<std::string> collect_room_co_members(
        const RelayState& state, const std::string& caller, size_t budget, size_t& walked) {
    std::unordered_set<std::string> members;
    auto it = state.peer_rooms.find(caller);
    if (it == state.peer_rooms.end()) return members;
    for (const auto& room : it->second) {
        auto rit = state.ws_rooms.find(room);
        if (rit == state.ws_rooms.end()) continue;
        // An inbox makes only its owners co-members of each other, a locked room its provers.
        const Audience aud = audience(state, rit->second, room);
        if (!aud.sees(caller)) continue;
        for (const auto& [pid, sock] : rit->second.peers) {
            (void)sock;
            walked++;
            if (!aud.shares(pid, caller)) continue;
            if (budget == 0) return members;
            budget--;
            members.insert(pid);
        }
    }
    return members;
}

static bool is_valid_room_code(std::string_view room) {
    if (room.empty() || room.size() > 128) return false;
    for (char c : room) {
        if (!std::isalnum(static_cast<unsigned char>(c)) &&
            c != ':' && c != '-' && c != '_' && c != '.') {
            return false;
        }
    }
    return true;
}

// Delivery diagnostics + forwarder identity, wired up in setup_ws_handler.
// File-scope because the send helpers are called from a dozen sites that don't
// carry state/config. Counters only — the relay logs nothing.
static DeliveryDiag* g_diag = nullptr;
static std::string g_forwarder_peer_id;
// The state every send consults for the receiving socket's session.
static RelayState* g_state = nullptr;
static int64_t g_grace_secs = session::DEFAULT_GRACE_SECS;
// How long a receiver's buffer may sit without draining before the budget sweep closes it
// (send_budget::STALL_MS; the live tests shorten it).
static int64_t g_stall_ms = send_budget::STALL_MS;

// uWS keeps an inbound frame that spans reads in the private WebSocketData::fragmentBuffer
// (up to maxPayloadLength, its capacity kept after the message). Read and release it
// without patching uWS: an explicit instantiation may name a private member, and a
// renamed field fails to compile rather than misread.
namespace inbound_peek {
using Member = std::string uWS::WebSocketData::*;
Member member();
template <Member M>
struct Grant {
    friend Member member() { return M; }
};
template struct Grant<&uWS::WebSocketData::fragmentBuffer>;
}  // namespace inbound_peek

static std::string& inbound_buffer(SSLWebSocket* ws) {
    auto* wd = static_cast<uWS::WebSocketData*>(us_socket_ext(1, reinterpret_cast<us_socket_t*>(ws)));
    return wd->*inbound_peek::member();
}

// The recipients of the fan-out being delivered, counted per block and share in the same
// walk the admission predicted; null outside a fan-out.
static send_budget::Recipients* g_fanout = nullptr;

struct FanoutScope {
    send_budget::Recipients counted;
    // `reserved`: the fan-out's prediction, walked again now (fanout_bytes).
    FanoutScope(const send_budget::Limits& l, uint64_t reserved) : counted(l, reserved) { g_fanout = &counted; }
    ~FanoutScope() { g_fanout = nullptr; }
    FanoutScope(const FanoutScope&) = delete;
    FanoutScope& operator=(const FanoutScope&) = delete;
};

// The connection block a recipient is counted under (the work breaker's key).
static const std::string& recipient_block(const PerSocketData* d) {
    return d->ip_key.empty() ? d->share_block : d->ip_key;
}

// The breaker's numbers this process runs (breaker.h).
static const breaker::Limits& limits() { return g_state ? g_state->breaker_limits : breaker::DEFAULT; }

// A breaker key: `text` hashed under the process-lifetime key, `kind` keeping devices,
// address groups, blocks and targets apart.
static uint64_t breaker_hash(RelayState& state, char kind, std::string_view text) {
    std::string block(1, kind);
    block.append(text);
    return share_id(state.breaker_key, block);
}

static void write_raw(SSLWebSocket* ws, std::string_view data, uWS::OpCode op) {
    // uWS silently returns DROPPED past maxBackpressure — count it or a
    // delivery failure leaves zero trace anywhere (field 2026-08-06: large
    // frames to the forwarder vanished with every hop looking healthy).
    PerSocketData* d = ws->getUserData();
    // Past a dropped write a session's socket writes nothing more, or the client would
    // count a later frame in the dropped one's place and every resume would shift.
    if (d->write_dead) return;
    // Memory-safety budget (send_budget.h, NOT a volume quota): refuse a write that would
    // hold more than one max frame on this socket or take the box past its ceiling (the
    // budget itself for a recipient past its fan-out's count). Under pressure its address
    // share keeps to its cap, its least progressed sockets doomed first. The RECEIVER
    // pays: it writes nothing more and closes on the next tick, a session resuming from
    // its ring (a refused frame is re-sent, never lost); a session-less socket loses the
    // frame.
    if (g_state) {
        if (!g_state->send_ledger.write_ok(ws, ws->getBufferedAmount(), data.size() + send_budget::FRAME_HEADER_BYTES,
                                           d->budget_share, g_fanout, recipient_block(d))) {
            g_state->diag.send_dropped++;
            g_state->diag.budget_refused++;
            d->write_dropped = true;
            d->write_dead = true;
            if (!d->sid.empty()) {
                g_state->dropped_writes.push_back(d->peer_id);
            } else {
                g_state->send_ledger.doom(ws);
            }
            return;
        }
    }
    // A refused write is no write: the breaker charges only what goes out.
    MEASURE_BUMP(WRITES, 1);
    MEASURE_BUMP(WRITE_BYTES, data.size());
    breaker::bump_write(d->group);
    auto status = ws->send(data, op);
    if (g_diag) {
        if (status == SSLWebSocket::SendStatus::DROPPED) g_diag->send_dropped++;
        else if (status == SSLWebSocket::SendStatus::BACKPRESSURE) g_diag->send_backpressure++;
    }
    // Closed on the next session tick, never here: this runs inside loops over a room's
    // peers, and a close enters grace, which erases from them.
    if (status == SSLWebSocket::SendStatus::DROPPED) d->write_dropped = true;
    if (status == SSLWebSocket::SendStatus::DROPPED && !d->sid.empty() && g_state) {
        d->write_dead = true;
        g_state->dropped_writes.push_back(d->peer_id);
    }
    if (g_state) g_state->send_ledger.out(ws, ws->getBufferedAmount(), steady_ms(), d->budget_share);
}

// --- Sessions (RESUMABLE_SESSIONS_PLAN.md section 9) -------------------------
//
// Every relay-to-client write is one of two things. A stream frame (section 9.3) on a
// session socket enters the session's ring before the write and leaves it only by
// the device's ack, so a frame written into a dead socket is resent on resume; to a
// device whose session is in grace it goes into the ring alone. State (presence, kill
// signals, acks and the auth answers) is never counted or kept: it is re-read on
// resume. Nothing about sessions is ever logged.

using Bytes = std::shared_ptr<const std::string>;

static Bytes shared_bytes(std::string s) { return std::make_shared<const std::string>(std::move(s)); }

// What a stream frame is to its ring: the sender's address share, and for the 0x06
// kinds offline_buffer takes, the kind and room the expiry hand-off files it under.
// `own` charges an answer to the receiving socket's own share.
struct Meta {
    uint64_t share = 0;
    session::Kind kind = session::Kind::Other;
    std::string room;
    bool own = false;

    explicit Meta(uint64_t sender_share, session::Kind k = session::Kind::Other, std::string r = std::string())
        : share(sender_share), kind(k), room(std::move(r)) {}
    static Meta answer() {
        Meta m(0);
        m.own = true;
        return m;
    }
};

static uint64_t socket_share(RelayState& state, const PerSocketData* data);

// The session `data`'s socket carries while it is that session's live socket.
static session::Session* live_session(RelayState& state, const PerSocketData* data) {
    if (data->sid.empty() || data->superseded) return nullptr;
    auto it = state.sessions.find(data->peer_id);
    if (it == state.sessions.end() || it->second.state != session::State::Live || it->second.sid != data->sid) {
        return nullptr;
    }
    return &it->second;
}

// The session of `peer` while its socket is gone.
static session::Session* grace_session(RelayState& state, const std::string& peer) {
    auto it = state.sessions.find(peer);
    return it != state.sessions.end() && it->second.state == session::State::Grace ? &it->second : nullptr;
}

// The live socket of a live session.
static SSLWebSocket* socket_of(RelayState& state, const session::Session& s) {
    auto it = state.peer_sockets.find(s.peer_id);
    if (it == state.peer_sockets.end()) return nullptr;
    const PerSocketData* d = it->second->getUserData();
    return d->sid == s.sid && !d->superseded ? it->second : nullptr;
}

static void ring_in(RelayState& state, session::Session& s, const Bytes& bytes, bool binary, const Meta& meta,
                    const PerSocketData* receiver) {
    session::Frame f;
    f.bytes = bytes;
    f.binary = binary;
    f.share = meta.own && receiver ? socket_share(state, receiver) : meta.share;
    f.kind = meta.kind;
    if (meta.kind != session::Kind::Other) f.room = meta.room;
    session_bounds::ring_push(state, s, std::move(f));
}

// A stream frame for a socket: counted into its session's ring before the write.
static void send_stream(SSLWebSocket* ws, const Bytes& bytes, bool binary, const Meta& meta) {
    const PerSocketData* data = ws->getUserData();
    if (session::Session* s = g_state ? live_session(*g_state, data) : nullptr) {
        ring_in(*g_state, *s, bytes, binary, meta, data);
    }
    write_raw(ws, *bytes, binary ? uWS::OpCode::BINARY : uWS::OpCode::TEXT);
}

// The same for one receiver: a ring keeps its own copy, and only a session's socket
// pays for one.
static void send_stream(SSLWebSocket* ws, std::string_view data, bool binary, const Meta& meta) {
    const PerSocketData* d = ws->getUserData();
    if (session::Session* s = g_state ? live_session(*g_state, d) : nullptr) {
        ring_in(*g_state, *s, std::make_shared<const std::string>(data), binary, meta, d);
    }
    write_raw(ws, data, binary ? uWS::OpCode::BINARY : uWS::OpCode::TEXT);
}

// A stream frame for `peer`'s session in grace, which holds a room the frame is for:
// into its ring only. False when `peer` has no session in grace.
static bool send_held(RelayState& state, const std::string& peer, const Bytes& bytes, bool binary, const Meta& meta) {
    session::Session* s = grace_session(state, peer);
    if (!s) return false;
    MEASURE_BUMP(WRITES, 1);
    MEASURE_BUMP(WRITE_BYTES, bytes->size());
    breaker::bump_write(s->group);
    ring_in(state, *s, bytes, binary, meta, nullptr);
    return true;
}

// Presence in `room`, unasked: withheld from a session that said it is inactive, which
// `active` then answers with a fresh `members` for that room alone.
static void send_presence(SSLWebSocket* ws, const std::string& room, std::string_view text) {
    PerSocketData* data = ws->getUserData();
    if (g_state) {
        const session::Session* s = live_session(*g_state, data);
        if (s && s->inactive) {
            data->presence_withheld.insert(room);
            return;
        }
    }
    write_raw(ws, text, uWS::OpCode::TEXT);
}

// A relay answer: a stream frame unless its type is state (section 9.3).
static void send_json(SSLWebSocket* ws, const json& j) {
    auto t = j.find("type");
    const bool counted = t == j.end() || !t->is_string() || session::relay_type_counts(t->get_ref<const std::string&>());
    if (counted) {
        const std::string text = j.dump();
        send_stream(ws, std::string_view(text), false, Meta::answer());
    } else {
        write_raw(ws, j.dump(), uWS::OpCode::TEXT);
    }
}

// Every close the circuit breaker or the send budget starts goes through here, once per
// socket: a socket on its way out is never judged again and never closed twice (past a
// close its user data is gone). `code` 0 closes at once, its buffers freed with it (the
// send budget's victims); else an uncounted `hint` (none when empty), then end(code).
// Never inside a fan-out loop: a close enters grace, which erases from the room walked.
// False when the socket was closing already.
static bool close_once(SSLWebSocket* ws, int code, std::string_view reason, std::string_view hint = {}) {
    PerSocketData* d = ws->getUserData();
    if (d->closing) return false;
    d->closing = true;
    if (code == 0) {
        ws->close();
        return true;
    }
    if (!hint.empty()) {
        breaker::Uncharged uncharged;
        write_raw(ws, hint, uWS::OpCode::TEXT);
    }
    ws->end(code, reason);
    return true;
}

// How long a full login of `peer` must wait for the breaker, 0 for none: its device's
// cooldown, the pause its held session is in, or (resuming `session`) the time that
// session's bucket needs to climb out of debt. Counted in shadow mode too.
static int64_t breaker_login_wait(RelayState& state, const std::string& peer, const std::string& session) {
    const int64_t now = steady_ms();
    const breaker::Limits& l = limits();
    int64_t wait = state.cooldowns.remaining_ms(breaker_hash(state, 'd', peer), now, l);
    auto it = state.sessions.find(peer);
    if (it != state.sessions.end()) {
        session::Session& s = it->second;
        if (s.breaker_until_ms > now) wait = std::max(wait, s.breaker_until_ms - now);
        const bool resumes = !session.empty() && session != "new" && session::sid_equal(s.sid, session);
        if (resumes && s.acct.ready && !s.breaker_free) {
            s.acct.refill(now, l);
            const int64_t climb = s.acct.w.ms_until(0, s.acct.w_rates(l));
            wait = std::max(wait, climb);
        }
    }
    if (wait > 0) breaker::g_stats.count_refusal();
    return wait;
}

static breaker::FloorRate floor_rate(const RelayState& state, const PerSocketData* d) {
    const auto [per_min, burst] = state.limits.floor_rate(d->share_block);
    return {per_min, burst};
}

// The W start of a fresh full session or session-less full socket (section 4).
static int64_t fresh_credit(RelayState& state, const PerSocketData* d) {
    const int64_t now = steady_ms();
    const breaker::Limits& l = limits();
    const bool clean = state.clean_seen.recent(breaker_hash(state, 'd', d->peer_id), now, l);
    return state.start_pools.take(breaker_hash(state, 'b', d->share_block), socket_share(state, d), clean, now, l,
                                  floor_rate(state, d));
}

// The key of a payer's stranger tracker (breaker::StrangerBook): a device's full
// session or socket, its fetch socket and a guest each count apart.
static uint64_t stranger_key(RelayState& state, const std::string& peer, breaker::Kind kind) {
    return breaker_hash(state, kind == breaker::Kind::Full ? 's' : kind == breaker::Kind::Fetch ? 'f' : 'g', peer);
}

// Starts a payer's buckets; its stranger count starts over with them, as its pacer's does.
static void begin_payer(RelayState& state, breaker::Account& a, const std::string& peer, breaker::Kind kind,
                        int64_t credit) {
    a.begin(kind, credit, steady_ms(), limits());
    state.strangers.forget(stranger_key(state, peer, kind));
}

// A session that lived a minute without a trip marks its device clean (N6).
static void note_clean(RelayState& state, const session::Session& s) {
    const int64_t now = steady_ms();
    if (!s.acct.ready || s.acct.tripped || now - s.minted_ms < 60'000) return;
    state.clean_seen.note(breaker_hash(state, 'd', s.peer_id), s.share, now);
}

// Forward declarations — offline buffer replay is used by handle_join (defined
// earlier than the buffer helpers).
static void replay_buffered_msgs(SSLWebSocket* ws, const std::string& peer_id,
                                 const std::string& room, RelayState& state,
                                 std::vector<uint64_t>* stamps = nullptr);
// cleanup_peer is defined near the close handler but used by handle_auth's
// supersede path (evict a stale duplicate connection's room state).
// `suppress_peer_left` = the peer is NOT actually leaving (a newer socket of
// the same peer_id is taking over): erase the room slots silently.
static void cleanup_peer(RelayState& state, const std::string& peer_id,
                         SSLWebSocket* expected_ws,
                         bool suppress_peer_left = false);
// Defined with the rest of the session code, near the close handler.
static void end_session(RelayState& state, const std::string& peer);
static void mint_session(RelayState& state, SSLWebSocket* ws, PerSocketData* data, const std::string& challenge,
                         const char* resume_failed);
static void resume_session(RelayState& state, SSLWebSocket* ws, PerSocketData* data, session::Session& s,
                           uint64_t in_h, const std::string& challenge);
static void send_kill_signals(RelayState& state, SSLWebSocket* ws, const std::string& peer);

// Every login and resume tells the app the relay's client floor (old_clients.h), the value its
// refusals judge by; a relay that admits every app tells none.
static void say_client_floor(const RelayState& state, json& answer) {
    if (!old_clients::admits_every_app(state.limits.client_floor)) {
        answer["client_floor"] = client_version::render(state.limits.client_floor);
    }
}

// The key a socket's license seat is held under (license_pool.h).
static SeatToken seat_token(SSLWebSocket* ws) { return reinterpret_cast<SeatToken>(ws); }

// The operator's lines about refused logins (operator_note.h): counts only, at most once
// a minute per kind, never a peer id, key or address.
enum class Refusal { SeatsFull, Cooldown, IpLimit };

static void note_refusal(RelayState& state, Refusal kind) {
    MinuteNote& note = kind == Refusal::SeatsFull  ? state.notes.seats_full
                       : kind == Refusal::Cooldown ? state.notes.cooldown
                                                   : state.notes.ip_limit;
    const unsigned long long n = note.count(steady_ms());
    if (n == 0) return;
    switch (kind) {
        case Refusal::SeatsFull:
            fprintf(stderr, "[license] %llu login(s) refused since the last line like this: "
                            "every device seat of an access key was taken\n", n);
            break;
        case Refusal::Cooldown:
            fprintf(stderr, "[breaker] %llu login(s) refused since the last line like this: "
                            "the device was paused (cooldown)\n", n);
            break;
        case Refusal::IpLimit:
            fprintf(stderr, "[limits] %llu connection(s) refused since the last line like this: "
                            "an address had no connection slot left (ip_limit)\n", n);
            break;
    }
}

// The one frame an unauthenticated socket may send besides `auth`. The nonce is
// minted once per socket; asking again gets the same one. `door_key` is what this
// socket's door proofs are made for; `session` says a v3 login may ask for one;
// `now` (unix seconds) is what the client stamps relay-judged statements with.
static void handle_auth_hello(SSLWebSocket* ws, PerSocketData* data, const RelayState& state) {
    if (data->auth_nonce.empty()) {
        data->auth_nonce = random_hex(AUTH_NONCE_HEX_LEN / 2);
    }
    send_json(ws, {{"type", "auth_challenge"},
                   {"nonce", data->auth_nonce},
                   {"door_key", state.door_key.text},
                   {"session", 1},
                   {"now", now_unix_secs()}});
}

// False when it ended the socket: past that its user data is gone.
static bool handle_auth(SSLWebSocket* ws, PerSocketData* data,
                         std::string_view message, RelayState& state,
                         const Config& config) {
    // Neither parser throws: these frames come from anyone on the internet.
    if (is_auth_hello(message)) {
        handle_auth_hello(ws, data, state);
        return true;
    }
    std::optional<AuthFrame> frame = parse_auth_frame(message);
    if (!frame) {
        send_json(ws, {{"type", "auth_failed"}, {"error", "Authentication failed"}});
        ws->end(1008, "bad_auth");
        return false;
    }

    std::string peer_id = frame->peer_id;
    std::string public_key = frame->public_key;
    uint64_t timestamp = frame->timestamp;
    std::string signature = frame->signature;
    std::string license_key_val = frame->license_key;
    const std::string* license_key_ptr = license_key_val.empty() ? nullptr : &license_key_val;
    bool guest = frame->guest;
    bool fetch = frame->fetch;

    if (peer_id.empty() || public_key.empty() || signature.empty()) {
        send_json(ws, {{"type", "auth_failed"}, {"error", "Authentication failed"}});
        ws->end(1008, "bad_auth");
        return false;
    }

    // SECURITY: bind the claimed peer_id to the supplied public key.
    //
    // The signature check below proves only that the sender holds the private
    // half of `public_key` — NOT that they own `peer_id`. Without this binding,
    // anyone could mint a throwaway keypair, sign an auth frame naming the
    // victim's peer_id with it, and authenticate AS the
    // victim: peer_ids are public (broadcast in peer_joined + room member
    // snapshots), and a newer socket for an existing peer_id EVICTS the
    // incumbent below, so this was a persistent remote deauth of any user, plus
    // delivery of their routed traffic and offline buffer.
    //
    // peer_id is a pure function of the public key, so just recompute it. Every
    // real client already derives it this way (full node, push fetch node, and
    // the web guest viewer's derivePeerId).
    std::string derived_peer_id = derive_peer_id(public_key);
    if (derived_peer_id.empty() || derived_peer_id != peer_id) {
        send_json(ws, {{"type", "auth_failed"}, {"error", "Authentication failed"}});
        ws->end(1008, "bad_auth");
        return false;
    }

    // The frame is bound to this socket's challenge, this relay and every flag the
    // relay acts on, so a captured frame opens nothing anywhere else: not another
    // relay, not a second socket here, not an invisible `fetch` socket beside the
    // live device.
    std::optional<std::string> mode = auth_mode(guest, fetch);
    bool challenged = !data->auth_nonce.empty() && frame->nonce == data->auth_nonce;
    if (!mode || !challenged || frame->domain != auth_domain(config.domain)) {
        send_json(ws, {{"type", "auth_failed"}, {"error", "Authentication failed"}});
        ws->end(1008, "bad_auth");
        return false;
    }
    std::string license_digest = license_key_val.empty() ? std::string() : sha256_hex(license_key_val);
    const std::string signed_msg =
        frame->version == 3
            ? auth_v3_message(frame->domain, frame->nonce, peer_id, timestamp, *mode, license_digest, frame->session,
                              frame->in_h)
            : auth_v2_message(frame->domain, frame->nonce, peer_id, timestamp, *mode, license_digest);
    // One challenge, one attempt; door proofs stay bound to the one that logged in.
    const std::string challenge = data->auth_nonce;
    data->auth_nonce.clear();
    if (!verify_ed25519(public_key, signature, signed_msg)) {
        send_json(ws, {{"type", "auth_failed"}, {"error", "Authentication failed"}});
        ws->end(1008, "bad_auth");
        return false;
    }
    data->door_nonce = challenge;

    // A listed identity, or a device the relay learned is one of its (deny_list.h), is
    // refused only once it proved it holds the key: no oracle for anyone else.
    if (state.deny.peer_denied(peer_id)) {
        write_raw(ws, ACCOUNT_DENIED, uWS::OpCode::TEXT);
        ws->end(1008, "account_denied");
        return false;
    }

    // A device its own identity ordered destroyed (kill_list.h's proven slot) is let past
    // both refusals below: only a login hands it the order (send_kill_signals).
    const bool proven_kill = state.kill_list.find_proven(peer_id) != nullptr;

    // An app before 0.12.1 logs in full without a session (old_clients.h). It is told at
    // the login, where its retries back off; past the login they would start over. Its
    // device is marked, let in or not, so the push fetch socket of a 0.12.0 phone is turned
    // away too.
    const bool old_login =
        old_clients::login_is_old(old_clients::admits_every_app(state.limits.client_floor), !guest && !fetch,
                                  frame->version == 3, peer_id, config.forwarder_peer_id);
    if (old_login) state.old_clients.mark(breaker_hash(state, 'o', peer_id), socket_share(state, data));
    if (old_clients::old_login_refused(old_login, proven_kill)) {
        close_once(ws, 1008, "client_outdated", R"({"type":"auth_failed","error":"client_outdated"})");
        return false;
    }

    // An app older than the relay's client floor, a resume included, is told at the login
    // too, before it takes a seat or a session. Its fetch socket names its version itself.
    if (old_clients::floor_refuses(state.limits.client_floor, guest, peer_id, config.forwarder_peer_id, frame->app,
                                   proven_kill)) {
        close_once(ws, 1008, "client_outdated",
                   old_clients::floor_refusal(state.limits.client_floor, frame->app_named));
        return false;
    }

    // The three license outcomes below are distinguishable to the caller, which
    // makes this a validity oracle for a license key. That is an ACCEPTED,
    // DOCUMENTED tradeoff, not an oversight: the client shows a different,
    // actionable message for each ("Invalid license key" / already in use / one
    // is required — hollow_shell.dart), and collapsing them to one string would
    // trade a user who can fix their own problem for an attacker who learns one
    // bit slower. Keys are high-entropy and every guess costs a full TLS
    // handshake plus a signed auth frame. Do not "fix" this by merging them.
    // A seat taken here is this socket's until its close, whichever refusal below or
    // later close ends it (.close gives it back).
    LicenseResult lr = state.license.validate_key(license_key_ptr, peer_id, seat_token(ws));
    switch (lr) {
        case LicenseResult::Ok:
        case LicenseResult::NotRequired:
            break;
        case LicenseResult::InvalidKey:
            send_json(ws, {{"type", "auth_failed"}, {"error", "invalid_license_key"}});
            ws->end(1008, "bad_license");
            return false;
        case LicenseResult::KeyInUse:
            note_refusal(state, Refusal::SeatsFull);
            send_json(ws, {{"type", "auth_failed"}, {"error", "license_key_in_use"}});
            ws->end(1008, "bad_license");
            return false;
        case LicenseResult::KeyRequired:
            send_json(ws, {{"type", "auth_failed"}, {"error", "license_key_required"}});
            ws->end(1008, "bad_license");
            return false;
        case LicenseResult::Unreadable:
            // The operator's file broke, not the key: a code no client takes as final.
            close_once(ws, 1013, "keys_unreadable",
                       json{{"type", "auth_failed"}, {"error", "keys_unreadable"}}.dump());
            return false;
    }

    // A full login of a device the breaker paused waits out the pause before it binds
    // anything: no session is resumed, ended or minted and no slot settled, and the close
    // (1013, never 1008) touches no session. A resume of a session in debt waits until it
    // is back at zero (AR-36). Fetch logins pass: push keeps working.
    if (!guest && !fetch) {
        const int64_t wait = breaker_login_wait(state, peer_id, frame->version == 3 ? frame->session : std::string());
        if (wait > 0 && breaker::enforced()) {
            note_refusal(state, Refusal::Cooldown);
            close_once(ws, 1013, "cooldown",
                       json{{"type", "auth_failed"}, {"error", "cooldown"}, {"after_ms", wait}}.dump());
            return false;
        }
    }

    // A full address settles before anything is answered: a device back at its own address
    // takes its own slot, a newcomer a neighbour's only within settle_login's bounds.
    {
        // A full login resumes or ends its own session and supersedes its own older socket,
        // so either one held at this address is a slot it frees.
        bool frees_own = false;
        if (!fetch) {
            const session::Session* own = grace_session(state, peer_id);
            auto older = state.peer_sockets.find(peer_id);
            frees_own = (own && own->ip_key == data->ip_key) ||
                        (older != state.peer_sockets.end() && older->second != ws &&
                         older->second->getUserData()->ip_key == data->ip_key);
        }
        const auto slot = session_bounds::settle_login(state, data->ip_key, peer_id, frees_own,
                                                       std::chrono::seconds(g_grace_secs),
                                                       std::chrono::steady_clock::now(),
                                                       state.limits.family(data->ip_key).cap);
        if (!slot.admit) {
            note_refusal(state, Refusal::IpLimit);
            ws->end(1008, "ip_limit");
            return false;
        }
        if (slot.victim) end_session(state, *slot.victim);
    }

    // Auth succeeded
    data->peer_id = peer_id;
    data->authenticated = true;
    // The key this socket holds a seat of; "" when the gate let it in without one.
    data->license_key = lr == LicenseResult::Ok ? license_key_val : std::string();

    if (guest) {
        data->is_guest = true;
        begin_payer(state, data->acct, peer_id, breaker::Kind::Guest, limits().w_guest.start);
        auto now = std::chrono::steady_clock::now();
        data->last_binary_activity = now;
        data->minute_window_start = now;
        state.guest_sockets.insert(ws);
    }

    if (fetch) {
        data->is_fetch = true;
        begin_payer(state, data->acct, peer_id, breaker::Kind::Fetch, limits().w_fetch.start);
    }

    if (data->auth_timer) {
        us_timer_close(data->auth_timer);
        data->auth_timer = nullptr;
    }

    // A full v3 login may ask for a session: one to resume, or a fresh one.
    const bool wants_session = frame->version == 3 && !guest && !fetch;
    const char* resume_failed = nullptr;
    if (wants_session && frame->session != "new") {
        // Only this device's own session can be named, so a sid of anyone else's is
        // answered exactly like one that never existed.
        auto it = state.sessions.find(peer_id);
        if (it == state.sessions.end() || !session::sid_equal(it->second.sid, frame->session)) {
            resume_failed = "unknown";
        } else if (!it->second.ring.can_resume_from(frame->in_h)) {
            resume_failed = "bad_h";
        } else if (old_clients::resume_is_old(old_clients::admits_every_app(state.limits.client_floor),
                                              it->second.restored,
                                              it->second.restored_pv)) {
            // Said as a lost session: the app logs in afresh and its joins are judged.
            resume_failed = "unknown";
        } else {
            resume_session(state, ws, data, it->second, frame->in_h, challenge);
            return true;
        }
    }

    // Supersede a stale duplicate connection. A client that reconnects (mobile
    // resume, network blip, TLS re-handshake) opens a NEW socket while its old
    // TCP socket may still be half-open — the relay won't notice the dead socket
    // until the idleTimeout fires. Without this, the old socket lingers in
    // peer_sockets + every room map; when it finally closes, cleanup_peer would
    // leave_room ALL of this peer's rooms and broadcast peer_left — evicting the
    // LIVE new socket from every room and telling friends the peer went offline
    // (the "Pixel left all rooms with no reconnect for ~14 min" churn). Fix: the
    // moment a newer socket authenticates for this peer_id, fully evict the old
    // one (its rooms + socket entry) and mark it superseded so its later close
    // is a no-op for the shared peer state. Only the genuinely live socket owns
    // the peer's presence. Fetch-mode peers never register in peer_sockets, so
    // they never supersede a full node (and vice-versa — full node wins).
    if (!data->is_fetch) {
        // Any other login of the device starts afresh: a session it still holds ends
        // first, its rooms left silently and its ring handed off as on expiry.
        end_session(state, peer_id);
        auto existing = state.peer_sockets.find(peer_id);
        if (existing != state.peer_sockets.end() && existing->second != ws) {
            SSLWebSocket* ghost = existing->second;
            ghost->getUserData()->superseded = true;
            // Evict the ghost's room memberships + socket entry, SILENTLY: the
            // peer is not leaving, it is right here on a newer socket and will
            // re-join immediately (WsEvent::Connected re-join loop). Emitting
            // peer_left for a peer that is demonstrably present is a lie that
            // observers act on — it tore down live media branches after an app
            // restart, which is why both the client and the forwarder engine
            // grew presence-flap tolerance. The successor's join broadcasts
            // peer_joined and a fresh members snapshot, so presence converges
            // without ever claiming a departure that did not happen.
            cleanup_peer(state, peer_id, ghost, /*suppress_peer_left=*/true);
            // Close the dead socket so it stops consuming a connection slot.
            ghost->end(1000, "superseded");
        }
        state.peer_sockets[peer_id] = ws;
        data->online_since = std::chrono::steady_clock::now();
        // Reset room bookkeeping for the new socket. MUST stay inside the
        // non-fetch branch: a fetch-mode auth for a peer whose full node is
        // connected used to wipe the FULL NODE's room set, so that node's
        // eventual close found nothing to leave_room — leaving room slots
        // pointing at a freed socket (no peer_left, and a dangling pointer for
        // every later fan-out to that room).
        state.peer_rooms[peer_id] = {};
    }

    if (wants_session) {
        mint_session(state, ws, data, challenge, resume_failed);
    } else if (!guest && !fetch) {
        // A full socket without a session pays from its own buckets, as a device.
        // Its answer stays as before: only a 0.13 client (v3, a session) paces.
        begin_payer(state, data->acct, peer_id, breaker::Kind::Full, fresh_credit(state, data));
        json ok = {{"type", "auth_ok"}};
        say_client_floor(state, ok);
        send_json(ws, ok);
    } else {
        json ok = {{"type", "auth_ok"}};
        say_client_floor(state, ok);
        send_json(ws, ok);
    }
    send_kill_signals(state, ws, peer_id);
    // privacy: no connection logging
    return true;
}

// Out with the auth, before any join: a device whose identity is gone may never join a
// room again, and a phone that only wakes for push (a fetch socket) has to act on it
// too. Every signal waiting: the device judges each, and its ack names the one it
// turned away by issuer and stamp.
static void send_kill_signals(RelayState& state, SSLWebSocket* ws, const std::string& peer) {
    const auto kills = state.kill_list.waiting(peer);
    for (const auto* kill : kills) {
        send_json(ws, {{"type", "kill_signal"},
                       {"blob", kill->blob},
                       {"issued_at_ms", kill->issued_at_ms},
                       {"issuer", kill->issuer}});
    }
    // Operational only: no peer id, no issuer, no blob.
    if (!kills.empty()) fprintf(stderr, "[kill] kill_signal delivered\n");
}

// --- Inbox mailbox (async friending) ---------------------------------------
//
// A friend request addressed to a STRANGER is addressed to their MASTER id, and
// no socket ever authenticates as a master — so the frame lands in
// offline_buffer[master]. A socket owns `inbox:{M}`, and is replayed M's mailbox,
// only while the relay's fold of every roster shown for M counts its device a
// member (design ID-1R, roster_book.h). The relay logs nothing about who
// deposited or read what (feedback_relay_rules).

static const RosterCrypto& relay_roster_crypto() {
    static const RosterCrypto c = roster_crypto();
    return c;
}

static int64_t wall_now_ms() {
    return static_cast<int64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::system_clock::now().time_since_epoch()).count());
}

// TTL-only mailbox replay: send the buffered frames for `mailbox_peer_id` that belong
// to `room` and this socket was not already replayed, and DO NOT remove them.
//
// Unlike replay_buffered_msgs (the device-keyed DM replay, which deletes on delivery),
// every sibling device of the master must collect the same request on its own, so a
// read never consumes the mailbox: each socket reads it once (PerSocketData::
// mailbox_mark), siblings each on their own socket. A re-join on the same socket used to
// replay it all again, turning a tiny join into the whole mailbox of egress (AR-36).
// `all` (a gapped resume, where any of it may have been lost) replays everything.
static void replay_mailbox_no_delete(SSLWebSocket* ws,
                                     const std::string& mailbox_peer_id,
                                     const std::string& room,
                                     RelayState& state,
                                     bool all = false) {
    auto it = state.offline_buffer.find(mailbox_peer_id);
    if (it == state.offline_buffer.end()) return;
    PerSocketData* data = ws->getUserData();
    const uint64_t from = all ? 0 : data->mailbox_mark;
    for (const auto& m : it->second) {
        if (m.room == room && m.seq > from) {
            // The mailbox keeps its copy, so the ring's never moves on expiry.
            send_stream(ws, m.frame, true, Meta{m.share});
            // A dropped write was never read: past one the mark stays where it is.
            if (!data->write_dropped && !data->write_dead) data->mailbox_mark = std::max(data->mailbox_mark, m.seq);
        }
    }
    // The byte budget is untouched on purpose: nothing left the buffer.
    // No logging — which device read whose mailbox is social-graph metadata.
}

static bool is_inbox_room(const std::string& room) {
    return room.rfind(INBOX_ROOM_PREFIX, 0) == 0;
}

static void announce_door_change(WsRoom& room, const Audience& aud, const std::string& room_name,
                                 const std::string& peer, const char* type);

// Owners of `room` that `state` (the held roster's fold) no longer counts lose the
// inbox at once; the owners left see them go. A stranger with a request pending
// learns neither which devices a person has nor when they are online (Audience).
static void purge_sibling_marks(RelayState& state, const roster::State& st);
static void forget_evicted_marks(RelayState& state);

static void drop_inbox_owners(RelayState& state, const std::string& room, const roster::State& st) {
    // The fold's own consequence, not the shower's work.
    breaker::Uncharged uncharged;
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;
    WsRoom& r = rit->second;
    std::vector<std::string> gone;
    for (const auto& owner : r.owners) {
        if (!st.is_member(owner)) gone.push_back(owner);
    }
    for (const auto& peer : gone) {
        r.owners.erase(peer);
        // A session holding the inbox keeps no owner flag the fold took back.
        auto sit = state.sessions.find(peer);
        if (sit != state.sessions.end()) {
            auto flag = sit->second.rooms.find(room);
            if (flag != sit->second.rooms.end()) flag->second = false;
        }
        // A device in grace already left presence, and so did a hidden one.
        auto pit = r.peers.find(peer);
        if (pit == r.peers.end() || pit->second->getUserData()->hidden) continue;
        // Through the room's log like every announcement, or a batched `+` could follow it.
        announce_door_change(r, audience(state, r, room), room, peer, "peer_left");
    }
}

// Whether `proof` opens `door` for `peer` in `room`, bound to the challenge `nonce` its
// socket logged in with (or its session was minted with). An empty nonce binds nothing.
static bool door_opens(const RelayState& state, const std::string& nonce, const std::string& peer,
                       const std::string& room, const std::string& door, const std::string& proof) {
    if (nonce.empty() || proof.size() != door_room::PROOF_TEXT_LEN) return false;
    const std::string msg = door_room::proof_message(state.door_domain, nonce, peer, room, door, state.door_key.text);
    return door_proof_opens(state.door_key, door, msg, proof);
}

// The peers presence may name to `peer` in `room` (presence_view.h): the ONE filter
// every roster, presence answer and digest reads. `peer_sees` says whether it sees the
// room at all.
static std::vector<std::string> visible_peers(const WsRoom& room, const Audience& aud, const std::string& peer,
                                              bool peer_sees) {
    std::vector<std::string> out;
    presence::for_each_visible(room.peers, peer, peer_sees, [&](const std::string& pid) { return aud.shares(pid, peer); },
                               [&](const std::string& pid, SSLWebSocket*) { out.push_back(pid); });
    return out;
}

// Whether a socket of `peer` sees `room` now: an inbox as an owner, a locked room as a prover.
static bool peer_sees_room(const WsRoom& room, const Audience& aud, const std::string& peer, bool owner) {
    return presence::viewer_sees(aud.inbox, owner, aud.locked, aud.locked && room.doors.sees(peer, aud.now_ms));
}

// The room as `peer` sees it now that it sees it: the visible peers, itself last.
static std::vector<std::string> roster_for(const WsRoom& room, const Audience& aud, const std::string& peer) {
    std::vector<std::string> out = visible_peers(room, aud, peer, true);
    out.push_back(peer);
    return out;
}

// Whether presence for `room` waits for `ws` (its session said inactive): `active`
// answers the room with a fresh `members`.
static bool presence_withheld_from(SSLWebSocket* ws, const std::string& room) {
    PerSocketData* data = ws->getUserData();
    if (!g_state) return false;
    const session::Session* s = live_session(*g_state, data);
    if (!s || !s->inactive) return false;
    data->presence_withheld.insert(room);
    return true;
}

static void write_presence(SSLWebSocket* ws, const std::vector<std::string>& frames) {
    for (const auto& f : frames) write_raw(ws, f, uWS::OpCode::TEXT);
}

// `viewer` (on `ws`) is sent what the room's log owes it now, before a `members` or a digest
// that must not run ahead of it, and counts as told. Only `send` writes: a viewer that did
// not see the room before (a new joiner, a socket back from grace) is only stamped.
static void flush_viewer(const std::string& room_name, WsRoom& r, const std::string& viewer, SSLWebSocket* ws,
                         bool send) {
    if (r.log.empty()) return;
    if (send && ws->getUserData()->presence_v == 2) {
        // The relay's own work, never the asker's or anyone's frame.
        breaker::Uncharged uncharged;
        std::vector<std::string> ev = r.log.slice(viewer);
        if (!ev.empty() && !presence_withheld_from(ws, room_name)) write_presence(ws, presence_batch::frames(room_name, ev));
    }
    r.log.stamp(viewer);
}

// The subjects `r`'s log names stop pointing at `room_name` (a flush, or the room going).
static void forget_log_subjects(RelayState& state, const std::string& room_name, const WsRoom& r) {
    for (const auto& subject : r.log.subjects()) {
        auto it = state.presence_subjects.find(subject);
        if (it == state.presence_subjects.end()) continue;
        it->second.erase(room_name);
        if (it->second.empty()) state.presence_subjects.erase(it);
    }
}

// Every batching viewer of `room` is told what the log holds, and the log is cleared.
static void flush_room(RelayState& state, const std::string& room_name, WsRoom& r) {
    if (r.log.empty()) {
        state.presence_pending.erase(room_name);
        return;
    }
    breaker::Uncharged uncharged;
    const Audience aud = audience(state, r, room_name);
    std::vector<std::string> shared;
    bool shared_built = false;
    for (const auto& [pid, sock] : r.peers) {
        const PerSocketData* d = sock->getUserData();
        if (d->is_guest || d->is_fetch || d->presence_v != 2 || !aud.sees(pid)) continue;
        if (r.log.plain_viewer(pid)) {
            if (!shared_built) {
                shared = presence_batch::frames(room_name, r.log.slice(std::string()));
                shared_built = true;
            }
            if (!shared.empty() && !presence_withheld_from(sock, room_name)) write_presence(sock, shared);
            continue;
        }
        std::vector<std::string> ev = r.log.slice(pid);
        if (!ev.empty() && !presence_withheld_from(sock, room_name)) {
            write_presence(sock, presence_batch::frames(room_name, ev));
        }
    }
    forget_log_subjects(state, room_name, r);
    state.presence_bytes -= std::min(state.presence_bytes, r.log.bytes());
    r.log.clear(steady_ms());
    state.presence_pending.erase(room_name);
}

// The ONE way a room leaves `ws_rooms`: what its log still holds goes untold (nobody is left,
// or everyone was told the room is gone) and nothing of it stays in the presence tables.
static void erase_room(RelayState& state, std::unordered_map<std::string, WsRoom>::iterator rit) {
    forget_log_subjects(state, rit->first, rit->second);
    state.presence_bytes -= std::min(state.presence_bytes, rit->second.log.bytes());
    state.presence_pending.erase(rit->first);
    state.ws_rooms.erase(rit);
}

static void flush_all_presence(RelayState& state) {
    const std::vector<std::string> rooms(state.presence_pending.begin(), state.presence_pending.end());
    for (const auto& room : rooms) {
        auto rit = state.ws_rooms.find(room);
        if (rit == state.ws_rooms.end()) {
            state.presence_pending.erase(room);
        } else {
            flush_room(state, room, rit->second);
        }
    }
}

// The rooms whose logs hold an event about `peer`, flushed before anything it sent is
// handled: nobody hears from a device before hearing it came.
static void flush_presence_of(RelayState& state, const std::string& peer) {
    auto it = state.presence_subjects.find(peer);
    if (it == state.presence_subjects.end()) return;
    const std::unordered_set<std::string> rooms = std::move(it->second);
    state.presence_subjects.erase(it);
    for (const auto& room : rooms) {
        auto rit = state.ws_rooms.find(room);
        if (rit != state.ws_rooms.end()) flush_room(state, room, rit->second);
    }
}

// The logs whose window ran out, and what all of them hold (a room erased took its log).
static void sweep_presence(RelayState& state) {
    if (state.presence_pending.empty()) return;
    const int64_t now = steady_ms();
    const std::vector<std::string> rooms(state.presence_pending.begin(), state.presence_pending.end());
    size_t held = 0;
    for (const auto& room : rooms) {
        auto rit = state.ws_rooms.find(room);
        if (rit == state.ws_rooms.end() || rit->second.log.empty()) {
            state.presence_pending.erase(room);
        } else if (now >= rit->second.log.due_ms()) {
            flush_room(state, room, rit->second);
        } else {
            held += rit->second.log.bytes();
        }
    }
    state.presence_bytes = held;
}

// `peer` is now seen in `room`, or no longer is: tell the other provers. The ONE place a
// `peer_joined`/`peer_left` is made (test_presence_batch's guard): a socket that asked for
// batches gets the change through the room's log, every other one a frame now. A
// forwarder's room pairs each member with the forwarder alone, so it is never batched.
static void announce_door_change(WsRoom& room, const Audience& aud, const std::string& room_name,
                                 const std::string& peer, const char* type) {
    const bool pairwise = fwd_room::forwarder_of(room_name).has_value();
    std::string frame;
    bool batching = false;
    breaker::Fanout fanout;
    for (const auto& [pid, sock] : room.peers) {
        const PerSocketData* d = sock->getUserData();
        if (pid == peer || d->is_guest || d->is_fetch || !aud.shares(pid, peer)) continue;
        if (!pairwise && d->presence_v == 2) {
            batching = true;
            continue;
        }
        if (frame.empty()) frame = json{{"type", type}, {"room", room_name}, {"peer_id", peer}}.dump();
        send_presence(sock, room_name, frame);
    }
    if (!batching || !g_state) return;
    RelayState& state = *g_state;
    bool flush_now = false;
    state.presence_bytes += room.log.append(std::string_view(type) == "peer_joined", peer, steady_ms(), flush_now);
    state.presence_subjects[peer].insert(room_name);
    state.presence_pending.insert(room_name);
    if (flush_now) {
        flush_room(state, room_name, room);
    } else if (state.presence_bytes > presence_batch::TOTAL_BYTES) {
        flush_all_presence(state);
    }
}

// A `members` for `viewer` in `room`: what the log owes it goes first (`flush`: it saw the
// room until now), so a snapshot never covers a change it was not sent.
static void send_members(SSLWebSocket* ws, const std::string& room_name, WsRoom& r, const std::string& viewer,
                         const std::string& text, bool flush, bool withholdable) {
    flush_viewer(room_name, r, viewer, ws, flush);
    if (withholdable) {
        send_presence(ws, room_name, text);
    } else {
        write_raw(ws, text, uWS::OpCode::TEXT);
    }
    r.log.stamp(viewer);
}

// The `members` snapshot `peer` is told for `room`: everyone it may know of there and
// itself last, or itself alone where it sees nobody (a non-owner of an inbox, a
// socket a locked room hides); `proved` for a locked room.
static json members_of(const RelayState& state, const std::string& room_name, const WsRoom& room,
                       const std::string& peer, bool owner) {
    const Audience aud = audience(state, room, room_name);
    const bool proved = !aud.locked || room.doors.sees(peer, aud.now_ms);
    std::vector<std::string> peers = visible_peers(room, aud, peer, peer_sees_room(room, aud, peer, owner));
    peers.push_back(peer);
    json j = {{"type", "members"}, {"room", room_name}, {"peers", peers}};
    if (aud.locked) j["proved"] = proved;
    return j;
}

// The identity a pending device counts as in /server-stats (state.h `people_online`),
// on its socket and its session, which hands it to the socket it resumes on.
static void note_pending(RelayState& state, PerSocketData* data, const std::string& master, uint64_t gen) {
    data->pending_identity = master;
    data->pending_gen = gen;
    if (session::Session* s = live_session(state, data)) {
        s->pending_identity = master;
        s->pending_gen = gen;
    }
}

// A changed fold judges the pending notes in the inbox again: a device it still holds
// pending, or now counts, keeps the identity under the new generation; any other loses it.
// A noted device outside the room lapses at the count instead (generation mismatch).
static void renote_pending(RelayState& state, const std::string& room, const std::string& master,
                           const roster::State& st, uint64_t gen) {
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;
    for (const auto& [peer, ws] : rit->second.peers) {
        PerSocketData* d = ws->getUserData();
        if (d->pending_identity != master) continue;
        const bool held = st.pending.count(peer) != 0 || st.is_member(peer);
        note_pending(state, d, held ? master : std::string(), held ? gen : 0);
    }
}

enum class InboxVerdict { NotOwner, Owner, Denied };

// Ownership of an `inbox:{M}` join that shows a roster (design ID-1R): the roster is
// folded into the one held for M and this socket owns the inbox only if its device
// is a member of the result. A roster that does not parse, is too big or names
// another master proves nothing, silently, like a plain join. For a listed M the
// fold's devices are learned and their purge queued (deny_settle); `Denied` only when
// the shower's own device is one of them, so a roster replayed from anyone else's
// socket is answered as before (review D4). Never closes anything here: the caller
// still holds this socket (review D1).
static InboxVerdict inbox_owner_by_roster(PerSocketData* data, const std::string& room,
                                          const json& roster_json, RelayState& state) {
    if (data->is_guest || !is_inbox_room(room)) return InboxVerdict::NotOwner;
    std::optional<roster::Roster> shown = roster::from_json(roster_json);
    // Measured as the relay would hold it, never by walking the client's own JSON again.
    if (!shown || roster::to_json(*shown).dump().size() > roster::MAX_ROSTER_BYTES) return InboxVerdict::NotOwner;
    const std::string master = room.substr(sizeof(INBOX_ROOM_PREFIX) - 1);
    RosterBook::Shown r = state.roster_book.show(master, *shown, data->peer_id, socket_share(state, data),
                                                 wall_now_ms(), relay_roster_crypto());
    if (r.changed) {
        drop_inbox_owners(state, room, r.state);
        renote_pending(state, room, master, r.state, r.gen);
        purge_sibling_marks(state, r.state);
    }
    forget_evicted_marks(state);
    // Only the fold of a roster for this very master, signed by it, can name the device.
    if (!r.member && r.state.pending.count(data->peer_id)) note_pending(state, data, master, r.gen);
    // Learned from the fold only, never the roster as shown: a pending join counts once
    // the device itself consented, so nobody can name an innocent device (review D5).
    for (auto& fresh : state.deny.learn_fold(master, r.state.members, r.state.pending)) {
        state.deny.purge_due.push_back(std::move(fresh));
    }
    if (state.deny.peer_denied(data->peer_id)) return InboxVerdict::Denied;
    return r.member ? InboxVerdict::Owner : InboxVerdict::NotOwner;
}

// The DMs (the 0x06 kinds offline_buffer takes on expiry) that the device's session in grace
// holds for `room`, for that device's own fetch socket, once per socket and room. Uncounted
// and left in the ring: the resume replays them too, and the receiver dedups by message id.
static void replay_grace_directs(SSLWebSocket* ws, PerSocketData* data, const std::string& room,
                                 RelayState& state, std::vector<uint64_t>& stamps) {
    const session::Session* s = grace_session(state, data->peer_id);
    if (!s || !data->grace_reads.first(room)) return;
    for (const session::Frame& f : s->ring.entries()) {
        if (f.tombstone() || !f.bytes || f.room != room) continue;
        if (f.kind != session::Kind::Direct && f.kind != session::Kind::DirectImage) continue;
        write_raw(ws, *f.bytes, f.binary ? uWS::OpCode::BINARY : uWS::OpCode::TEXT);
        stamps.push_back(f.budget_seq);
    }
}

// A push fetch was just written the messages `stamps`. Written is not read: the wakes
// waiting for them end only once the phone answers a ping behind them and then closes in
// order (end_fetch_reads). Every released client's WebSocket library answers pings.
static FetchReading begin_fetch_read(SSLWebSocket* ws, const std::vector<uint64_t>& stamps) {
    PerSocketData* data = ws->getUserData();
    if (data->write_dropped) return {};
    const auto now = std::chrono::steady_clock::now();
    const auto ping = data->fetch_proof.wrote(stamps, now);
    if (!ping) return {};
    // The relay's own question, never charged to whoever wrote the message.
    breaker::Uncharged uncharged;
    write_raw(ws, *ping, uWS::OpCode::PING);
    if (data->write_dropped) return {};
    return {&data->fetch_proof.written(), data->fetch_proof.owes_since(now) + FETCH_READ_WAIT};
}

// The push fetch that alone holds `peer`'s slot in `room`, or null. It may be done reading,
// so what it is sent is kept, and wakes the phone unless the fetch proves it read it.
static SSLWebSocket* fetch_slot(const WsRoom& room, const std::string& peer) {
    auto it = room.peers.find(peer);
    return it != room.peers.end() && it->second->getUserData()->is_fetch ? it->second : nullptr;
}

// Whether a direct for `target` in a room finds nobody there to hand it to. An inbox is its
// owners' alone and a push fetch owns nothing, so a device whose fetch sits in one is as far
// away as with no fetch: the direct is kept for it and wakes its phone.
static bool slot_empty(const WsRoom& room, const Audience& aud, const std::string& target) {
    return !room.peers.count(target) || (!aud.reachable(target) && fetch_slot(room, target));
}

// Copies a push fetch proved it read leave the device's queue, like the ones its join took.
static void drop_read_copies(RelayState& state, const std::string& device, const std::vector<uint64_t>& read) {
    auto it = state.offline_buffer.find(device);
    if (it == state.offline_buffer.end() || read.empty()) return;
    auto& q = it->second;
    q.erase(std::remove_if(q.begin(), q.end(), [&](const RelayState::BufferedMsg& m) {
        if (!std::binary_search(read.begin(), read.end(), m.seq)) return false;
        state.buffer_index.released(m.seq);
        return true;
    }), q.end());
    if (q.empty()) state.offline_buffer.erase(it);
}

// The fetch socket is gone. `in_order` = the client ended it with a close frame, as a fetch
// that finished does and one that was killed does not.
static void end_fetch_reads(RelayState& state, const PerSocketData* data, bool in_order) {
    if (data->fetch_proof.written().empty()) return;
    const auto read = data->fetch_proof.read();
    state.dm_pace.fetched(data->peer_id, read, in_order);
    state.channel_pace.fetched(data->peer_id, read, in_order);
    if (in_order) drop_read_copies(state, data->peer_id, read);
}

// `inbox_roster` may be null: a plain JoinRoom carries none. It is only consulted
// for an `inbox:` room, `door_proof` (empty = none) only for a door-locked server room.
// `pv` (0 = absent) fixes how this socket learns presence at its first join; `have` says it
// holds a told view of the room (a re-join may then get the short answer).
static void handle_join(SSLWebSocket* ws, PerSocketData* data,
                         const std::string& room, RelayState& state,
                         const json* inbox_roster = nullptr,
                         const std::string& door_proof = std::string(), int pv = 0, bool have = false) {
    if (!is_valid_room_code(room)) {
        send_json(ws, {{"type", "error"}, {"error", "Invalid room code"}});
        return;
    }
    // A denied server's or meeting's room is never formed again: no slot, no roster
    // fold, no door judged.
    if (state.deny.server_denied(room)) {
        send_json(ws, room_denied(room));
        return;
    }

    auto pit = state.peer_rooms.find(data->peer_id);
    size_t max_rooms = data->is_guest ? MAX_GUEST_ROOMS : MAX_ROOMS_PER_PEER;
    size_t held_rooms = data->is_fetch ? data->fetch_rooms.size()
                        : (pit != state.peer_rooms.end() ? pit->second.size() : 0);
    if (held_rooms >= max_rooms) {
        send_json(ws, {{"type", "error"}, {"error", data->is_guest ? "Guest room limit reached" : "Too many rooms"}});
        return;
    }

    // A shown roster decides on its own; only a plain re-join keeps an owner an owner.
    const bool shown = inbox_roster != nullptr;
    const InboxVerdict verdict =
        shown ? inbox_owner_by_roster(data, room, *inbox_roster, state) : InboxVerdict::NotOwner;
    if (verdict == InboxVerdict::Denied) {
        // Closed before any room is touched: past the close its user data is gone.
        close_once(ws, 1008, "account_denied", ACCOUNT_DENIED);
        return;
    }
    const bool proved = verdict == InboxVerdict::Owner;

    auto& ws_room = state.ws_rooms[room];

    // A fetch socket is the device's own push isolate: it takes delivery for the
    // device only while no full socket of it holds the slot (the full node's slot
    // must survive the isolate's close), and it learns nothing about the room: no
    // roster, no presence, and nobody learns of it.
    if (data->is_fetch) {
        auto held = ws_room.peers.find(data->peer_id);
        bool full_holds = held != ws_room.peers.end() && held->second != ws &&
                          !held->second->getUserData()->is_fetch;
        // What the device itself is owed is never charged to it (breaker.h).
        breaker::Uncharged own_data;
        if (!full_holds) {
            ws_room.peers[data->peer_id] = ws;
            data->fetch_rooms.insert(room);
            std::vector<uint64_t> stamps;
            replay_buffered_msgs(ws, data->peer_id, room, state, &stamps);
            // A DM for a device in grace waits in its ring, not in offline_buffer, so the
            // push isolate a wake started would find nothing; an inbox only once proved.
            if (!is_inbox_room(room) || proved) replay_grace_directs(ws, data, room, state, stamps);
            const FetchReading fetch = begin_fetch_read(ws, stamps);
            if (fetch.written) {
                state.dm_pace.fetching(data->peer_id, *fetch.written, fetch.until);
                state.channel_pace.reading(data->peer_id, room, fetch);
            }
        }
        if (proved) {
            replay_mailbox_no_delete(ws, room.substr(sizeof(INBOX_ROOM_PREFIX) - 1), room, state);
        }
        return;
    }

    if (data->presence_v == 0 && !data->is_guest) {
        data->presence_v = pv == 2 ? 2 : 1;
        if (session::Session* s = live_session(state, data)) s->presence_v = data->presence_v;
        // A socket that took single frames until now (a session back from a snapshot) was sent
        // every change its rooms' logs hold: its slices start after them (review C4).
        if (data->presence_v == 2) {
            if (auto pr = state.peer_rooms.find(data->peer_id); pr != state.peer_rooms.end()) {
                for (const auto& held : pr->second) {
                    auto rit = state.ws_rooms.find(held);
                    if (rit != state.ws_rooms.end()) rit->second.log.stamp(data->peer_id);
                }
            }
        }
    }
    const bool inbox = is_inbox_room(room);
    // A socket that proved it once stays an owner through a plain re-join (the
    // client refreshes rooms without the proof); a new socket proves again.
    auto held_slot = ws_room.peers.find(data->peer_id);
    const bool already_owner = inbox && !shown && held_slot != ws_room.peers.end() && held_slot->second == ws &&
                               ws_room.owners.count(data->peer_id) != 0;
    const bool owner = inbox && (already_owner || proved);

    // A door-locked room: only a socket that proves the newest door sees it.
    const LockLink* lock = room_lock(state, room);
    const int64_t now_ms = steady_ms();
    const bool same_socket = held_slot != ws_room.peers.end() && held_slot->second == ws;
    bool saw_before = false;
    bool door_ok = true;
    if (lock) {
        saw_before = same_socket && ws_room.doors.sees(data->peer_id, now_ms);
        const std::string proof = data->is_guest ? std::string() : door_proof;
        const bool opens =
            !proof.empty() && door_opens(state, data->door_nonce, data->peer_id, room, lock->door, proof);
        door_ok = ws_room.doors.join(data->peer_id, proof, opens, same_socket, now_ms, data->group);
    }
    const bool visible = (!inbox || owner) && door_ok;
    const Audience aud = audience(state, ws_room, room);

    // Whether the room saw this socket before the join and sees it after: a join is announced
    // iff it makes the socket visible, a leave iff it hides it (an inbox owner whose re-shown
    // roster no longer counts). Guests, fetch and hidden sockets are announced by nothing.
    auto prev = ws_room.peers.find(data->peer_id);
    const bool prev_present = prev != ws_room.peers.end() && !prev->second->getUserData()->is_fetch;
    const bool announced = !data->is_guest && !data->is_fetch && !data->hidden;
    const bool was_visible =
        prev_present && (!lock || saw_before) && (!inbox || ws_room.owners.count(data->peer_id) != 0);
    // It saw the room until now on this very socket: what the log owes it goes before its answer.
    const bool viewer_before = same_socket && was_visible;

    // Add peer to room
    ws_room.peers[data->peer_id] = ws;
    if (owner) {
        ws_room.owners.insert(data->peer_id);
        data->inbox_identity = room.substr(sizeof(INBOX_ROOM_PREFIX) - 1);
    } else {
        ws_room.owners.erase(data->peer_id);
    }

    // Track room on peer
    state.peer_rooms[data->peer_id].insert(room);
    if (session::Session* s = live_session(state, data)) s->rooms[room] = owner;

    // The answer to its own join, so an inactive session is told it too. A batching socket
    // that held a told view and still sees the room gets the digest of the roster instead of
    // the roster: its client compares it with what it was told when it reads the answer, and
    // re-joins without `have` on any difference (a lost frame).
    const session::Session* own = live_session(state, data);
    const bool short_answer = have && data->presence_v == 2 && viewer_before && visible && !data->hidden &&
                              !data->presence_withheld.count(room) && !(own && own->inactive);
    json members_msg;
    size_t listed = 0;
    if (short_answer) {
        const presence::Digest d = presence::digest_of(
            ws_room.peers, data->peer_id, true, [&](const std::string& pid) { return aud.shares(pid, data->peer_id); });
        members_msg = {{"type", "members"}, {"room", room}, {"digest", d.sum}, {"count", d.count}};
        listed = static_cast<size_t>(d.count) + 1;
    } else {
        std::vector<std::string> all_peers = visible_peers(ws_room, aud, data->peer_id, visible);
        if (!data->is_guest) all_peers.push_back(data->peer_id);
        listed = all_peers.size();
        members_msg = {{"type", "members"}, {"room", room}, {"peers", std::move(all_peers)}};
    }
    if (lock) members_msg["proved"] = door_ok;
    send_members(ws, room, ws_room, data->peer_id, members_msg.dump(), viewer_before, /*withholdable=*/false);
    breaker::bump(static_cast<int64_t>((listed + breaker::IDS_PER_W - 1) / breaker::IDS_PER_W));

    if (announced && !was_visible && visible) {
        announce_door_change(ws_room, aud, room, data->peer_id, "peer_joined");
    } else if (announced && was_visible && !visible) {
        announce_door_change(ws_room, aud, room, data->peer_id, "peer_left");
    }

    // Full-app join: the app is (re)synced from here, so this server's channel pushes
    // start over at their first gap.
    if (!data->is_guest && !data->is_fetch) state.channel_pace.reset(data->peer_id, room);

    // Replay any buffered offline messages for this peer in this room.
    // Works for both fetch-mode (FCM wake) and full-node joins. Guests never
    // have offline buffers (they don't register push tokens).
    // Its own held data: every copy was paid for by whoever deposited it.
    breaker::Uncharged own_data;
    if (!data->is_guest) {
        replay_buffered_msgs(ws, data->peer_id, room, state);
    }

    // ...and, IN ADDITION, the master's mailbox when this join proved it owns
    // one. Device-keyed replay above is unchanged and still deletes on
    // delivery; the mailbox replay is TTL-only.
    if (owner) {
        replay_mailbox_no_delete(ws, room.substr(sizeof(INBOX_ROOM_PREFIX) - 1), room, state);
    }
}

// Remove `peer_id` from `room`. If `expected_ws` is non-null, only erase the
// room slot when it currently points at that exact socket — this prevents a
// stale/superseded duplicate connection from erasing the LIVE socket's room
// membership (the room slot may have already been overwritten by the newer
// socket's re-join). Pass nullptr to force the erase (used by the supersede
// path, where the ghost IS the slot owner being evicted).
static void leave_room(RelayState& state, const std::string& peer_id,
                        const std::string& room,
                        SSLWebSocket* expected_ws = nullptr,
                        bool suppress_peer_left = false) {
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;

    if (expected_ws != nullptr) {
        auto pit = rit->second.peers.find(peer_id);
        if (pit == rit->second.peers.end() || pit->second != expected_ws) {
            // The live socket already owns this room slot (or the peer isn't in
            // it). Do NOT erase or broadcast peer_left — the peer is still here.
            return;
        }
    }

    // Check visibility BEFORE erasing from room
    bool leaving_peer_invisible = is_invisible_in_room(state, peer_id, room) ||
                                  !audience(state, rit->second, room).sees(peer_id);

    rit->second.peers.erase(peer_id);
    // The device's fetch socket leaving keeps what its session in grace holds here.
    if (!rit->second.held.count(peer_id)) {
        rit->second.owners.erase(peer_id);
        rit->second.doors.leave(peer_id);
    }

    bool should_notify = !rit->second.peers.empty();

    // A room some session in grace holds stays, so delivery still finds it.
    if (!should_notify && rit->second.held.empty()) {
        erase_room(state, rit);
    }

    auto pit = state.peer_rooms.find(peer_id);
    if (pit != state.peer_rooms.end()) {
        pit->second.erase(room);
    }

    if (suppress_peer_left && should_notify && !leaving_peer_invisible) {
        // The peer did NOT leave — a newer socket of the SAME peer_id is
        // authenticating right now and will re-join. Broadcasting peer_left
        // here is a lie that observers act on: clients tore down live media
        // branches on it (the ~85 s post-restart "ghost eviction" that the
        // client- and forwarder-side presence-flap tolerance had to defend
        // against). Erase the slot, stay silent; the successor's join
        // broadcasts peer_joined and refreshes the members snapshot.
        if (g_diag) g_diag->ghost_left_suppressed++;
    } else if (should_notify && !leaving_peer_invisible) {
        auto rit2 = state.ws_rooms.find(room);
        if (rit2 != state.ws_rooms.end()) {
            announce_door_change(rit2->second, audience(state, rit2->second, room), room, peer_id, "peer_left");
        }
    }
}

// Push-sidecar notifier — a few persistent worker threads draining a fair queue
// (push_queue.h), never a thread per push: that churned during DM/file-sync bursts.
// The job is one blocking HTTP POST to localhost.
namespace {

struct PushJob {
    std::string device;  // who holds the token; never posted
    std::string token;
    std::string platform;
    std::string sender;
    // Channel pushes only (empty/false for DM pushes):
    std::string server;   // server room code
    std::string channel;  // channel_id
    bool mention = false;
};

// Cap the backlog so a wedged/slow sidecar can't grow the queue unbounded during
// a flood (push is best-effort; the DM still delivers).
constexpr size_t PUSH_QUEUE_MAX = 4096;
// One endpoint that never answers holds a worker for the whole PUSH_WAIT.
constexpr size_t PUSH_WORKERS = 4;
constexpr std::chrono::milliseconds PUSH_WAIT{2000};
// A stopping relay posts everything it holds in PUSH_DRAIN: more workers, none waiting long
// for an answer (the sidecar finishes a post whose caller left). Each line's bound is past
// what that time can post, since every job copies its token.
constexpr size_t PUSH_STOP_WORKERS = 16;
constexpr std::chrono::milliseconds PUSH_STOP_WAIT{250};
constexpr size_t PUSH_STOP_MAX = 16384;
static std::atomic<int64_t> g_push_wait_ms{PUSH_WAIT.count()};

// The sidecar's port (Config::push_port), set before the first push is queued.
static std::atomic<uint16_t> g_push_port{push_port::DEFAULT};

// Tokens the push service no longer knows, on their way from the workers to the loop
// thread. Never freed: a worker may outlive the statics (push_queue.h).
struct GoneTokens {
    static constexpr size_t MAX = 1024;  // the next push to a token past it reports it again
    std::mutex mtx;
    std::vector<std::pair<std::string, std::string>> list;  // device, token
};
static GoneTokens& g_gone = *new GoneTokens;

void deliver_push(const PushJob& job) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return;

    const int64_t wait_ms = g_push_wait_ms.load();
    struct timeval tv{};
    tv.tv_sec = wait_ms / 1000;
    tv.tv_usec = (wait_ms % 1000) * 1000;
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));

    struct sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(g_push_port.load());
    inet_pton(AF_INET, "127.0.0.1", &addr.sin_addr);

    if (connect(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
        close(fd);
        return;
    }

    json body = {{"token", job.token}, {"platform", job.platform}, {"sender", job.sender}};
    if (!job.server.empty()) {
        body["server"] = job.server;
        body["channel"] = job.channel;
        body["mention"] = job.mention;
    }
    std::string payload = body.dump();

    // Shared secret for the loopback hop to the push sidecar. The sidecar holds
    // the Firebase Admin credential, so binding to 127.0.0.1 is a reachability
    // limit, not an authorization one: any local process could otherwise post
    // arbitrary tokens through it. Read once; empty (unset) sends no header and
    // the sidecar stays open, so either side can be deployed alone.
    // Never freed, like g_gone.
    static const std::string& push_token = *[] {
        const char* t = getenv("HOLLOW_PUSH_TOKEN");
        return new std::string(t ? t : "");
    }();

    std::string req = "POST /push HTTP/1.1\r\n"
                      "Host: 127.0.0.1\r\n"
                      "Content-Type: application/json\r\n";
    if (!push_token.empty()) {
        req += "X-Push-Token: " + push_token + "\r\n";
    }
    req += "Content-Length: " + std::to_string(payload.size()) + "\r\n"
           "Connection: close\r\n\r\n" + payload;

    send(fd, req.data(), req.size(), MSG_NOSIGNAL);
    char buf[128];
    const ssize_t got = recv(fd, buf, sizeof(buf), 0);
    close(fd);

    // 410 = the push service says this token is gone (push-sidecar/index.js).
    const std::string_view answer(buf, got > 0 ? static_cast<size_t>(got) : 0);
    if (answer.size() >= 12 && answer.substr(0, 7) == "HTTP/1." && answer.substr(8, 4) == " 410") {
        std::lock_guard<std::mutex> lock(g_gone.mtx);
        if (g_gone.list.size() < GoneTokens::MAX) g_gone.list.emplace_back(job.device, job.token);
    }
}

PushQueue<PushJob> g_push_queue(PUSH_QUEUE_MAX, deliver_push, PUSH_WORKERS);

} // namespace

bool drain_pushes() { return g_push_queue.drain(PUSH_DRAIN); }

static std::string build_direct_frame(std::string_view room,
                                       std::string_view sender,
                                       std::string_view payload) {
    return binary_frame::direct_frame(room, sender, payload);
}

// Drop the frame `seq` wherever it sits, keeping every byte counter in step.
static void drop_frame(RelayState& state, uint64_t seq, const OfflineIndex::Loc& loc) {
    if (loc.is_topic) {
        auto it = state.topic_buffers.find(loc.key);
        if (it != state.topic_buffers.end()) {
            auto& tb = it->second;
            for (auto f = tb.frames.begin(); f != tb.frames.end(); ++f) {
                if (f->seq != seq) continue;
                tb.bytes -= std::min(tb.bytes, f->frame.size());
                tb.frames.erase(f);
                break;
            }
        }
    } else {
        auto it = state.offline_buffer.find(loc.key);
        if (it != state.offline_buffer.end()) {
            auto& q = it->second;
            for (auto m = q.begin(); m != q.end(); ++m) {
                if (m->seq != seq) continue;
                q.erase(m);
                break;
            }
            if (q.empty()) state.offline_buffer.erase(it);
        }
    }
    // A frame a session's ring holds is buried there by released() itself.
    state.buffer_index.released(seq);
}

// Remove one ring, keeping the byte budget, the ring ledger and the per-server
// count in step. Returns the iterator past it.
static std::unordered_map<std::string, RelayState::TopicBuffer>::iterator
erase_topic_buffer(RelayState& state, std::unordered_map<std::string, RelayState::TopicBuffer>::iterator it) {
    for (const auto& f : it->second.frames) state.buffer_index.released(f.seq);
    auto c = state.topic_buffers_per_room.find(ring_auth::ring_namespace(it->first));
    if (c != state.topic_buffers_per_room.end()) {
        if (c->second <= 1) state.topic_buffers_per_room.erase(c);
        else c->second--;
    }
    state.ring_ledger.remove(it->first);
    return state.topic_buffers.erase(it);
}

// Global-budget eviction: the oldest frame of the address share holding the most,
// so a flood only ever evicts itself.
static void evict_over_budget(RelayState& state) {
    while (state.buffer_index.bytes() > MAX_BUFFER_TOTAL_BYTES) {
        auto victim = state.buffer_index.victim();
        if (!victim) break;
        drop_frame(state, victim->first, victim->second);
    }
}

void enforce_buffer_budget(RelayState& state) {
    evict_over_budget(state);
}

// NOTE: there is deliberately NO per-minute rate limit on the offline-buffer
// deposit paths. Rate limiting the relay silently drops messages and breaks CRDT
// sync — a reconnection burst (key exchange + SyncRequests + profiles to every
// offline friend at once) legitimately exceeds any threshold worth setting, and
// a channel post legitimately fans one frame per offline member. Buffer abuse is
// bounded by fair-share eviction below and in evict_over_budget (a flooder evicts
// only itself) plus the existing push debounce, none of which can drop a
// legitimate message. See feedback_relay_rules.

// Buffer an offline DM frame for later replay when the target joins its DM room.
// RAM only, ciphertext only. Capped per target (the address share holding the
// most slots pays first) and by the global byte budget. The target is a map key
// the sender typed, which is why every frame weighs its overhead too. Returns the frame's
// stamp, 0 when nothing is kept.
static uint64_t buffer_offline_msg(const std::string& target_peer_id,
                               const std::string& room,
                               std::string frame, RelayState& state,
                               const std::string& sender, uint64_t share,
                               bool is_image = false, bool is_channel = false, bool quiet = false) {
    // Nothing is kept for a denied room, nor for a denied identity or device, which can
    // never collect it: the second layer behind the direct handlers' own room checks. Nor
    // from one: a ring's hand-off would bring back what the purge took (decision 3).
    if (state.deny.server_denied(room) || state.deny.peer_denied(target_peer_id) || state.deny.peer_denied(sender)) {
        return 0;
    }
    breaker::bump(1);
    auto& q = state.offline_buffer[target_peer_id];
    uint64_t seq = state.buffer_index.stamp(target_peer_id, false, share, frame.size());
    q.push_back({room, std::move(frame), sender, std::chrono::steady_clock::now(),
                 is_image, is_channel, seq, share, quiet});
    // Three independent caps: DM text, inlined-image and channel frames evict
    // separately so a chatty server never pushes out buffered DMs (and
    // vice-versa).
    auto count_kind = [&](bool img, bool chan) {
        size_t n = 0;
        for (const auto& m : q) if (m.is_image == img && m.is_channel == chan) n++;
        return n;
    };
    // FAIR-SHARE eviction: drop the oldest frame of whichever address share
    // occupies the most slots of this kind (among equals, the oldest frame),
    // instead of the globally oldest. With one sender this is plain oldest-first.
    // Under contention a flooder can only ever evict ITSELF, however many
    // throwaway identities it sends from: the defence against junk buffered at a
    // peer_id until every genuine message waiting there has been pushed out.
    //
    // Deliberately NOT a flat per-sender cap: the caps here are legitimately
    // reachable by ONE sender (100 baseline, 500 opted-in), so a fixed share
    // would silently truncate a real conversation with an offline friend.
    auto drop_oldest_kind = [&](bool img, bool chan) {
        std::unordered_map<uint64_t, size_t> counts;
        size_t most = 0;
        for (const auto& m : q) {
            if (m.is_image == img && m.is_channel == chan) most = std::max(most, ++counts[m.share]);
        }
        for (auto it = q.begin(); it != q.end(); ++it) {
            if (it->is_image == img && it->is_channel == chan && counts[it->share] == most) {
                state.buffer_index.released(it->seq);
                q.erase(it);
                return;
            }
        }
    };
    // Opted-in peers get the extended text/FileHeader window and a multi-image
    // window; the channel-push cap stays at the push baseline regardless.
    bool opted_in = state.offline_optin.count(target_peer_id) != 0;
    size_t text_cap = opted_in ? MAX_OPTIN_MSGS_PER_PEER : MAX_BUFFERED_MSGS_PER_PEER;
    size_t image_cap = opted_in ? MAX_OPTIN_IMAGES_PER_PEER : MAX_BUFFERED_IMAGES_PER_PEER;
    while (count_kind(false, false) > text_cap)                             drop_oldest_kind(false, false);
    while (count_kind(true, false)  > image_cap)                            drop_oldest_kind(true, false);
    while (count_kind(false, true)  > MAX_BUFFERED_CHANNEL_MSGS_PER_PEER)   drop_oldest_kind(false, true);
    evict_over_budget(state);
    // No per-message logging — the relay must not record who buffers what for whom
    // (peer_id + room = social-graph metadata). Privacy-preserving by design.
    return seq;
}

// Replay any buffered messages for `peer_id` that belong to `room`, sending
// them to `ws`. Delivered entries are removed. `stamps` is a push fetch's: theirs are added
// to it, and the wakes waiting for them marked (wake_pace.h, taken).
static void replay_buffered_msgs(SSLWebSocket* ws, const std::string& peer_id,
                                 const std::string& room, RelayState& state,
                                 std::vector<uint64_t>* stamps) {
    auto it = state.offline_buffer.find(peer_id);
    if (it == state.offline_buffer.end()) return;

    auto& q = it->second;
    std::deque<RelayState::BufferedMsg> remaining;
    for (auto& m : q) {
        if (m.room == room) {
            // Unacked when the session ends, it goes back where it came from; a quiet one
            // nowhere, and taking it keeps no wake.
            const session::Kind kind = m.quiet        ? session::Kind::Other
                                       : m.is_image   ? session::Kind::DirectImage
                                       : m.is_channel ? session::Kind::ChannelCopy
                                                      : session::Kind::Direct;
            send_stream(ws, m.frame, true, Meta{m.share, kind, m.room});
            state.buffer_index.released(m.seq);
            if (stamps) {
                stamps->push_back(m.seq);
                if (!m.is_channel && !m.quiet) state.dm_pace.taken(peer_id, m.sender);
            }
        } else {
            remaining.push_back(std::move(m));
        }
    }
    q = std::move(remaining);
    if (q.empty()) {
        state.offline_buffer.erase(it);
    }
}

// Evict offline-buffer entries older than the TTL. Drops empty per-peer queues.
// Opted-in peers keep text/FileHeader frames for their registered retention;
// inlined-image frames always expire at the 24h push baseline (no media bytes
// in the extended tier). Also sweeps topic buffers + idle registrations.
void sweep_offline_buffer(RelayState& state) {
    auto now = std::chrono::steady_clock::now();
    size_t evicted = 0;
    for (auto it = state.offline_buffer.begin(); it != state.offline_buffer.end(); ) {
        auto& q = it->second;
        int64_t retention = OFFLINE_BUFFER_TTL_SECS;
        auto oit = state.offline_optin.find(it->first);
        if (oit != state.offline_optin.end()) retention = oit->second;
        std::deque<RelayState::BufferedMsg> kept;
        for (auto& m : q) {
            auto age = std::chrono::duration_cast<std::chrono::seconds>(now - m.at).count();
            // Images never outlive the push baseline; channel-push copies and
            // text ride the peer's retention (default = baseline).
            int64_t ttl = m.is_image ? std::min<int64_t>(OFFLINE_BUFFER_TTL_SECS, retention) : retention;
            if (age >= ttl) {
                state.buffer_index.released(m.seq);
                evicted++;
            } else {
                kept.push_back(std::move(m));
            }
        }
        q = std::move(kept);
        if (q.empty()) {
            it = state.offline_buffer.erase(it);
        } else {
            ++it;
        }
    }
    // Topic ring buffers: retention expiry, then drop registrations no member has
    // refreshed for TOPIC_BUFFER_IDLE_EXPIRE_SECS. A frame keeps the shorter of the
    // ring's retention now and the one it arrived under, so frames can expire out
    // of order and the whole ring is walked.
    for (auto it = state.topic_buffers.begin(); it != state.topic_buffers.end(); ) {
        auto& tb = it->second;
        for (auto f = tb.frames.begin(); f != tb.frames.end(); ) {
            auto age = std::chrono::duration_cast<std::chrono::seconds>(now - f->at).count();
            int64_t keep = f->retention_secs > 0 ? std::min(tb.retention_secs, f->retention_secs)
                                                 : tb.retention_secs;
            if (age >= keep) {
                tb.bytes -= std::min(tb.bytes, f->frame.size());
                state.buffer_index.released(f->seq);
                f = tb.frames.erase(f);
                evicted++;
            } else {
                ++f;
            }
        }
        // A cleared registration that has finished draining is done — reap it
        // now rather than holding an empty slot until the 7-day idle expiry.
        auto idle = std::chrono::duration_cast<std::chrono::seconds>(
            now - tb.last_registered).count();
        if ((!tb.accepting && tb.frames.empty()) || idle >= TOPIC_BUFFER_IDLE_EXPIRE_SECS) {
            it = erase_topic_buffer(state, it);
        } else {
            ++it;
        }
    }
    if (evicted > 0) {
        fprintf(stderr, "[push] Swept %zu expired buffered msg(s)\n", evicted);
    }
    state.dm_pace.sweep(now);
    state.channel_pace.sweep(now);
}

void sweep_kill_list(RelayState& state) {
    state.kill_list.sweep(std::chrono::steady_clock::now());
}

// The door grace of `room` that ran out by `now_ms`: those who stopped seeing are told,
// and so is everyone who saw them. Whether provers are still in their grace.
static bool expire_door_grace(RelayState& state, const std::string& room, WsRoom& r, int64_t now_ms) {
    // A time's consequence: whoever asks first must not pay for others' door graces.
    breaker::Uncharged uncharged;
    const Audience aud = audience(state, r, room);
    // A lock gone from the relay leaves the room open: nobody to hide anyone from.
    for (const auto& peer : r.doors.expire(now_ms)) {
        auto pit = r.peers.find(peer);
        // A session in grace left presence already; its fetch socket learns nothing.
        if (!aud.locked || pit == r.peers.end() || pit->second->getUserData()->is_fetch) continue;
        // So did a hidden device, which still learns it stopped seeing.
        if (!pit->second->getUserData()->hidden) announce_door_change(r, aud, room, peer, "peer_left");
        send_members(pit->second, room, r, peer,
                     json{{"type", "members"}, {"room", room}, {"peers", json::array({peer})}, {"proved", false}}.dump(),
                     /*flush=*/true, /*withholdable=*/true);
    }
    return r.doors.in_grace();
}

void sweep_door_grace(RelayState& state) {
    const int64_t now_ms = steady_ms();
    for (auto it = state.door_grace_rooms.begin(); it != state.door_grace_rooms.end();) {
        auto rit = state.ws_rooms.find(*it);
        if (rit == state.ws_rooms.end()) {
            it = state.door_grace_rooms.erase(it);
            continue;
        }
        it = expire_door_grace(state, rit->first, rit->second, now_ms) ? std::next(it) : state.door_grace_rooms.erase(it);
    }
}

// Muted DM senders ride the reserved `~dm` server-pref entry (sender device
// id -> "nothing"), so the snapshot codec and set_push_prefs stay unchanged.
static bool dm_push_muted(const std::string& target_peer_id,
                          const std::string& sender_peer_id, const RelayState& state) {
    auto pit = state.push_prefs.find(target_peer_id);
    if (pit == state.push_prefs.end()) return false;
    auto dit = pit->second.find(push_pref::DM_KEY);
    if (dit == pit->second.end()) return false;
    auto sit = dit->second.channels.find(sender_peer_id);
    return sit != dit->second.channels.end() && sit->second == "nothing";
}

// Whether `device` has a live socket, and whether it had it long enough to have joined its
// rooms and read what waited there. A younger one may still die with everything unread.
enum class Online { No, Fresh, Settled };
#ifdef HOLLOW_RELAY_TEST_GRACE_SECS
static constexpr std::chrono::seconds SETTLED{4};  // the live tests watch it pass
#else
static constexpr std::chrono::seconds SETTLED = ONLINE_SETTLED;
#endif
static Online online(const RelayState& state, const std::string& device) {
    auto it = state.peer_sockets.find(device);
    if (it == state.peer_sockets.end()) return Online::No;
    const auto up = std::chrono::steady_clock::now() - it->second->getUserData()->online_since;
    return up < SETTLED ? Online::Fresh : Online::Settled;
}

// A held wake or push at its turn, before its own settings are asked: nothing goes to a
// device that is online or lost its token, nothing names a sender denied since.
template <typename Verdict>
static std::optional<Verdict> judge_held(const std::string& device, const std::string& sender, const RelayState& state) {
    if (state.push_tokens.count(device) == 0) return Verdict::Drop;
    switch (online(state, device)) {
        case Online::Fresh: return Verdict::Hold;
        case Online::Settled: return Verdict::Drop;
        case Online::No: break;
    }
    if (state.deny.peer_denied(sender)) return Verdict::Skip;
    return std::nullopt;
}

static wake_pace::Verdict judge_dm_wake(const std::string& device, const std::string& sender,
                                        const RelayState& state) {
    if (const auto v = judge_held<wake_pace::Verdict>(device, sender, state)) return *v;
    return dm_push_muted(device, sender, state) ? wake_pace::Verdict::Skip : wake_pace::Verdict::Send;
}

static bool channel_push_wanted(const std::string& target, const std::string& server, const std::string& channel,
                                bool mention, const RelayState& state);

static chan_pace::Verdict judge_channel_push(const std::string& target, const std::string& server,
                                             const chan_pace::Post& post, const RelayState& state) {
    if (const auto v = judge_held<chan_pace::Verdict>(target, post.sender, state)) return *v;
    return channel_push_wanted(target, server, post.channel, post.mention, state) ? chan_pace::Verdict::Send
                                                                                  : chan_pace::Verdict::Skip;
}

// Each job is queued under the share that asked for it. No logging of push routing: who
// wakes whom, and in which server, is social-graph metadata.
static void post_wakes(const wake_pace::Wakes& wakes, const RelayState& state) {
    for (const auto& w : wakes) {
        auto tok = state.push_tokens.find(w.device);
        if (tok == state.push_tokens.end()) continue;
        g_push_queue.enqueue(PushJob{w.device, tok->second.token, tok->second.platform, w.sender, "", "", false}, w.share);
    }
}

static void post_channel_pushes(const std::vector<chan_pace::Push>& pushes, const RelayState& state, bool stopping) {
    for (const auto& p : pushes) {
        auto tok = state.push_tokens.find(p.target);
        if (tok == state.push_tokens.end()) continue;
        PushJob job{p.target, tok->second.token, tok->second.platform, p.post.sender, p.server, p.post.channel, p.post.mention};
        if (stopping) {
            g_push_queue.enqueue_last(std::move(job), p.share);
        } else {
            g_push_queue.enqueue(std::move(job), p.share);
        }
    }
}

// `sender` deposited for an offline `target`; `share` is the depositor's (socket_share).
// The wake goes now or waits for the device's gap (wake_pace.h); only the wake is paced,
// the deposit is already buffered, as the copy stamped `stamp` (0 = none a fetch is sent).
// `fetch` = a push fetch was handed it too, and the wake waits to see whether it reads it.
static void try_push_notify(const std::string& target_peer_id, const std::string& sender_peer_id,
                            uint64_t share, uint64_t stamp, RelayState& state, const FetchReading& fetch = {}) {
    if (state.push_tokens.count(target_peer_id) == 0) return;
    if (dm_push_muted(target_peer_id, sender_peer_id, state)) return;
    state.dm_pace.ask(target_peer_id, sender_peer_id, share, stamp);
    state.dm_pace.reading(target_peer_id, sender_peer_id, fetch);
    const auto judge = [&state](const std::string& d, const std::string& s) { return judge_dm_wake(d, s, state); };
    post_wakes(state.dm_pace.due(target_peer_id, std::chrono::steady_clock::now(), judge), state);
}

// The stamp of the DM `peer`'s session in grace was just handed, 0 when its ring did not
// keep it or a fetch would not be sent it.
static uint64_t newest_grace_stamp(const RelayState& state, const std::string& peer) {
    auto it = state.sessions.find(peer);
    if (it == state.sessions.end() || it->second.ring.entries().empty()) return 0;
    const session::Frame& f = it->second.ring.entries().back();
    const bool direct = f.kind == session::Kind::Direct || f.kind == session::Kind::DirectImage;
    return !f.tombstone() && direct ? f.budget_seq : 0;
}

static void forget_pace(RelayState& state, const std::string& device) {
    state.dm_pace.forget(device);
    state.channel_pace.forget(device);
}

static void charge_registrations(RelayState& state, const std::string& peer, uint64_t share);

// A token the push service reported gone (push_gone.h) is never pushed again, unless the
// app registered another since: pacing alone never ends the pushes to an uninstalled app.
static void drop_gone_tokens(RelayState& state) {
    std::vector<std::pair<std::string, std::string>> gone;
    {
        std::lock_guard<std::mutex> lock(g_gone.mtx);
        gone.swap(g_gone.list);
    }
    for (const auto& [device, token] : gone) {
        auto it = state.push_tokens.find(device);
        if (it == state.push_tokens.end() || it->second.token != token) continue;
        if (!push_gone::ends(it->second.platform, it->second.first_gone, push_gone::Clock::now())) continue;
        state.push_tokens.erase(it);
        forget_pace(state, device);
        if (const auto share = state.registrations.share_of(device)) charge_registrations(state, device, *share);
    }
}

void send_held_wakes(RelayState& state, bool stopping) {
    const auto dm = [&state](const std::string& d, const std::string& s) { return judge_dm_wake(d, s, state); };
    const auto ch = [&state](const std::string& t, const std::string& server, const chan_pace::Post& p) {
        return judge_channel_push(t, server, p, state);
    };
    if (stopping) {
        g_push_wait_ms = PUSH_STOP_WAIT.count();
        g_push_queue.stop(PUSH_STOP_WORKERS, PUSH_STOP_MAX);
        post_wakes(state.dm_pace.stop(dm), state);
        post_channel_pushes(state.channel_pace.stop(ch), state, true);
        return;
    }
    drop_gone_tokens(state);
    const auto now = std::chrono::steady_clock::now();
    post_wakes(state.dm_pace.due_all(now, dm), state);
    post_channel_pushes(state.channel_pace.due_all(now, ch), state, false);
}

static void shed_registrations(RelayState& state);

// Charge what `peer` has registered to `share` (fair_share.h), or forget it when
// nothing is left; past the budget the heaviest share's least recently refreshed
// identity loses every registration it holds.
static void charge_registrations(RelayState& state, const std::string& peer, uint64_t share) {
    size_t weight = 0;
    if (auto t = state.push_tokens.find(peer); t != state.push_tokens.end()) {
        weight += t->second.token.size() + t->second.platform.size();
    }
    if (auto p = state.push_prefs.find(peer); p != state.push_prefs.end()) {
        for (const auto& [server, pref] : p->second) weight += sib::pref_weight(server, pref);
    }
    const bool opted_in = state.offline_optin.count(peer) != 0;
    if (weight == 0 && !opted_in && state.push_tokens.count(peer) == 0 && state.push_prefs.count(peer) == 0) {
        state.registrations.remove(peer);
        return;
    }
    state.registrations.put(peer, share, 256 + weight);
    shed_registrations(state);
}

// Past the budget the heaviest share's least recently refreshed identity loses every
// registration it holds.
static void shed_registrations(RelayState& state) {
    while (state.registrations.total() > MAX_REGISTRATION_BYTES) {
        auto victim = state.registrations.victim();
        if (!victim) break;
        state.push_tokens.erase(*victim);
        state.push_prefs.erase(*victim);
        state.offline_optin.erase(*victim);
        forget_pace(state, *victim);
        state.registrations.remove(*victim);
    }
}

void restore_registration(RelayState& state, const std::string& peer, uint64_t share) {
    charge_registrations(state, peer, share);
}

// `peer`'s `~sib` entry went from `before` to `after` bytes: its registration takes the
// difference, never a walk of every pref it holds.
static void reweigh_sibling_marks(RelayState& state, const std::string& peer, size_t before, size_t after) {
    if (before == after || !state.registrations.contains(peer)) return;
    state.registrations.reweigh(peer, state.registrations.weight_of(peer) - before + after);
    shed_registrations(state);
}

// Marks whose writer the identity's new fold no longer counts go with that device: a
// removed computer keeps no say over its siblings' wakes (sib_mute.h).
static void purge_sibling_marks(RelayState& state, const roster::State& st) {
    for (const auto& p : st.members) {
        auto pit = state.push_prefs.find(p);
        if (pit == state.push_prefs.end()) continue;
        const size_t before = sib::entry_weight(pit->second);
        if (sib::purge(pit->second, [&st](const std::string& d) { return st.is_member(d); })) {
            reweigh_sibling_marks(state, p, before, sib::entry_weight(pit->second));
        }
    }
}

// The roster book let go of these identities' records (its byte budget): the marks their
// folds let a computer write go with them.
static void forget_evicted_marks(RelayState& state) {
    for (const auto& r : state.roster_book.take_evicted()) {
        for (const auto& d : RosterBook::named_devices(r)) {
            auto pit = state.push_prefs.find(d);
            if (pit == state.push_prefs.end()) continue;
            const size_t before = sib::entry_weight(pit->second);
            if (sib::forget(pit->second)) reweigh_sibling_marks(state, d, before, sib::entry_weight(pit->second));
        }
    }
}

// A computer of M silences the channel wakes of the servers it names on M's other devices
// (sib_mute.h). Only a full socket whose device owns `inbox:{M}` writes, and only into devices
// the held fold counts that hold a push token (no wake, nothing to silence).
static void handle_mute_siblings(PerSocketData* data, const json& j, RelayState& state) {
    if (data->is_guest || data->is_fetch) return;
    const auto f = sib::parse(j, wall_now_ms());
    if (!f) return;
    auto rit = state.ws_rooms.find(std::string(INBOX_ROOM_PREFIX) + f->master);
    const bool owns = rit != state.ws_rooms.end() && rit->second.owners.count(data->peer_id) != 0;
    if (!owns) return;
    const auto* held = state.roster_book.get(f->master);
    if (!held) return;
    const roster::State st = state.roster_book.fold(*held, wall_now_ms(), relay_roster_crypto());
    if (!sib::writer_counted(owns, st, data->peer_id)) return;
    for (const auto& p : st.members) {
        if (p == data->peer_id || !state.push_tokens.count(p)) continue;
        auto& prefs = state.push_prefs[p];
        const size_t before = sib::entry_weight(prefs);
        if (sib::apply(prefs, *f, data->peer_id)) reweigh_sibling_marks(state, p, before, sib::entry_weight(prefs));
    }
    // No logging: which servers an identity silences is membership metadata.
}

// The statements a fold of `r` checks (the plan prices them before the handler runs).
static int64_t roster_sigs(const roster::Roster& r) {
    return static_cast<int64_t>(1 + r.recoveries.size() + r.phrase_admits.size() + r.consents.size() +
                                r.vouches.size() + r.pendings.size() + 2 * r.legacy.size() + r.removals.size());
}

static bool is_push_platform(const std::string& platform) {
    return platform == "android" || platform == "ios" || platform == "unifiedpush";
}

static void handle_register_push_token(SSLWebSocket* ws, PerSocketData* data,
                                        const std::string& token, const std::string& platform,
                                        RelayState& state) {
    if (data->is_guest || token.empty() || token.size() > MAX_PUSH_TOKEN_BYTES) return;
    if (!is_push_platform(platform)) return;
    state.push_tokens[data->peer_id] = { token, platform };
    charge_registrations(state, data->peer_id, socket_share(state, data));
    send_json(ws, {{"type", "push_token_registered"}});
    // No logging — associating a peer_id with a push token is sensitive.
}

// Drop a peer's push token (wipe step 5). No reply: the caller is on its way
// out and must not wait on the relay.
static void handle_unregister_push_token(PerSocketData* data, RelayState& state) {
    if (data->is_guest) return;
    state.push_tokens.erase(data->peer_id);
    forget_pace(state, data->peer_id);
    charge_registrations(state, data->peer_id, socket_share(state, data));
    // No logging - associating a peer_id with a push token is sensitive.
}

// Whether a parked order is the identity's own (kill_order.h), judged once per
// deposit against the roster the relay holds for its master.
struct KillProof {
    std::optional<kill_order::Order> order;
    const roster::Roster* held = nullptr;
    bool authorised = false;
};

static KillProof judge_kill_blob(const std::string& blob, int64_t issued_at_ms, RelayState& state) {
    KillProof p;
    std::string text;
    if (!base64_decode(blob, text)) return p;
    p.order = kill_order::parse(text);
    if (!p.order) return p;
    const auto* held = state.roster_book.get(p.order->master_peer_id);
    if (!held || held->roster.r_pub.empty()) return p;
    p.held = &held->roster;
    roster::State members;
    if (p.order->delegation) members = state.roster_book.fold(*held, wall_now_ms(), relay_roster_crypto());
    p.authorised = kill_order::authorised(*p.order, issued_at_ms, held->roster, members, relay_roster_crypto(),
                                          derive_peer_id);
    return p;
}

// Park a destroy signal for devices that are not connected. An order the target
// identity's phrase stands behind takes the target's proven slot; any other blob
// is opaque, and the target judges it itself, so a forged deposit dies there.
//
// Fields are type-checked rather than read through value(), which throws on a
// type it did not expect.
static void handle_kill_deposit(SSLWebSocket* ws, PerSocketData* data, const json& j,
                                RelayState& state) {
    if (data->is_guest) return;
    // A fetch socket is a push isolate: it receives signals, it never issues.
    if (data->is_fetch) return;

    auto blob_it = j.find("blob");
    if (blob_it == j.end() || !blob_it->is_string()) return;
    const std::string& blob = blob_it->get_ref<const std::string&>();
    if (blob.empty() || blob.size() > KillList::MAX_BLOB_BYTES) return;

    auto issued_it = j.find("issued_at_ms");
    if (issued_it == j.end() || !issued_it->is_number_integer()) return;
    int64_t issued_at_ms = issued_it->get<int64_t>();
    if (issued_at_ms <= 0) return;

    auto targets_it = j.find("targets");
    if (targets_it == j.end() || !targets_it->is_array()) return;

    auto now = std::chrono::steady_clock::now();
    const int64_t now_wall_ms = static_cast<int64_t>(now_unix_secs()) * 1000;
    const uint64_t share = socket_share(state, data);
    const KillProof proof = judge_kill_blob(blob, issued_at_ms, state);
    size_t stored = 0, seen = 0;
    for (const auto& t : *targets_it) {
        if (++seen > KillList::MAX_TARGETS_PER_DEPOSIT) break;
        if (!t.is_string()) continue;
        const std::string& target = t.get_ref<const std::string&>();
        // The target is a map KEY, so it must be a peer id and not free text.
        if (!is_peer_id_shape(target)) continue;
        const bool ok = proof.authorised && kill_order::reaches(*proof.order, target, *proof.held)
                            ? state.kill_list.deposit_proven(target, data->peer_id, share, blob, issued_at_ms, now,
                                                             now_wall_ms)
                            : state.kill_list.deposit(target, data->peer_id, share, blob, issued_at_ms, now,
                                                      now_wall_ms);
        if (ok) stored++;
    }
    send_json(ws, {{"type", "kill_deposited"}, {"stored", stored}});
    // No logging - the targets of a destroy are the social graph of an identity.
}

// The crypto the join lock rules read (join_lock.h), wired to libsodium.
static const LockCrypto& lock_crypto() {
    static const LockCrypto crypto{
        [](const std::string& key, const std::string& sig, const std::string& msg) { return verify_ed25519(key, sig, msg); },
        [](const std::string& key) { return derive_peer_id(key); },
        [](const std::string& owner, const std::string& nonce) { return genesis_server_id(owner, nonce); },
    };
    return crypto;
}

// A (server, owner) pair as a record key: an id of the server shape, and an owner
// that is a peer id (or none, for an id that names its owner itself).
static bool lock_key_shape(const std::string& server, const std::string& owner) {
    return join_lock::is_server_id_shape(server) && (owner.empty() || is_peer_id_shape(owner));
}

static std::string json_text(const json& j, const char* field) {
    auto it = j.find(field);
    return it != j.end() && it->is_string() ? it->get<std::string>() : std::string();
}

// The chains of up to 256 servers, one `lock_chain` each (empty when none). Anyone
// authenticated may read one: a joiner is not a member yet, and a chain holds
// nothing but public halves the server's invites already imply.
static void handle_lock_get(SSLWebSocket* ws, PerSocketData* data, const json& j, RelayState& state) {
    if (data->is_guest) return;
    auto locks = j.find("locks");
    if (locks == j.end() || !locks->is_array()) return;
    size_t seen = 0;
    for (const auto& e : *locks) {
        if (++seen > 256) break;
        if (!e.is_object()) continue;
        std::string server = json_text(e, "server");
        std::string owner = json_text(e, "owner");
        if (!lock_key_shape(server, owner)) continue;
        // The record stays, frozen, while the server is denied: a lift restores it at once.
        if (state.deny.server_denied(server)) {
            send_json(ws, room_denied(server));
            continue;
        }
        const auto* chain = state.join_locks.get(join_lock::record_key(server, owner));
        send_json(ws, {{"type", "lock_chain"},
                       {"server", server},
                       {"owner", owner},
                       {"links", join_lock::links_to_json(chain ? *chain : std::vector<LockLink>{})}});
    }
}

// The newest door of `room` changed, or the room just became locked. A socket whose
// stored proof opens the new door proves at once; everyone else who could see keeps
// seeing for the grace, so the op handing out the new door still reaches them.
static void relock_room(RelayState& state, const std::string& room, bool was_locked) {
    auto rit = state.ws_rooms.find(room);
    const LockLink* lock = room_lock(state, room);
    if (rit == state.ws_rooms.end() || !lock) return;
    WsRoom& r = rit->second;
    std::vector<std::string> peers;
    for (const auto& [pid, sock] : r.peers) {
        const auto* pd = sock->getUserData();
        if (!pd->is_guest && !pd->is_fetch) peers.push_back(pid);
    }
    // Sessions in grace are judged too, by the nonce their proofs were made for, or an
    // old door's standing would outlive the move.
    for (const auto& pid : r.held) {
        if (r.peers.find(pid) == r.peers.end() || r.peers[pid]->getUserData()->is_fetch) peers.push_back(pid);
    }
    // The mover pays a DH per member proof judged, each address group at most SHARE_CAP of
    // them; what the move reveals to the room is the room's own convergence. Proofs that
    // opened nothing when shown (`pending`: strangers' junk, members ahead of the chain)
    // are the relay's own cost, bounded per group by door_room.h (MED 5, AR-36).
    breaker::Tally judged;
    for (const auto& peer : peers) {
        if (!r.doors.proofs.count(peer) || r.doors.pending.count(peer)) continue;
        auto pit = r.peers.find(peer);
        const session::Session* s = grace_session(state, peer);
        judged.add(pit != r.peers.end() && !pit->second->getUserData()->is_fetch ? pit->second->getUserData()->group
                   : s                                                         ? s->group
                                                                                : 0);
    }
    breaker::bump(breaker::DH_W * judged.cost());
    breaker::Uncharged uncharged;
    const std::string door = lock->door;
    auto opens = [&](const std::string& peer, const std::string& proof) {
        auto pit = r.peers.find(peer);
        if (pit != r.peers.end() && !pit->second->getUserData()->is_fetch) {
            return door_opens(state, pit->second->getUserData()->door_nonce, peer, room, door, proof);
        }
        const session::Session* s = grace_session(state, peer);
        return s && door_opens(state, s->door_nonce, peer, room, door, proof);
    };
    auto newly = r.doors.relock(peers, was_locked, opens, steady_ms());
    if (r.doors.in_grace()) state.door_grace_rooms.insert(room);
    const Audience aud = audience(state, r, room);
    for (const auto& peer : newly) {
        auto pit = r.peers.find(peer);
        if (pit == r.peers.end() || pit->second->getUserData()->is_fetch) continue;
        send_members(pit->second, room, r, peer,
                     json{{"type", "members"}, {"room", room}, {"peers", roster_for(r, aud, peer)}, {"proved", true}}.dump(),
                     /*flush=*/false, /*withholdable=*/true);
        if (!pit->second->getUserData()->hidden) announce_door_change(r, aud, room, peer, "peer_joined");
    }
}

// Offer a chain, or the next links of one. The relay takes it only by the rules in
// join_lock.h, charged to this socket's address share, and answers with the chain
// it holds either way.
static void handle_lock_put(SSLWebSocket* ws, PerSocketData* data, const json& j, RelayState& state) {
    if (data->is_guest || data->is_fetch) return;
    std::string server = json_text(j, "server");
    std::string owner = json_text(j, "owner");
    if (!lock_key_shape(server, owner)) return;
    if (state.deny.server_denied(server)) {
        send_json(ws, room_denied(server));
        return;
    }
    auto links_it = j.find("links");
    if (links_it == j.end()) return;
    auto links = join_lock::links_from_json(*links_it);
    if (!links) return;
    const LockLink* before = room_lock(state, server);
    const std::string old_door = before ? before->door : std::string();
    std::vector<LockLink> current;
    // Server authority over the identity's held rosters (the removal walk, not ID-1R's
    // inbox fold) judges each device a link names; with none held it counts nobody.
    const LockCounted counted = [&state](const std::string& master, const std::string& device) {
        const auto* held = state.roster_book.get(master);
        if (!held) return false;
        // The walk reads every statement; the plan priced only the links.
        auto charge = [held] {
            const roster::Roster& r = held->roster;
            const size_t sigs = 1 + r.recoveries.size() + r.phrase_admits.size() + r.consents.size() +
                                r.vouches.size() + r.pendings.size() + 2 * r.legacy.size() + r.removals.size();
            breaker::bump(breaker::SIG_W * static_cast<int64_t>(sigs));
        };
        return state.roster_book.counted_authority(*held, relay_roster_crypto(), charge).counts(device);
    };
    // The rules read a link's device proof more than once; each signature is checked once.
    std::unordered_map<std::string, bool> verified;
    const LockCrypto& wired = lock_crypto();
    const LockCrypto once{
        [&verified, &wired](const std::string& key, const std::string& sig, const std::string& msg) {
            std::string k = std::to_string(key.size()) + ":" + key + std::to_string(sig.size()) + ":" + sig + msg;
            auto it = verified.find(k);
            if (it != verified.end()) return it->second;
            const bool ok = wired.verify(key, sig, msg);
            verified.emplace(std::move(k), ok);
            return ok;
        },
        wired.peer_id,
        wired.genesis_id,
    };
    bool accepted = state.join_locks.put(server, owner, *links, once, counted, current, socket_share(state, data));
    const LockLink* after = room_lock(state, server);
    if (after && (!before || after->door != old_door)) relock_room(state, server, before != nullptr);
    send_json(ws, {{"type", "lock_chain"},
                   {"server", server},
                   {"owner", owner},
                   {"links", join_lock::links_to_json(current)},
                   {"put", accepted}});
}

// The only removal a client can ask for, and always its own: the one signal it
// turned away, named by issuer and stamp, or every one after its wipe (a bare ack,
// which 0.11 clients also send). An ack naming half a signal answers nothing, since
// a stamp alone cannot tell junk from the order sharing it.
static void handle_kill_ack(PerSocketData* data, const json& j, RelayState& state) {
    auto issued_it = j.find("issued_at_ms");
    auto issuer_it = j.find("issuer");
    if (issued_it == j.end() && issuer_it == j.end()) {
        state.kill_list.ack(data->peer_id);
        return;
    }
    if (issued_it == j.end() || issuer_it == j.end() || !issued_it->is_number_integer() || !issuer_it->is_string()) {
        return;
    }
    state.kill_list.ack(data->peer_id, issuer_it->get_ref<const std::string&>(), issued_it->get<int64_t>());
}

// Store a peer's channel push prefs (RAM only, replaced wholesale). The app
// sends these on connect and whenever notification settings change; filtering
// happens relay-side because iOS alert pushes can't be suppressed on-device.
static void handle_set_push_prefs(PerSocketData* data, const json& j, RelayState& state) {
    // A push isolate's socket never speaks for the device's prefs (nor its `~sib` level).
    if (data->is_guest || data->is_fetch) return;
    auto it = j.find("prefs");
    if (it == j.end() || !it->is_object()) return;

    auto prefs = push_pref::parse<std::unordered_map<std::string, RelayState::ServerPushPref>>(
        *it, [](const std::string& server) { return is_valid_room_code(server); });
    auto local = j.find("sib_local");
    auto view = j.find("sib_view");
    auto& held = state.push_prefs[data->peer_id];
    sib::carry(held, prefs, local != j.end() && local->is_boolean() && local->get<bool>(),
               view == j.end() ? std::nullopt : sib::parse_view(*view, wall_now_ms()));
    held = std::move(prefs);
    charge_registrations(state, data->peer_id, socket_share(state, data));
    // No logging — peer_id + server set is membership metadata.
}

// Opt-in offline delivery registration (RAM only — the app re-sends this on
// every connect, like push prefs). Presence in offline_optin = opted in:
// bigger DM text/FileHeader window + user-chosen retention.
static void handle_set_offline_buffer(PerSocketData* data, const json& j, RelayState& state) {
    if (data->is_guest) return;
    if (!j.value("enabled", false)) {
        state.offline_optin.erase(data->peer_id);
        charge_registrations(state, data->peer_id, socket_share(state, data));
        return;
    }
    int64_t retention = j.value("retention_secs", OFFLINE_BUFFER_TTL_SECS);
    retention = std::max(OFFLINE_RETENTION_MIN_SECS,
                         std::min(OFFLINE_RETENTION_MAX_SECS, retention));
    state.offline_optin[data->peer_id] = retention;
    charge_registrations(state, data->peer_id, socket_share(state, data));
    // No logging — opt-in status per peer_id is user metadata.
}

// User report: one per (reporter, target, category), deduped via fingerprints
// keyed by a relay secret that never touches a disk, so the file cannot
// confirm who reported whom; only per-target category totals are
// readable (e.g. for restricting relay access).
// Ack is sent even on dedup: from the client's view the report "is filed". It names the
// report back, so the app tells which of its reports the relay has and says so only then.
static void handle_report(SSLWebSocket* ws, PerSocketData* data, const json& j,
                          RelayState& state) {
    if (data->is_guest) return;
    std::string target = j.value("target", "");
    std::string category = j.value("category", "");
    // The target is persisted (hashed for dedup, in the clear for the per-target
    // counts), so it must be a peer id and not free-form text.
    if (!is_peer_id_shape(target) || target == data->peer_id) return;
    if (!ReportsState::is_category(category)) return;
    state.reports.add(data->peer_id, target, category, socket_share(state, data));
    send_json(ws, {{"type", "report_ack"}, {"target", target}, {"category", category}});
    // No logging — reporter/target peer ids are user-identifying.
}

// A new ring for `key` charged to `share`, within its server's cap. Past the
// relay-wide cap the share that created the most rings loses its least recently
// used one: refusing would let whoever filled the table first keep every new
// server from getting a ring.
static RelayState::TopicBuffer* create_topic_buffer(RelayState& state, const std::string& key, uint64_t share) {
    const std::string ns = ring_auth::ring_namespace(key);
    auto count = state.topic_buffers_per_room.find(ns);
    if (count != state.topic_buffers_per_room.end() && count->second >= MAX_TOPIC_BUFFERS_PER_ROOM) return nullptr;
    while (state.topic_buffers.size() >= MAX_TOPIC_BUFFERS_TOTAL) {
        auto victim = state.ring_ledger.victim();
        if (!victim) break;
        auto it = state.topic_buffers.find(*victim);
        if (it == state.topic_buffers.end()) {
            state.ring_ledger.remove(*victim);
            continue;
        }
        erase_topic_buffer(state, it);
    }
    auto& tb = state.topic_buffers[key];
    state.ring_ledger.put(key, share, 1);
    state.topic_buffers_per_room[ns]++;
    return &tb;
}

// Apply a control the caller is entitled to: stop every ring whose key starts with
// `scope` (the room, or in a legacy room the signing owner's topics), or create and
// set the listed ones.
static void apply_ring_control(RelayState& state, const ring_auth::Control& c, const std::string& scope,
                               uint64_t share) {
    if (c.clear) {
        // Turning catch-up off STOPS retention; what is held ages out on the normal
        // sweep within OFFLINE_RETENTION_MIN_SECS rather than vanishing on demand.
        for (auto& [key, tb] : state.topic_buffers) {
            if (key.rfind(scope, 0) == 0) {
                tb.accepting = false;
                tb.retention_secs = OFFLINE_RETENTION_MIN_SECS;
            }
        }
        return;
    }
    std::string prefix = c.room;
    prefix.push_back('\0');
    int64_t retention = std::max(OFFLINE_RETENTION_MIN_SECS, std::min(OFFLINE_RETENTION_MAX_SECS, c.retention_secs));
    auto now = std::chrono::steady_clock::now();
    size_t n = 0;
    for (const auto& cid : c.channels) {
        if (++n > MAX_TOPIC_CHANNELS_PER_CALL) break;
        if (!ring_auth::is_channel_shape(cid)) continue;
        std::string key = prefix + cid;
        auto it = state.topic_buffers.find(key);
        RelayState::TopicBuffer* tb = it != state.topic_buffers.end() ? &it->second
                                                                      : create_topic_buffer(state, key, share);
        if (!tb) continue;
        // A longer retention applies to frames from now on (TopicFrame::retention_secs).
        tb->retention_secs = retention;
        tb->last_registered = now;
        tb->accepting = true;
        state.ring_ledger.touch(key);
    }
}

// Register, set or stop a server room's catch-up rings (ring_auth.h), or, unsigned,
// keep the room's existing rings from idling out.
// {"type":"set_topic_buffer","room":..,"owner":..,"channels":[..],"retention_secs":N,
//  "clear":bool,"v":2,"ts":ms,"sig":..}
static void handle_set_topic_buffer(PerSocketData* data, const json& j, RelayState& state) {
    if (data->is_guest || data->is_fetch) return;
    ring_auth::Control c;
    bool is_signed = false;
    if (!ring_auth::parse(j, c, is_signed)) return;
    if (!is_valid_room_code(c.room)) return;
    // Must actually be in the room.
    auto rit = state.ws_rooms.find(c.room);
    if (rit == state.ws_rooms.end() || !rit->second.peers.count(data->peer_id)) return;
    std::string prefix = c.room;
    prefix.push_back('\0');

    if (is_signed) {
        if (!join_lock::is_server_id_shape(c.room)) return;
        const bool genesis = join_lock::is_genesis_id(c.room);
        if (!genesis && !is_peer_id_shape(c.owner)) return;
        const auto* chain = state.join_locks.get(join_lock::record_key(c.room, c.owner));
        const int64_t now_ms = static_cast<int64_t>(
            std::chrono::duration_cast<std::chrono::milliseconds>(
                std::chrono::system_clock::now().time_since_epoch()).count());
        if (!ring_auth::authorized(c, chain, now_ms, lock_crypto(), state.door_domain)) return;
        apply_ring_control(state, c, prefix + ring_auth::topic_prefix(c.room, c.owner), socket_share(state, data));
        return;
    }

    // Only the server's authority (ring_auth.h) creates, extends or stops a ring; an
    // unsigned request only keeps existing rings from idling out.
    auto now = std::chrono::steady_clock::now();
    size_t n = 0;
    for (const auto& cid : c.channels) {
        if (++n > MAX_TOPIC_CHANNELS_PER_CALL) break;
        auto it = state.topic_buffers.find(prefix + cid);
        if (it != state.topic_buffers.end() && it->second.accepting) {
            it->second.last_registered = now;
            state.ring_ledger.touch(it->first);
        }
    }
    // No logging — room + channel set is membership metadata.
}

// Replay one channel's buffered ring to the requesting room member. Frames
// are the same 0x08 fan-out frames a live subscriber would have received —
// the client runs its normal verify/dedup/merge path, so replay is
// idempotent with peer sync. Nothing is deleted here: retention owns
// deletion, and the next late joiner needs the same frames.
static void handle_topic_catchup(SSLWebSocket* ws, PerSocketData* data,
                                 const json& j, RelayState& state) {
    if (data->is_guest) return;
    std::string room = j.value("room", "");
    std::string channel = j.value("channel", "");
    if (room.empty() || channel.empty()) return;
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end() || !rit->second.peers.count(data->peer_id)) return;
    // A ring names who wrote what, when: only for those who see the room.
    if (!audience(state, rit->second, room).sees(data->peer_id)) return;
    std::string key = room;
    key.push_back('\0');
    key += channel;
    auto it = state.topic_buffers.find(key);
    if (it != state.topic_buffers.end()) {
        // Age filter: the client passes its channel watermark age (+lookback) so
        // frames it already holds aren't re-replayed every session. 0 = all.
        int64_t max_age = j.value("max_age_secs", (int64_t)0);
        auto now = std::chrono::steady_clock::now();
        for (const auto& f : it->second.frames) {
            if (f.sender == data->peer_id) continue;  // never echo own frames
            if (max_age > 0) {
                auto age = std::chrono::duration_cast<std::chrono::seconds>(now - f.at).count();
                if (age > max_age) continue;
            }
            send_stream(ws, f.frame, true, Meta{f.share});
        }
    }
    // Asked for, the end of the replay is marked behind its last frame, an empty or
    // missing ring included; a client that never asks never sees this frame type.
    auto end = j.find("end");
    if (end != j.end() && end->is_boolean() && end->get<bool>()) {
        send_json(ws, {{"type", "topic_catchup_done"}, {"room", room}, {"channel", channel}});
    }
}

// Whether `target`'s settings let a post in `server`'s `channel` push it (push_pref.h):
// read when the post comes and again when a held push's turn comes.
static bool channel_push_wanted(const std::string& target, const std::string& server, const std::string& channel,
                                bool mention, const RelayState& state) {
    auto pit = state.push_prefs.find(target);
    const std::string level = push_pref::level_for(pit == state.push_prefs.end() ? nullptr : &pit->second, server, channel);
    return level != "nothing" && (level != "mentions" || mention);
}

// A channel push for an offline server member, filtered by the settings it registered
// (push_pref::level_for) and paced per (device, server) by chan_pace.h: a post inside a
// gap is held, never dropped, so a chatty server slows down and never goes silent. `share`
// is the writer's (socket_share), `stamp` the buffered copy (0 = none), `fetch` the push
// fetch that was handed it too, if any.
static void try_channel_push_notify(const std::string& target, const std::string& sender,
                                    const std::string& server, const std::string& channel,
                                    bool mention, uint64_t share, uint64_t stamp, RelayState& state,
                                    const FetchReading& fetch) {
    if (state.push_tokens.count(target) == 0) return;
    // No push service carries a name this long, and a held one is kept for minutes.
    if (channel.size() > MAX_PUSH_CHANNEL_BYTES) return;
    if (!channel_push_wanted(target, server, channel, mention, state)) return;
    const auto now = std::chrono::steady_clock::now();
    state.channel_pace.ask(target, server, chan_pace::Post{channel, sender, mention}, share, now, stamp);
    state.channel_pace.reading(target, server, fetch);
    const auto judge = [&state](const std::string& t, const std::string& srv, const chan_pace::Post& p) {
        return judge_channel_push(t, srv, p, state);
    };
    post_channel_pushes(state.channel_pace.due(target, now, judge), state, false);
}

// The send budget (send_budget.h): a fan-out holds one copy of the frame per live recipient
// in a uWS send buffer at once, so an absurd audience or a backed-up box must stop the
// SENDER before any copy is made (never drop a frame, never close inside the loop). Held
// (grace) recipients ride rings, a separate pool, so they are not counted here.

static bool subscribed(const std::unordered_map<std::string, std::unordered_set<std::string>>& subs,
                       const std::string& room, const std::string& topic);

// One broadcast from `sender` into a room: the one rule the delivery loops, the breaker's
// plan and the send budget's prediction all walk (`topic` for a 0x07 send, else null). A
// sender the locked room hides reaches only the few provers its frame picks, and on a
// topic only the join ring (door_room::HIDDEN_REACH): it may be anyone holding the id.
// One room broadcast as the first judge walked it, for the send budget and the delivery to
// reuse (CastSeen::matches names the broadcast it saw): a hidden sender's picks are built
// once per frame, as the breaker priced them.
struct CastSeen {
    bool looked = false;
    std::string room;
    bool to_all = false;
    bool has_topic = false;
    std::string topic;
    // The sender is in the room and its walk counted these copies.
    bool walked = false;
    uint64_t budget_copies = 0;
    std::optional<door_room::ReachPicks> picks;

    bool matches(const std::string& r, bool all, const std::string* t) const {
        return looked && room == r && to_all == all && has_topic == (t != nullptr) && (!t || topic == *t);
    }
};

#ifdef HOLLOW_RELAY_TEST_LOOPBACK
// How many times each peer's frames built a hidden sender's picks (test builds only).
static std::unordered_map<std::string, int64_t> g_test_picks_built;
#endif

struct Cast {
    const Audience& aud;
    const std::string& sender;
    const std::string& room;
    const std::string* topic;
    bool public_frame = false;
    bool hidden = false;
    std::optional<door_room::ReachPicks> picks;

    // Whether the fan-out reaches the live room peer `pid`.
    bool reaches(const std::string& pid, const PerSocketData* d) const {
        if (hidden) return picks && picks->picked(pid);
        if (pid == sender || !(public_frame || aud.shares(pid, sender))) return false;
        return !topic || subscribed(d->subscriptions, room, *topic);
    }

    // What it writes to now: less a socket that writes nothing more (write_raw skips it).
    bool writes(const std::string& pid, const PerSocketData* d) const { return !d->write_dead && reaches(pid, d); }

    // Whether it reaches `pid`'s session in grace (a topic send checks its filter too).
    bool reaches_held(const std::string& pid) const {
        return !hidden && pid != sender && (public_frame || aud.shares(pid, sender));
    }
};

// `frame` is what the sender wrote (its seal head orders a hidden sender's picks); `seen`
// hands over the picks this frame's earlier walk built.
static Cast cast_of(const Audience& aud, const WsRoom& r, const std::string& sender, const std::string& room,
                    bool to_all, const std::string* topic, std::string_view frame, const CastSeen* seen = nullptr) {
    Cast c{aud, sender, room, topic};
    c.public_frame = to_all && aud.locked && aud.sees(sender);
    c.hidden = aud.locked && !aud.sees(sender);
    if (!c.hidden || (topic && *topic != door_room::JOIN_TOPIC)) return c;
    if (seen && seen->picks && seen->matches(room, to_all, topic)) {
        c.picks = seen->picks;
        return c;
    }
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
    if (g_test_picks_built.size() > 4096) g_test_picks_built.clear();
    g_test_picks_built[sender]++;
#endif
    c.picks.emplace(sender, frame);
    for (const auto& [pid, sock] : r.peers) {
        const PerSocketData* d = sock->getUserData();
        // Away provers only fill slots no on-screen one takes: they answer no ask, but
        // still hear a door-less device's roster notice.
        if (pid == sender || d->is_guest || d->is_fetch || d->write_dead) continue;
        if (!aud.shares(pid, sender) || (topic && !subscribed(d->subscriptions, room, *topic))) continue;
        c.picks->offer(pid, d->hidden);
    }
    return c;
}

// The bytes a fan-out holds at once, walking the room the way the delivery does and
// counting at most so many recipients per block and per share, so sockets a stranger piles
// into the room cannot inflate it. The delivery walks it again under FanoutScope (an
// admission may have closed sockets since).
static uint64_t fanout_bytes(const Cast& cast, const WsRoom& r, uint64_t per_copy, RelayState& state) {
    return send_budget::predict(r.peers, per_copy, state.send_ledger.limits, [&](const auto& peer)
        -> std::optional<std::pair<std::string, uint64_t>> {
        const PerSocketData* d = peer.second->getUserData();
        if (!cast.writes(peer.first, d)) return std::nullopt;
        return std::make_pair(recipient_block(d), d->budget_share);
    });
}

// 0x09: targeted channel-message frame for an OFFLINE server member.
// Layout: [0x09][room\0][target\0][channel\0][flags:1][payload]
// flags bit0 = mention. The SENDER picked the target from its CRDT member list
// (the relay never learns membership). Payload (the same MLS-group/public wire
// bytes the room broadcast carried) is buffered for the member's background
// fetch node; empty payload = push trigger only.
static void handle_binary_channel_direct(PerSocketData* data,
                                          std::string_view raw, RelayState& state) {
    const auto f = binary_frame::parse_channel_direct(raw);
    if (!f) return;
    const std::string_view room_code = f->room, target_peer = f->target, channel = f->channel, payload = f->payload;
    const bool mention = f->mention;
    // Before any deposit or push wake (review D3).
    if (state.deny.server_denied(room_code)) return;

    std::string room_str(room_code);
    std::string target_str(target_peer);

    // The target becomes an offline_buffer KEY below, so it must be a real
    // peer id and not whatever the sender felt like typing (RELAY-1). Dropped
    // in silence: a well-formed client never sends one of these.
    if (!is_peer_id_shape(target_str)) return;
    if (!fwd_room::paired(room_str, data->peer_id, target_str)) return;

    // Sender must actually be in the server room it claims to post to, and see it: a
    // socket a locked room hides may be anyone holding the server id.
    auto rit = state.ws_rooms.find(room_str);
    if (rit == state.ws_rooms.end()) return;
    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) return;
    const Audience aud = audience(state, rit->second, room_str);
    if (!aud.sees(data->peer_id)) return;

    // Buffer whenever the target is NOT in the server room — a member who IS
    // in the room already got the topic broadcast. Mirrors the 0x04 DM fix for
    // the auth→join race (and the ghost-socket window after a hard quit):
    // "connected" per peer_sockets does NOT mean the member received the room
    // broadcast, and the old full-return here silently dropped the copy.
    // A member hidden by a locked room missed the broadcast too. A push fetch that got it in
    // the member's place may be done reading: it is handed the copy, to prove it read it.
    SSLWebSocket* fetch = nullptr;
    if (rit->second.peers.count(target_str) && aud.sees(target_str)) {
        fetch = fetch_slot(rit->second, target_str);
        if (!fetch) return;
    }
    const bool fully_offline = state.peer_sockets.find(target_str) == state.peer_sockets.end();

    // No per-minute gate here on purpose: one channel post legitimately fans
    // one 0x09 frame per OFFLINE member, so a flat cap would silently drop
    // delivery for large servers. Abuse is bounded per target instead — the
    // channel cap in buffer_offline_msg, which evicts from the heaviest hashed
    // address share (socket_share), plus the channel push debounce below.
    uint64_t stamp = 0;
    FetchReading reading;
    if (!payload.empty()) {
        std::string frame = build_direct_frame(room_code, data->peer_id, payload);
        if (fetch) send_stream(fetch, std::string_view(frame), true, Meta{socket_share(state, data)});
        stamp = buffer_offline_msg(target_str, room_str, std::move(frame), state, data->peer_id,
                                   socket_share(state, data), /*is_image=*/false, /*is_channel=*/true);
        if (fetch && stamp) reading = begin_fetch_read(fetch, {stamp});
    }
    // Push only for FULLY offline targets (a live socket needs no wake). An app that just
    // logged in, beside its fetch or alone, has not joined here: its push is held
    // (judge_held) until it joins or settles, and goes if it dies first.
    if (fully_offline || fetch || online(state, target_str) == Online::Fresh) {
        try_channel_push_notify(target_str, data->peer_id, room_str, std::string(channel), mention,
                                socket_share(state, data), stamp, state, reading);
    }
}

static void handle_msg(PerSocketData* data, const std::string& room,
                        const std::string& msg_data, RelayState& state, const CastSeen& seen) {
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;

    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) {
        // privacy: no connection logging
        return;
    }

    json broadcast = {
        {"type", "msg"},
        {"room", room},
        {"from", data->peer_id},
        {"data", msg_data}
    };
    const Bytes out = shared_bytes(broadcast.dump());
    const Meta meta{socket_share(state, data)};
    const Audience aud = audience(state, rit->second, room);
    const Cast cast = cast_of(aud, rit->second, data->peer_id, room, false, nullptr, msg_data, &seen);
    FanoutScope counted(state.send_ledger.limits, fanout_bytes(cast, rit->second, out->size(), state));
    for (auto& [pid, peer_ws] : rit->second.peers) {
        if (cast.reaches(pid, peer_ws->getUserData())) send_stream(peer_ws, out, false, meta);
    }
    for (const auto& pid : rit->second.held) {
        if (cast.reaches_held(pid)) send_held(state, pid, out, false, meta);
    }
}

// A direct was just written for a device that has no app in the room: into its session's
// ring (`held`), to the push `fetch` in its place, or both. Its phone gets the wake-up an
// offline device gets, unless that fetch proves it read `frame` (the 0x06 form), which is
// kept for the next one where no ring keeps it for a fetch (too big, past the pool, JSON).
static void wake_unless_read(RelayState& state, const PerSocketData* data, const std::string& room,
                             const std::string& target, SSLWebSocket* fetch, bool held, const Bytes& frame,
                             bool is_image = false) {
    if (!fetch && (!held || state.ws_rooms.at(room).peers.count(target))) return;
    const uint64_t share = socket_share(state, data);
    uint64_t stamp = held ? newest_grace_stamp(state, target) : 0;
    if (stamp == 0) {
        // In the ring's place, whose copy the sender paid for already.
        std::optional<breaker::Uncharged> paid;
        if (held) paid.emplace();
        stamp = buffer_offline_msg(target, room, *frame, state, data->peer_id, share, is_image);
    }
    FetchReading reading;
    if (fetch) {
        if (stamp == 0) stamp = state.buffer_index.unkept();
        reading = begin_fetch_read(fetch, {stamp});
    }
    try_push_notify(target, data->peer_id, share, stamp, state, reading);
}

static void handle_direct(PerSocketData* data, const std::string& room,
                           const std::string& target, const std::string& msg_data,
                           RelayState& state) {
    // The JSON twin of 0x04, refused to guests like the binary form: a deposit
    // wakes the target's phone.
    if (data->is_guest) return;
    // Before any deposit or push wake (review D3).
    if (state.deny.server_denied(room)) return;
    // The target becomes an offline_buffer KEY on the miss path below.
    if (!is_peer_id_shape(target)) return;
    if (!fwd_room::paired(room, data->peer_id, target)) return;

    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;

    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) {
        // privacy: no connection logging
        return;
    }

    auto tit = rit->second.peers.find(target);
    const bool held = rit->second.held.count(target) != 0;
    const Audience aud = audience(state, rit->second, room);
    const bool deposits = !held && slot_empty(rit->second, aud, target);
    if (!deposits && !aud.reachable(target)) return;
    if (deposits) {
        // Target not in THIS room. Buffer either way (replays on join); only
        // push when fully offline. A connected-but-not-yet-joined target hits a
        // race (first plaintext DM — friend request / key exchange / sync —
        // sent before the recipient joins the DM room); buffering instead of
        // dropping is what lets a fresh device's Olm session actually establish
        // (the "session can't be established with the other device" symptom).
        bool in_sockets = state.peer_sockets.find(target) != state.peer_sockets.end();
        // Buffer as a 0x06 frame so the fetch node's binary parser handles it
        // uniformly with binary DMs.
        const uint64_t stamp = buffer_offline_msg(target, room,
                                                  build_direct_frame(room, data->peer_id, msg_data), state,
                                                  data->peer_id, socket_share(state, data));
        // A target that just logged in may die before its join replays this: the wake is
        // asked and held (judge_held), as for the binary form below.
        if (!in_sockets || online(state, target) == Online::Fresh) {
            try_push_notify(target, data->peer_id, socket_share(state, data), stamp, state);
        }
        return;
    }

    json direct = {
        {"type", "direct"},
        {"room", room},
        {"from", data->peer_id},
        {"data", msg_data}
    };
    const Bytes out = shared_bytes(direct.dump());
    const Meta meta{socket_share(state, data)};
    // A push fetch, now or later, reads only the binary form (node/fetch.rs).
    SSLWebSocket* fetch = fetch_slot(rit->second, target);
    const bool away = fetch || tit == rit->second.peers.end();
    const Bytes form = away ? shared_bytes(build_direct_frame(room, data->peer_id, msg_data)) : out;
    if (tit != rit->second.peers.end()) send_stream(tit->second, form, fetch != nullptr, meta);
    if (held) send_held(state, target, out, false, meta);
    wake_unless_read(state, data, room, target, fetch, held, form);
}

// NOTE: opcode 0x01 (legacy raw 32-byte-room binary broadcast) was REMOVED.
// It forwarded an attacker-chosen frame to every peer of any room whose code
// the sender knew, with NO membership check at all — the only handler here
// that never verified the sender belonged to the room it posted to. No client
// has sent 0x01 since room codes became strings; live room broadcast is 0x03
// (handle_binary_msg) and topic fan-out is 0x07, both membership-gated.

static void handle_binary_direct(PerSocketData* data,
                                  std::string_view raw, RelayState& state) {
    const auto f = binary_frame::parse_chunk(raw);
    if (!f) return;
    const std::string_view room_code = f->room, target_peer = f->target, payload = f->payload;

    std::string room_str(room_code);
    auto rit = state.ws_rooms.find(room_str);
    if (rit == state.ws_rooms.end()) return;

    // The sender must be in the room it claims to send through. Without this
    // any authenticated peer who learned a room code could push binary directs
    // at that room's members without ever joining — the same gate 0x03/0x04/
    // 0x07/0x09 already apply. privacy: no rejection logging.
    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) return;

    std::string target_str(target_peer);
    // Nothing is stored on this path, but the id is still attacker-supplied and
    // names who the frame is forwarded to — hold it to the same shape.
    if (!is_peer_id_shape(target_str)) return;
    if (!fwd_room::paired(room_str, data->peer_id, target_str)) return;
    auto tit = rit->second.peers.find(target_str);
    const bool held = rit->second.held.count(target_str) != 0;
    if (tit == rit->second.peers.end() && !held) return;
    if (!audience(state, rit->second, room_str).reachable(target_str)) return;

    // Build forwarded frame: replace target with sender
    std::string forwarded;
    forwarded.reserve(1 + room_code.size() + 1 + data->peer_id.size() + 1 + payload.size());
    forwarded.push_back(0x02);
    forwarded.append(room_code);
    forwarded.push_back(0x00);
    forwarded.append(data->peer_id);
    forwarded.push_back(0x00);
    forwarded.append(payload);

    // A chunk rides the ring of a session in grace too, so a transfer survives a short
    // drop; it never moves to offline_buffer (the pull resumes through file asks).
    const Bytes out = shared_bytes(std::move(forwarded));
    const Meta meta{socket_share(state, data)};
    if (tit != rit->second.peers.end()) send_stream(tit->second, out, true, meta);
    if (held) send_held(state, target_str, out, true, meta);
}

// 0x03 reaches whoever sees the room; 0x0A (`to_all`) is a public frame, which a
// prover's send also hands to everyone a locked room hides (guests reading public
// channels). Both arrive as 0x05.
static void handle_binary_msg(PerSocketData* data, std::string_view raw, RelayState& state, bool to_all,
                              const CastSeen& seen) {
    const auto f = binary_frame::parse_broadcast(raw);
    if (!f) return;
    const std::string_view room_code = f->room, payload = f->payload;
    std::string room_str(room_code);

    auto rit = state.ws_rooms.find(room_str);
    if (rit == state.ws_rooms.end()) return;

    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) return;

    std::string forwarded = binary_frame::out_frame(0x05, {room_code, data->peer_id}, payload);

    const Audience aud = audience(state, rit->second, room_str);
    const Cast cast = cast_of(aud, rit->second, data->peer_id, room_str, to_all, nullptr, payload, &seen);
    const Bytes out = shared_bytes(std::move(forwarded));
    const Meta meta{socket_share(state, data)};
    FanoutScope counted(state.send_ledger.limits, fanout_bytes(cast, rit->second, out->size(), state));
    for (auto& [pid, peer_ws] : rit->second.peers) {
        if (cast.reaches(pid, peer_ws->getUserData())) send_stream(peer_ws, out, true, meta);
    }
    for (const auto& pid : rit->second.held) {
        if (cast.reaches_held(pid)) send_held(state, pid, out, true, meta);
    }
}

// `quiet` (0x0B): a live-only direct whose late copy its receiver drops unread. It
// reaches a live socket, a session in grace and a device that is up but not in the room
// yet, as 0x04 does, but nothing deposits it for a device that is away and nothing wakes
// a phone for it; in a ring it never moves to offline_buffer.
static void handle_binary_direct_msg(PerSocketData* data,
                                      std::string_view raw, RelayState& state,
                                      bool is_image = false, bool quiet = false) {
    const auto f = binary_frame::parse_direct(raw);
    if (!f) return;
    const std::string_view room_code = f->room, target_peer = f->target, payload = f->payload;
    // Before the empty-room branch's deposit and push wake (review D3).
    if (state.deny.server_denied(room_code)) return;

    std::string room_str(room_code);
    std::string target_str(target_peer);

    // This is the widest deposit primitive on the relay (see the branch below:
    // an empty room means there is no membership to check the sender against),
    // and the target string becomes the offline_buffer KEY verbatim. Before
    // this, that key space was "anything an authenticated peer cares to type" —
    // the RELAY-1 memory-growth primitive. Silent drop, no reply, no log.
    if (!is_peer_id_shape(target_str)) return;
    // In a forwarder's room, live or deposited, only the forwarder and one member.
    if (!fwd_room::paired(room_str, data->peer_id, target_str)) return;

    auto rit = state.ws_rooms.find(room_str);
    if (rit == state.ws_rooms.end()) {
        // Room doesn't exist — target is offline. Buffer the message for replay
        // when they wake up, then fire a push.
        //
        // Nobody is in this room, INCLUDING the sender, so there is no
        // membership to verify against: any authenticated peer can reach this
        // branch with any room code and any target peer_id. That is deliberate
        // (a first DM to an offline peer legitimately has no live room), but it
        // makes this the widest deposit primitive on the relay. It carries the
        // per-target caps, which evict from the heaviest hashed address share
        // (socket_share), and the push budget, no rate limit (see
        // buffer_offline_msg). The frame itself is ciphertext the target's
        // client verifies and drops if unwanted.
        if (!quiet && state.peer_sockets.find(target_str) == state.peer_sockets.end()) {
            const uint64_t stamp = buffer_offline_msg(target_str, room_str,
                                                      build_direct_frame(room_code, data->peer_id, payload), state,
                                                      data->peer_id, socket_share(state, data), is_image);
            try_push_notify(target_str, data->peer_id, socket_share(state, data), stamp, state);
            if (!g_forwarder_peer_id.empty() && target_str == g_forwarder_peer_id) {
                state.diag.fwd_buffered++;
            }
        }
        return;
    }

    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) return;

    auto tit = rit->second.peers.find(target_str);
    const bool held = rit->second.held.count(target_str) != 0;
    const Audience aud = audience(state, rit->second, room_str);
    if (!held && slot_empty(rit->second, aud, target_str)) {
        // Target not in THIS room. Two cases:
        //  - fully offline (not in peer_sockets): buffer + push.
        //  - connected but not yet in the room (race: a DM sent in the gap
        //    between the recipient's WS auth and its DM-room join, or during a
        //    reconnect/supersede room flap): buffer so it replays the instant they
        //    join the room, and while that login is younger than SETTLED ask the
        //    wake held (judge_held): it goes only if the app dies before it read
        //    the copy, and ends once the app settles. Previously this case dropped the
        //    message silently — the "first message is lost, later ones arrive"
        //    symptom. The buffer is per-(peer,room) capped + TTL-swept, and the
        //    full node owns durability via DM-sync, so a redundant buffered copy
        //    is harmless (the receiver dedups by message_id).
        bool fully_offline = state.peer_sockets.find(target_str) == state.peer_sockets.end();
        if (!quiet || !fully_offline) {
            const uint64_t stamp = buffer_offline_msg(target_str, room_str,
                                                      build_direct_frame(room_code, data->peer_id, payload), state,
                                                      data->peer_id, socket_share(state, data), is_image, false, quiet);
            if (!quiet && (fully_offline || online(state, target_str) == Online::Fresh)) {
                try_push_notify(target_str, data->peer_id, socket_share(state, data), stamp, state);
            }
        }
        // A CONNECTED forwarder missing from its own fwd room = the silent
        // blackhole shape (frames buffer, the long-lived socket never
        // re-joins, nothing replays). The counter is the smoking gun.
        if (!g_forwarder_peer_id.empty() && target_str == g_forwarder_peer_id) {
            state.diag.fwd_buffered++;
        }
        // A deposit for the inbox's own master also reaches its owners online
        // now: nobody else learns which devices those are, so the depositor
        // cannot address them itself.
        // The mailbox keeps its copy, so an owner's ring never moves this one on expiry.
        if (room_str == std::string(INBOX_ROOM_PREFIX) + target_str) {
            const Bytes live = shared_bytes(build_direct_frame(room_code, data->peer_id, payload));
            const Meta meta{socket_share(state, data)};
            breaker::Fanout fanout;
            for (const auto& owner_id : rit->second.owners) {
                if (owner_id == data->peer_id) continue;
                auto oit = rit->second.peers.find(owner_id);
                if (oit != rit->second.peers.end()) send_stream(oit->second, live, true, meta);
                if (rit->second.held.count(owner_id)) send_held(state, owner_id, live, true, meta);
            }
        }
        return;
    }
    if (!aud.reachable(target_str)) return;

    if (!g_forwarder_peer_id.empty() && target_str == g_forwarder_peer_id) {
        state.diag.fwd_delivered++;
    }
    // Unacked when the target's session ends, it moves to offline_buffer like a deposit.
    const Bytes out = shared_bytes(build_direct_frame(room_code, data->peer_id, payload));
    const session::Kind kind = quiet ? session::Kind::Other : is_image ? session::Kind::DirectImage : session::Kind::Direct;
    const Meta meta{socket_share(state, data), kind, room_str};
    if (tit != rit->second.peers.end()) send_stream(tit->second, out, true, meta);
    // Delivery follows the session: a device in grace gets it in its ring.
    if (held) send_held(state, target_str, out, true, meta);
    if (!quiet) wake_unless_read(state, data, room_str, target_str, fetch_slot(rit->second, target_str), held, out, is_image);
}

// Whether a topic frame passes a room's filter: no filter = every topic.
static bool subscribed(const std::unordered_map<std::string, std::unordered_set<std::string>>& subs,
                       const std::string& room, const std::string& topic) {
    auto it = subs.find(room);
    return it == subs.end() || it->second.count(topic) != 0;
}

// Replace a room's topic filter. A set that would pass either per-socket cap is
// dropped instead, leaving the room unfiltered: more frames, never fewer.
static void apply_subscribe(PerSocketData* data, const std::string& room, const json& topics_arr) {
    if (!data->authenticated || !is_valid_room_code(room)) return;
    if (auto old = data->subscriptions.find(room); old != data->subscriptions.end()) {
        data->subscription_topics -= std::min(data->subscription_topics, old->second.size());
        data->subscriptions.erase(old);
    }
    if (!topics_arr.is_array() || topics_arr.empty()) return;
    if (data->subscriptions.size() >= MAX_SUBSCRIPTION_ROOMS) return;
    if (data->subscription_topics + topics_arr.size() > MAX_SUBSCRIPTION_TOPICS) return;
    std::unordered_set<std::string> subs;
    for (const auto& t : topics_arr) {
        if (!t.is_string()) continue;
        const std::string& topic = t.get_ref<const std::string&>();
        // No real topic is longer; one that is would never match a frame's.
        if (topic.empty() || topic.size() > 128) return;
        subs.insert(topic);
    }
    data->subscription_topics += subs.size();
    data->subscriptions.emplace(room, std::move(subs));
}

// The socket's filter, and its session's: the filter outlives the socket with it.
static void handle_subscribe(PerSocketData* data, const std::string& room, const json& topics_arr,
                             RelayState& state) {
    apply_subscribe(data, room, topics_arr);
    session::Session* s = live_session(state, data);
    if (!s) return;
    auto it = data->subscriptions.find(room);
    if (it != data->subscriptions.end()) {
        s->subscriptions[room] = it->second;
    } else {
        s->subscriptions.erase(room);
    }
}

static void handle_binary_topic_msg(PerSocketData* data, std::string_view raw, RelayState& state,
                                    const CastSeen& seen) {
    const auto f = binary_frame::parse_topic(raw);
    if (!f) return;
    const std::string_view room_code = f->room, topic = f->topic, payload = f->payload;
    std::string room_str(room_code);
    std::string topic_str(topic);

    auto rit = state.ws_rooms.find(room_str);
    if (rit == state.ws_rooms.end()) return;

    if (rit->second.peers.find(data->peer_id) == rit->second.peers.end()) return;

    std::string forwarded = binary_frame::out_frame(0x08, {room_code, topic, data->peer_id}, payload);
    const Audience aud = audience(state, rit->second, room_str);
    const Cast cast = cast_of(aud, rit->second, data->peer_id, room_str, false, &topic_str, payload, &seen);

    // Tee into the channel's ring buffer when registered (server owner opted
    // into relay catch-up). Ciphertext only; per-channel caps + retention +
    // the global budget bound RAM. One stored copy serves every late joiner, so
    // a forwarder's room, whose members never meet, keeps none. A sender the room
    // hides writes only the join ring.
    if (!cast.hidden || topic == door_room::JOIN_TOPIC) {
        std::string key = room_str;
        key.push_back('\0');
        key += topic_str;
        auto tit = state.topic_buffers.find(key);
        if (tit != state.topic_buffers.end() && tit->second.accepting &&
            forwarded.size() <= MAX_RING_FRAME_BYTES && !fwd_room::forwarder_of(room_str)) {
            auto& tb = tit->second;
            const uint64_t share = socket_share(state, data);
            uint64_t seq = state.buffer_index.stamp(key, true, share, forwarded.size());
            tb.frames.push_back({forwarded, data->peer_id,
                                 std::chrono::steady_clock::now(), seq, tb.retention_secs, share});
            tb.bytes += forwarded.size();
            state.ring_ledger.touch(key);
            // A full ring drops the oldest frame of the address share holding the
            // most bytes in it.
            while (!tb.frames.empty() &&
                   (tb.frames.size() > MAX_TOPIC_BUFFER_MSGS || tb.bytes > MAX_TOPIC_BUFFER_BYTES)) {
                auto victim = tb.frames.begin() +
                              ring_victim(tb.frames, [](const RelayState::TopicFrame& f) { return f.frame.size(); });
                tb.bytes -= std::min(tb.bytes, victim->frame.size());
                state.buffer_index.released(victim->seq);
                tb.frames.erase(victim);
            }
            evict_over_budget(state);
        }
    }

    const Bytes out = shared_bytes(std::move(forwarded));
    const Meta meta{socket_share(state, data)};
    FanoutScope counted(state.send_ledger.limits, fanout_bytes(cast, rit->second, out->size(), state));
    for (auto& [pid, peer_ws] : rit->second.peers) {
        if (cast.reaches(pid, peer_ws->getUserData())) send_stream(peer_ws, out, true, meta);
    }
    // A session in grace keeps its filter.
    for (const auto& pid : rit->second.held) {
        if (!cast.reaches_held(pid)) continue;
        const session::Session* s = grace_session(state, pid);
        if (s && subscribed(s->subscriptions, room_str, topic_str)) send_held(state, pid, out, true, meta);
    }
}

// NICKNAME_TTL_SECS: a claimed nickname lives 10 minutes, then is reclaimable.
// (It's a transient friend-request rendezvous, not a persistent identity.)
static constexpr uint64_t NICKNAME_TTL_SECS = 600;

// Erase a nickname binding (both directions + expiry).
static void erase_nickname_binding(RelayState& state, const std::string& nickname,
                                   const std::string& peer_id) {
    state.nickname_to_peer.erase(nickname);
    state.peer_to_nickname.erase(peer_id);
    state.nickname_expiry.erase(nickname);
    state.nickname_to_master.erase(nickname);
    state.nickname_proof.erase(nickname);
}

// True iff a nickname's current binding is STALE: expired by TTL, or its holder's
// socket is no longer connected. Such a binding must not block a fresh claim, and
// resolve must treat it as not-found. Erases it as a side effect when stale.
static bool nickname_binding_is_stale(RelayState& state, const std::string& nickname) {
    auto it = state.nickname_to_peer.find(nickname);
    if (it == state.nickname_to_peer.end()) return true; // no binding == free
    const std::string& holder = it->second;
    bool expired = false;
    auto exp = state.nickname_expiry.find(nickname);
    if (exp != state.nickname_expiry.end() && now_unix_secs() > exp->second) expired = true;
    // Dead holder: no live socket authenticated as this peer_id, and no session of it
    // waiting for its socket to come back.
    bool dead_holder = state.peer_sockets.find(holder) == state.peer_sockets.end() &&
                       state.sessions.find(holder) == state.sessions.end();
    if (expired || dead_holder) {
        erase_nickname_binding(state, nickname, holder);
        return true;
    }
    return false;
}

static constexpr int64_t NICKNAME_CLAIM_SKEW_MS = 300 * 1000;

static void handle_claim_nickname(SSLWebSocket* ws, PerSocketData* data, const json& j,
                                   RelayState& state) {
    if (data->is_guest || data->is_fetch) return;

    std::string nickname = to_lowercase(json_text(j, "nickname"));
    const std::string raw_master = json_text(j, "master");
    if (!is_valid_nickname(nickname)) {
        send_json(ws, {{"type", "nickname_error"}, {"error", "invalid"}});
        return;
    }

    // A claim counts only when the master it names signed it for this socket's
    // device, now; an unsigned one (0.11) names a master nobody vouched for.
    RelayState::NicknameProof proof;
    proof.master_key = json_text(j, "master_key");
    proof.sig = json_text(j, "sig");
    auto ts = j.find("ts");
    proof.ts_ms = (ts != j.end() && ts->is_number_integer()) ? ts->get<int64_t>() : 0;
    const int64_t now_ms = static_cast<int64_t>(now_unix_secs()) * 1000;
    const int64_t skew = now_ms > proof.ts_ms ? now_ms - proof.ts_ms : proof.ts_ms - now_ms;
    const bool ok = !proof.sig.empty() && is_peer_id_shape(raw_master) &&
                    derive_peer_id(proof.master_key) == raw_master && skew <= NICKNAME_CLAIM_SKEW_MS &&
                    verify_ed25519(proof.master_key, proof.sig,
                                   nickname_claim_message(nickname, data->peer_id, raw_master, proof.ts_ms));
    if (!ok) {
        send_json(ws, {{"type", "nickname_error"}, {"error", "invalid_claim"}, {"nickname", nickname}});
        return;
    }

    // Auto-release old nickname if peer already has one
    auto old = state.peer_to_nickname.find(data->peer_id);
    if (old != state.peer_to_nickname.end()) {
        erase_nickname_binding(state, old->second, data->peer_id);
    }

    // Check availability — but a STALE binding (expired TTL, or held by a peer whose
    // socket is gone) is evicted here so it can't permanently block a fresh claim.
    // This is the fix for "nickname stayed bound to a dead old identity".
    if (state.nickname_to_peer.count(nickname) && !nickname_binding_is_stale(state, nickname)) {
        send_json(ws, {{"type", "nickname_error"}, {"error", "taken"}});
        return;
    }

    state.nickname_to_peer[nickname] = data->peer_id;
    state.peer_to_nickname[data->peer_id] = nickname;
    state.nickname_expiry[nickname] = now_unix_secs() + NICKNAME_TTL_SECS;
    // Handed back verbatim on resolve with the signature, which resolvers check
    // again. Never used for relay-side routing.
    state.nickname_to_master[nickname] = raw_master;
    state.nickname_proof[nickname] = proof;
    send_json(ws, {{"type", "nickname_claimed"}, {"nickname", nickname}});
}

static void handle_release_nickname(SSLWebSocket* ws, PerSocketData* data,
                                     RelayState& state) {
    auto it = state.peer_to_nickname.find(data->peer_id);
    if (it != state.peer_to_nickname.end()) {
        erase_nickname_binding(state, it->second, data->peer_id);
    }
    send_json(ws, {{"type", "nickname_released"}});
}

static void handle_resolve_nickname(SSLWebSocket* ws, PerSocketData* /*data*/,
                                     const std::string& raw_nick, RelayState& state) {
    std::string nickname = to_lowercase(raw_nick);
    // A stale binding (expired / dead holder) must resolve as not_found, not return a
    // dead peer_id the requester would then friend-request into the void.
    if (nickname_binding_is_stale(state, nickname)) {
        send_json(ws, {{"type", "nickname_error"}, {"error", "not_found"}, {"nickname", nickname}});
        return;
    }
    auto it = state.nickname_to_peer.find(nickname);
    json reply = {{"type", "nickname_resolved"}, {"nickname", nickname},
                  {"peer_id", it->second}};
    auto mit = state.nickname_to_master.find(nickname);
    if (mit != state.nickname_to_master.end()) reply["master_id"] = mit->second;
    auto pit = state.nickname_proof.find(nickname);
    if (pit != state.nickname_proof.end()) {
        reply["master_key"] = pit->second.master_key;
        reply["ts"] = pit->second.ts_ms;
        reply["sig"] = pit->second.sig;
    }
    send_json(ws, reply);
}

// ── Multi-device link codes (Step 4) — mirrors the nickname registry ──────────

static std::string to_uppercase(std::string_view s) {
    std::string out(s);
    for (char& c : out) c = static_cast<char>(std::toupper(static_cast<unsigned char>(c)));
    return out;
}

static bool is_valid_link_code(std::string_view code) {
    if (code.size() != 6) return false;
    for (char c : code) {
        if (!std::isupper(static_cast<unsigned char>(c)) &&
            !std::isdigit(static_cast<unsigned char>(c))) {
            return false;
        }
    }
    return true;
}

// LINK_CODE_TTL_SECS: a claimed code lives 5 minutes, then the sweep releases it.
static constexpr uint64_t LINK_CODE_TTL_SECS = 300;

static void handle_claim_link_code(SSLWebSocket* ws, PerSocketData* data,
                                    const std::string& raw_code, RelayState& state) {
    if (data->is_guest) return;

    std::string code = to_uppercase(raw_code);
    if (!is_valid_link_code(code)) {
        send_json(ws, {{"type", "link_code_error"}, {"error", "invalid"}});
        return;
    }

    // Auto-release the peer's previous code if any.
    auto old = state.peer_to_linkcode.find(data->peer_id);
    if (old != state.peer_to_linkcode.end()) {
        state.linkcode_expiry.erase(old->second);
        state.linkcode_to_peer.erase(old->second);
        state.peer_to_linkcode.erase(old);
    }

    if (state.linkcode_to_peer.count(code)) {
        send_json(ws, {{"type", "link_code_error"}, {"error", "taken"}});
        return;
    }

    state.linkcode_to_peer[code] = data->peer_id;
    state.peer_to_linkcode[data->peer_id] = code;
    state.linkcode_expiry[code] = now_unix_secs() + LINK_CODE_TTL_SECS;
    send_json(ws, {{"type", "link_code_claimed"}, {"code", code}});
}

static void handle_release_link_code(SSLWebSocket* ws, PerSocketData* data,
                                      RelayState& state) {
    auto it = state.peer_to_linkcode.find(data->peer_id);
    if (it != state.peer_to_linkcode.end()) {
        state.linkcode_expiry.erase(it->second);
        state.linkcode_to_peer.erase(it->second);
        state.peer_to_linkcode.erase(it);
    }
    send_json(ws, {{"type", "link_code_released"}});
}

// How long a connection (or an IP) is refused after `failures` failed guesses:
// nothing for the first LINK_RESOLVE_FREE_ATTEMPTS, then 60 s doubling per
// further failure to a 15-minute ceiling.
static std::chrono::seconds link_block_duration(uint32_t failures) {
    if (failures < LINK_RESOLVE_FREE_ATTEMPTS) return std::chrono::seconds(0);
    uint32_t steps = failures - LINK_RESOLVE_FREE_ATTEMPTS;
    if (steps > 8) steps = 8;  // 60 << 8 already exceeds the ceiling
    int64_t secs = static_cast<int64_t>(LINK_RESOLVE_BLOCK_BASE_SECS) << steps;
    if (secs > LINK_RESOLVE_BLOCK_MAX_SECS) secs = LINK_RESOLVE_BLOCK_MAX_SECS;
    return std::chrono::seconds(secs);
}

// Record one failed guess against this connection AND its IP, and arm the
// matching block on both.
static void note_link_resolve_failure(PerSocketData* data, RelayState& state) {
    auto now = std::chrono::steady_clock::now();

    data->link_resolve_failures++;
    auto per_conn = link_block_duration(data->link_resolve_failures);
    if (per_conn.count() > 0) data->link_resolve_block_until = now + per_conn;

    if (data->ip_key.empty()) return;
    auto& guess = state.link_guesses.note(data->ip_key, socket_share(state, data));
    guess.failures++;
    guess.last_failure = now;
    auto per_ip = link_block_duration(guess.failures);
    if (per_ip.count() > 0) guess.block_until = now + per_ip;
}

// True while either the connection or its IP is inside a guessing block.
static bool link_resolve_blocked(const PerSocketData* data, const RelayState& state) {
    auto now = std::chrono::steady_clock::now();
    if (now < data->link_resolve_block_until) return true;
    if (data->ip_key.empty()) return false;
    const LinkGuess* guess = state.link_guesses.find(data->ip_key);
    return guess && now < guess->block_until;
}

// Resolving a link code is a GUESS AT A SECRET, not a message.
//
// The code is six characters over a 36^6 keyspace and it is the passphrase of a
// full `.hollow` identity backup: the sibling device hands it the whole
// identity. Unthrottled, that is a remote brute force of somebody's entire
// account at line rate, and the endpoint used to require nothing but
// authentication — guests included, with the socket's own data ignored.
//
// So: guests are refused (they never link a device), then five free attempts
// per connection, then 60 s doubling to a 15-minute cap. Per-connection alone
// is worth nothing because reconnecting resets it, so the same budget is kept
// per ip_limit_key (see RelayState::link_guesses for why that per-IP state is a
// deliberate exception to the relay's "connection caps only" rule). A correct
// guess clears both — a real linking device never sees any of this.
static void handle_resolve_link_code(SSLWebSocket* ws, PerSocketData* data,
                                      const std::string& raw_code, RelayState& state) {
    // Mirrors handle_claim_link_code: a guest has no identity to link to.
    if (data->is_guest) return;

    if (link_resolve_blocked(data, state)) {
        // Attempting while blocked is itself an attempt, so it extends the
        // block — otherwise a prober just keeps hammering through the window.
        note_link_resolve_failure(data, state);
        send_json(ws, {{"type", "link_code_error"}, {"error", "too_many_attempts"}});
        return;
    }

    std::string code = to_uppercase(raw_code);
    auto it = state.linkcode_to_peer.find(code);
    if (it == state.linkcode_to_peer.end()) {
        note_link_resolve_failure(data, state);
        send_json(ws, {{"type", "link_code_error"}, {"error", "not_found"}, {"code", code}});
        return;
    }
    // Honor TTL even if the sweep hasn't run yet.
    auto exp = state.linkcode_expiry.find(code);
    if (exp != state.linkcode_expiry.end() && now_unix_secs() > exp->second) {
        state.linkcode_expiry.erase(code);
        state.peer_to_linkcode.erase(it->second);
        state.linkcode_to_peer.erase(it);
        note_link_resolve_failure(data, state);
        send_json(ws, {{"type", "link_code_error"}, {"error", "not_found"}, {"code", code}});
        return;
    }
    std::string peer_id = it->second;
    // One-shot: consume the code on a successful resolve.
    state.linkcode_expiry.erase(code);
    state.peer_to_linkcode.erase(peer_id);
    state.linkcode_to_peer.erase(it);
    // A hit clears the budget on both counters: whoever this is, they had the
    // secret. A user who fat-fingered the code four times is back to zero.
    data->link_resolve_failures = 0;
    data->link_resolve_block_until = {};
    if (!data->ip_key.empty()) state.link_guesses.erase(data->ip_key);
    send_json(ws, {{"type", "link_code_resolved"}, {"code", code}, {"peer_id", peer_id}});
}

// Release link codes whose 5-minute TTL has elapsed (server-side backstop; the
// live countdown is client-side). Called from the offline-buffer sweep timer.
void sweep_link_codes(RelayState& state) {
    uint64_t now = now_unix_secs();
    std::vector<std::string> expired;
    for (auto& [code, exp] : state.linkcode_expiry) {
        if (now > exp) expired.push_back(code);
    }
    for (auto& code : expired) {
        auto it = state.linkcode_to_peer.find(code);
        if (it != state.linkcode_to_peer.end()) {
            state.peer_to_linkcode.erase(it->second);
            state.linkcode_to_peer.erase(it);
        }
        state.linkcode_expiry.erase(code);
    }
}

// Drop per-IP link-guess records that have gone quiet, so the map only ever
// holds addresses that are actively guessing. An entry survives its idle window
// while a block is still running, or a prober could sit out the sweep and get a
// clean slate. Called from the offline-buffer sweep timer.
void sweep_link_guesses(RelayState& state) {
    auto now = std::chrono::steady_clock::now();
    state.link_guesses.erase_if([now](const std::string&, const LinkGuess& g) {
        auto idle = std::chrono::duration_cast<std::chrono::seconds>(now - g.last_failure).count();
        return idle >= LINK_GUESS_EXPIRE_SECS && now >= g.block_until;
    });
}

// A member's `roster_check` (roster_check.h): the statements the relay holds for one
// identity whose device the asker sees in a server room, or null. Every refusal answers
// the same null, so the answer tells nothing about why.
static void handle_roster_check(SSLWebSocket* ws, PerSocketData* data, const json& j, RelayState& state) {
    roster_check::Facts f;
    f.full = !data->is_guest && !data->is_fetch;
    f.master = json_text(j, "master");
    f.device = json_text(j, "device");
    f.nonce = json_text(j, "n");
    f.room = json_text(j, "room");
    const RosterBook::Held* held = nullptr;
    auto rit = state.ws_rooms.find(f.room);
    if (rit != state.ws_rooms.end()) {
        WsRoom& r = rit->second;
        auto mine = r.peers.find(data->peer_id);
        f.asker_in_room = mine != r.peers.end() && mine->second == ws;
        Audience aud = audience(state, r, f.room);
        f.locked = aud.locked;
        auto door = r.doors.open.find(data->peer_id);
        f.newest_door = door != r.doors.open.end() && door->second == door_room::PROVED;
        auto dev = r.peers.find(f.device);
        f.device_listed = dev != r.peers.end() &&
                          presence::listed(f.device, dev->second, data->peer_id,
                                           [&](const std::string& pid) { return aud.shares(pid, data->peer_id); });
        held = state.roster_book.get(f.master);
        // The fold runs only for an ask every other rule admits.
        f.placed = true;
        if (!held || !roster_check::answers(f)) {
            f.placed = false;
        } else {
            f.placed = roster_check::places(state.roster_book.fold(*held, wall_now_ms(), relay_roster_crypto()), f.device);
        }
    }
    const bool answered = held && roster_check::answers(f);
    // Only shape-checked fields are echoed.
    auto echo = [](bool ok, const std::string& v) { return ok ? v : std::string(); };
    json head = {{"type", "roster_checked"},
                 {"room", echo(roster_check::room_shape(f.room), f.room)},
                 {"master", echo(is_peer_id_shape(f.master), f.master)},
                 {"device", echo(is_peer_id_shape(f.device), f.device)},
                 {"n", echo(roster_check::nonce_shape(f.nonce), f.nonce)}};
    std::string text = head.dump();
    text.pop_back();
    text += ",\"roster\":";
    text += answered ? state.roster_book.dump(*held) : std::string("null");
    text += "}";
    send_stream(ws, std::string_view(text), false, Meta::answer());
}

// A join of an app before 0.14 (old_clients.h) closes its socket 1008, which ends a
// session: a full socket's after a hint its app waits out, a fetch socket's at once. True
// when the socket closed; past that its user data is gone.
static bool refuses_old_client(SSLWebSocket* ws, PerSocketData* data, RelayState& state, const std::string& room,
                               bool pv2) {
    if (old_clients::admits_every_app(state.limits.client_floor)) return false;
    const bool any_marked = state.old_clients.size() != 0;
    if (pv2) {
        if (any_marked && !data->is_guest) state.old_clients.clear(breaker_hash(state, 'o', data->peer_id));
        return false;
    }
    const uint64_t device = breaker_hash(state, 'o', data->peer_id);
    const old_clients::Join join{data->is_fetch, data->is_guest, pv2, room, data->peer_id};
    if (!old_clients::join_is_old(false, join, any_marked && state.old_clients.marked(device))) return false;
    if (data->is_fetch) {
        close_once(ws, 1008, "client_outdated");
        return true;
    }
    state.old_clients.mark(device, socket_share(state, data));
    close_once(ws, 1008, "client_outdated", old_clients::HINT);
    return true;
}

// Session control (section 9.4 to 9.7). Returns true when `type` was one; the socket
// may be closed afterwards.
static bool handle_session_control(SSLWebSocket* ws, PerSocketData* data, const json& j, const std::string& type,
                                   RelayState& state);

static void handle_text_message(SSLWebSocket* ws, PerSocketData* data,
                                 const json& j, const std::string& type, RelayState& state,
                                 const Config& config, const CastSeen& seen) {
    if (handle_session_control(ws, data, j, type, state)) return;

    if (type == "join") {
        // An `inbox:{master}` join may show the device's roster; an ordinary join
        // shows none. The 0.11 master-signed list (`inbox_proof`) proves nothing:
        // anyone holding the master key can sign one.
        auto rit = j.find("inbox_roster");
        const json* inbox_roster =
            (rit != j.end() && rit->is_object()) ? &(*rit) : nullptr;
        // Wrong types read as absent: a full answer and per-change frames.
        auto pv = j.find("pv");
        auto have = j.find("have");
        const bool pv2 = pv != j.end() && pv->is_number_unsigned() && pv->get<uint64_t>() == 2;
        const std::string room = j.value("room", "");
        if (refuses_old_client(ws, data, state, room, pv2)) return;
        handle_join(ws, data, room, state, inbox_roster, json_text(j, "door_proof"), pv2 ? 2 : 0,
                    have != j.end() && have->is_boolean() && have->get<bool>());
    } else if (type == "leave") {
        // Only this socket's own slot: a fetch socket's leave must not unjoin the
        // device's full node.
        std::string room = j.value("room", "");
        leave_room(state, data->peer_id, room, ws);
        data->fetch_rooms.erase(room);
        data->presence_withheld.erase(room);
        if (session::Session* s = live_session(state, data)) s->rooms.erase(room);
    } else if (type == "msg") {
        handle_msg(data, j.value("room", ""), j.value("data", ""), state, seen);
    } else if (type == "direct") {
        handle_direct(data, j.value("room", ""), j.value("target", ""),
                      j.value("data", ""), state);
    } else if (type == "check_peers") {
        // Lightweight liveness check: the client names peer ids, the relay says
        // which are up. Still deliberately unthrottled — throttling it would
        // silently degrade the heal that brings an "offline" friend back — but
        // it is no longer an oracle for ARBITRARY ids.
        //
        // It used to answer for any peer_id at all, which made the relay a
        // presence lookup service: hand it an id off a profile card and it told
        // you whether that person was online, right now, with no relationship of
        // any kind required. Now an id is reported only when the caller and that
        // peer are in at least one of the SAME rooms — the one relationship the
        // relay can actually verify, and the same gate `discover_peers` already
        // applies. That costs the real caller nothing: the client auto-joins
        // dm_room_code(me, friend) for EVERY accepted friend on connect
        // (swarm.rs, WsEvent::Connected), so an online friend it has lost track
        // of is always a co-member, which is exactly the case the heal exists
        // for. A stranger's id shares no room and simply never appears.
        //
        // Guests are refused outright: a browser viewer has no friends to heal.
        json online_peers = json::array();
        if (!data->is_guest && j.contains("peers") && j["peers"].is_array()) {
            size_t walked = 0;
            const auto co_members = collect_room_co_members(
                state, data->peer_id, MAX_CHECK_PEERS_SCAN, walked);
            breaker::bump(std::min<int64_t>(static_cast<int64_t>((walked + breaker::IDS_PER_W - 1) / breaker::IDS_PER_W),
                                            breaker::CHECK_PEERS_SCAN_W));
            size_t asked = 0;
            for (auto& pid : j["peers"]) {
                if (++asked > MAX_CHECK_PEERS_QUERY) break;
                if (!pid.is_string()) continue;
                const std::string& peer_id = pid.get_ref<const std::string&>();
                if (!is_peer_id_shape(peer_id)) continue;
                if (!co_members.count(peer_id)) continue;
                // A hidden device is connected, and offline to everyone else.
                auto sock = state.peer_sockets.find(peer_id);
                if (sock != state.peer_sockets.end() && !sock->second->getUserData()->hidden) {
                    online_peers.push_back(peer_id);
                }
            }
        }
        // `active_rooms` is answered as a constant empty array and the room
        // probe behind it is GONE. It reported whether an arbitrary room code
        // held any peers, and DM room codes are a deterministic function of the
        // two master peer_ids — so anyone holding two peer_ids could ask the
        // relay whether those two people were talking. No client has ever used
        // the reply (swarm.rs discards it), but the field stays on the wire
        // because ServerMsg::PeerStatus can't deserialize without it.
        send_json(ws, {{"type", "peer_status"},
                       {"online", online_peers},
                       {"active_rooms", json::array()}});
    } else if (type == "discover_peers") {
        // Members only: a room code is no roster lookup. The answer names nobody: it is the
        // digest of what this socket's rosters and presence frames name, which the client
        // compares with what it was told, re-joining only on a difference. The `digest` flag
        // clients send is not read.
        const std::string room = j.value("room", "");
        auto rit = room.empty() ? state.ws_rooms.end() : state.ws_rooms.find(room);
        json answer = {{"type", "discovered_peers"}, {"room", room}, {"peers", json::array()}};
        const SSLWebSocket* slot = nullptr;
        if (rit != state.ws_rooms.end()) {
            auto pit = rit->second.peers.find(data->peer_id);
            if (pit != rit->second.peers.end()) slot = pit->second;
        }
        if (slot != ws) {
            answer["joined"] = false;
        } else {
            WsRoom& r = rit->second;
            const int64_t now_ms = steady_ms();
            // A door grace that ran out is told first, so the digest never runs ahead
            // of the presence frames it sums.
            if (state.door_grace_rooms.count(room) && !expire_door_grace(state, room, r, now_ms)) {
                state.door_grace_rooms.erase(room);
            }
            Audience aud = audience(state, r, room);
            aud.now_ms = now_ms;
            const bool sees = peer_sees_room(r, aud, data->peer_id, r.owners.count(data->peer_id) != 0);
            // Nor ahead of a batch the room's log still owes this socket.
            flush_viewer(room, r, data->peer_id, ws, sees);
            const presence::Digest d = presence::digest_of(
                r.peers, data->peer_id, sees, [&](const std::string& pid) { return aud.shares(pid, data->peer_id); });
            answer["digest"] = d.sum;
            answer["count"] = d.count;
            breaker::bump(static_cast<int64_t>((d.count + breaker::IDS_PER_W - 1) / breaker::IDS_PER_W));
        }
        send_json(ws, answer);
    } else if (type == "roster_check") {
        handle_roster_check(ws, data, j, state);
    } else if (type == "subscribe") {
        static const json no_topics = json::array();
        auto topics = j.find("topics");
        handle_subscribe(data, j.value("room", ""), topics != j.end() ? *topics : no_topics, state);
    } else if (type == "claim_nickname") {
        handle_claim_nickname(ws, data, j, state);
    } else if (type == "release_nickname") {
        handle_release_nickname(ws, data, state);
    } else if (type == "resolve_nickname") {
        handle_resolve_nickname(ws, data, j.value("nickname", ""), state);
    } else if (type == "claim_link_code") {
        handle_claim_link_code(ws, data, j.value("code", ""), state);
    } else if (type == "release_link_code") {
        handle_release_link_code(ws, data, state);
    } else if (type == "resolve_link_code") {
        handle_resolve_link_code(ws, data, j.value("code", ""), state);
    } else if (type == "register_push_token") {
        handle_register_push_token(ws, data, j.value("token", ""),
                                   j.value("platform", ""), state);
    } else if (type == "unregister_push_token") {
        handle_unregister_push_token(data, state);
    } else if (type == "kill_deposit") {
        handle_kill_deposit(ws, data, j, state);
    } else if (type == "kill_ack") {
        handle_kill_ack(data, j, state);
    } else if (type == "lock_get") {
        handle_lock_get(ws, data, j, state);
    } else if (type == "lock_put") {
        handle_lock_put(ws, data, j, state);
    } else if (type == "set_push_prefs") {
        handle_set_push_prefs(data, j, state);
    } else if (type == "mute_siblings") {
        handle_mute_siblings(data, j, state);
    } else if (type == "set_offline_buffer") {
        handle_set_offline_buffer(data, j, state);
    } else if (type == "report") {
        handle_report(ws, data, j, state);
    } else if (type == "set_topic_buffer") {
        handle_set_topic_buffer(data, j, state);
    } else if (type == "topic_catchup") {
        handle_topic_catchup(ws, data, j, state);
    } else if (type == "get_turn_credentials") {
        // TURN credentials over the LIVE authenticated WS connection —
        // replaces the open HTTP /turn-credentials endpoint for current
        // clients: no fresh TLS handshake per refresh, retries ride the
        // client's normal reconnect machinery, and the credentials sit
        // behind relay auth instead of being farmable by anyone. The open
        // HTTP endpoint is gone (http_handlers.cpp).
        if (data->is_guest) {
            send_json(ws, {{"type", "turn_credentials"}, {"error", "auth required"}});
        } else if (config.turn_secret.empty()) {
            send_json(ws, {{"type", "turn_credentials"}, {"error", "TURN not configured"}});
        } else {
            uint64_t ttl = 3600;
            uint64_t expiry = now_unix_secs() + ttl;
            std::string username = std::to_string(expiry) + ":hollow";
            std::string password = hmac_sha1_base64(config.turn_secret, username);
            send_json(ws, {{"type", "turn_credentials"},
                           {"username", username},
                           {"password", password},
                           {"ttl", ttl},
                           {"uris", turn_uris(config.domain)}});
        }
    } else if (type == "get_media_forwarder") {
        // Media forwarder discovery (media forwarding step 3) — mirrors
        // get_turn_credentials: authenticated WS only, NEVER an HTTP variant
        // (no caller identity at the HTTP layer — same reasoning as the
        // removed /turn-credentials endpoint). Zero-knowledge preserved: one
        // static peer_id from startup config plus a liveness bit from
        // peer_sockets; no per-stream metadata exists on the relay.
        if (data->is_guest) {
            send_json(ws, {{"type", "media_forwarder"}, {"error", "auth required"}});
        } else if (config.forwarder_peer_id.empty()) {
            send_json(ws, {{"type", "media_forwarder"}, {"error", "not configured"}});
        } else {
            send_json(ws, {{"type", "media_forwarder"},
                           {"peer_id", config.forwarder_peer_id},
                           {"online", state.peer_sockets.count(config.forwarder_peer_id) > 0}});
        }
    }
    // `get_bandwidth` (older clients still poll it every 30 s) is an unknown
    // command now and falls through silently, like any other.
}

// DoS protection: per-IP limits (34 conns, 10 new/min), guest rate limiting (10 broadcasts/min),
// Ed25519 auth + license key revocation. IPs tracked in-memory only, never logged.


// Release the device's temporary nickname (with its expiry, master and proof) and its
// link code: they belong to a socket, or to a session while it waits for one.
static void release_bindings(RelayState& state, const std::string& peer_id) {
    auto nit = state.peer_to_nickname.find(peer_id);
    if (nit != state.peer_to_nickname.end()) {
        state.nickname_expiry.erase(nit->second);
        state.nickname_to_peer.erase(nit->second);
        state.nickname_to_master.erase(nit->second);
        state.nickname_proof.erase(nit->second);
        state.peer_to_nickname.erase(nit);
    }
    auto lit = state.peer_to_linkcode.find(peer_id);
    if (lit != state.peer_to_linkcode.end()) {
        state.linkcode_expiry.erase(lit->second);
        state.linkcode_to_peer.erase(lit->second);
        state.peer_to_linkcode.erase(lit);
    }
}

// Who wrote the DMs the device has not read: in its offline queue, and in its session's
// ring until the device acked them. A quiet direct is no DM a wake waits for.
static std::unordered_set<std::string> unread_dm_senders(const RelayState& state, const std::string& device) {
    std::unordered_set<std::string> out;
    if (auto q = state.offline_buffer.find(device); q != state.offline_buffer.end()) {
        for (const auto& m : q->second) {
            if (!m.is_channel && !m.quiet) out.insert(m.sender);
        }
    }
    if (auto s = state.sessions.find(device); s != state.sessions.end()) {
        for (const session::Frame& f : s->second.ring.entries()) {
            if (f.kind != session::Kind::Direct && f.kind != session::Kind::DirectImage) continue;
            if (f.bytes) out.insert(binary_frame::direct_frame_sender(*f.bytes));
        }
    }
    return out;
}

// The device's socket is gone: it is offline for presence and push.
static void go_offline(RelayState& state, const std::string& peer_id) {
    // Its DM wake pace starts over (the token stays, needed for offline pushes): the hourly
    // budget bounds how often an OFFLINE device is woken, so each offline stretch starts
    // fresh. What waited goes once the app was up long enough to read it all; a login that
    // died before that leaves every wait whose message is still unread, and a held channel
    // push until the app joins that server (handle_join).
    switch (online(state, peer_id)) {
        case Online::Settled:
            state.dm_pace.forget(peer_id);
            state.channel_pace.drop_held(peer_id);
            break;
        case Online::Fresh:
            if (state.dm_pace.waiting(peer_id) == 0) {
                state.dm_pace.forget(peer_id);
            } else {
                const auto unread = unread_dm_senders(state, peer_id);
                state.dm_pace.restart(peer_id, [&](const std::string& sender) { return unread.count(sender) != 0; });
            }
            break;
        case Online::No: break;
    }

    // Its license seat is not touched here: a seat is a socket's, given back by .close.
    state.peer_sockets.erase(peer_id);
}

// Tear down all shared state for `peer_id`, owned by `expected_ws`. Only the
// socket that currently owns the peer's entries does the teardown: if a newer
// socket has already taken over (peer_sockets points elsewhere / room slots
// point at the successor), this is a stale duplicate closing and must NOT evict
// the live successor. `expected_ws` is the closing/evicted socket; room erases
// are gated on it via leave_room so a ghost can't unjoin the live socket.
static void cleanup_peer(RelayState& state, const std::string& peer_id,
                         SSLWebSocket* expected_ws,
                         bool suppress_peer_left) {
    // If a DIFFERENT socket now owns this peer_id, the closing socket is a stale
    // duplicate that was already replaced — skip the shared cleanup (nickname,
    // push, peer_sockets) so we don't tear down the live successor's
    // state. The per-room leave below is always safe to run because leave_room
    // is itself gated on expected_ws.
    // (In the supersede path cleanup_peer is called while peer_sockets still
    // points at the ghost — owns_peer is true there, so the ghost's shared
    // state IS cleared before the new socket registers, exactly as intended.)
    auto sock_it = state.peer_sockets.find(peer_id);
    bool owns_peer = (sock_it == state.peer_sockets.end() || sock_it->second == expected_ws);

    if (owns_peer) {
        release_bindings(state, peer_id);
        go_offline(state, peer_id);
    }

    auto pit = state.peer_rooms.find(peer_id);
    if (pit == state.peer_rooms.end()) return;

    // Copy the set since leave_room modifies it. leave_room only erases a room
    // slot that still points at expected_ws, so a stale duplicate can't unjoin
    // the live socket's rooms (and won't broadcast a spurious peer_left).
    std::vector<std::string> rooms(pit->second.begin(), pit->second.end());
    for (auto& room : rooms) {
        leave_room(state, peer_id, room, expected_ws, suppress_peer_left);
    }
    if (owns_peer) {
        state.peer_rooms.erase(peer_id);
    }
}

// --- Session lifecycle (section 9.2 and 9.7) ---------------------------------

using binary_frame::direct_frame_sender;

// A session ends: the 0x06 frames its ring holds move into offline_buffer under their
// room, each under its own cap there, so the replay on join and push take over.
// Broadcasts, topic frames, 0x02 chunks and JSON answers do not: the topic rings, sync
// and file asks cover them.
static void hand_off(RelayState& state, const std::string& peer, const std::vector<session::Frame>& frames) {
    for (const auto& f : frames) {
        if (f.kind == session::Kind::Other || !f.bytes || !f.binary) continue;
        buffer_offline_msg(peer, f.room, *f.bytes, state, direct_frame_sender(*f.bytes), f.share,
                           f.kind == session::Kind::DirectImage, f.kind == session::Kind::ChannelCopy);
    }
}

// A session in grace lets go of a room: its owner flag and door standing go with it,
// and the room goes with the last of its peers. Only the device's fetch socket can hold
// its slot by now, and that never owns or proves anything.
static void let_go(RelayState& state, const std::string& peer, const std::string& room) {
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;
    WsRoom& r = rit->second;
    r.held.erase(peer);
    r.owners.erase(peer);
    r.doors.leave(peer);
    if (r.peers.empty() && r.held.empty()) erase_room(state, rit);
}

// The device's session is gone now (grace over, `end`, evicted, or a fresh login of
// the device): its ring hands off, a session in grace lets go of its rooms and
// bindings, and a live socket goes on without a session, its rooms its own again.
// A paused session's grace leaves the long grace queue when the session resumes or ends.
static void drop_long_grace(RelayState& state, session::Session& s, const std::string& peer) {
    if (!s.long_grace) return;
    state.long_grace_ends.erase({s.grace_until, peer});
    s.long_grace = false;
}

static void end_session(RelayState& state, const std::string& peer) {
    auto it = state.sessions.find(peer);
    if (it == state.sessions.end()) return;
    session::Session& s = it->second;
    drop_long_grace(state, s, peer);
    if (s.state == session::State::Live) note_clean(state, s);
    hand_off(state, peer, session_bounds::ring_take_all(state, s));
    if (s.state == session::State::Grace) {
        for (const auto& [room, owner] : s.rooms) let_go(state, peer, room);
        release_bindings(state, peer);
    } else if (SSLWebSocket* ws = socket_of(state, s)) {
        ws->getUserData()->sid.clear();
        state.conns.reclass(reinterpret_cast<conn_book::Key>(ws), conn_book::Class::Loose);
    }
    session_bounds::release_ip_slot(state, s);
    state.sessions.erase(it);
}

// The session's socket is gone. Presence follows the socket: the device leaves every
// room's presence now. Delivery follows the session: it keeps its rooms with their
// owner flags and door standing, its filter, nickname and link code for the grace, and
// its socket's per-IP slot until it is gone.
static void enter_grace(RelayState& state, SSLWebSocket* ws, PerSocketData* data, session::Session& s) {
    const std::string& peer = data->peer_id;
    for (const auto& [room, owner] : s.rooms) {
        WsRoom& r = state.ws_rooms[room];
        auto pit = r.peers.find(peer);
        if (pit != r.peers.end() && pit->second == ws) {
            // A hidden device's rooms were told already.
            const bool seen = audience(state, r, room).sees(peer) && !data->hidden;
            r.peers.erase(pit);
            if (seen && !r.peers.empty()) announce_door_change(r, audience(state, r, room), room, peer, "peer_left");
        }
        r.held.insert(peer);
    }
    auto sock = state.peer_sockets.find(peer);
    if (sock != state.peer_sockets.end() && sock->second == ws) {
        state.peer_rooms.erase(peer);
        go_offline(state, peer);
    }
    note_clean(state, s);
    s.mailbox_mark = data->mailbox_mark;
    s.license_key = data->license_key;
    s.state = session::State::Grace;
    s.unacked_in = 0;
    if (s.breaker_until_ms > steady_ms()) {
        // A breaker pause: the grace runs from its end, and the session holds no per-IP
        // slot meanwhile (a day's hold of one of an address's slots would starve a CGNAT).
        session_bounds::release_ip_slot(state, s);
        state.session_book.to_grace(peer, "");
        drop_long_grace(state, s, peer);
        s.grace_until = std::chrono::steady_clock::time_point(std::chrono::milliseconds(s.breaker_until_ms)) +
                        std::chrono::seconds(g_grace_secs);
        state.long_grace_ends.emplace(s.grace_until, peer);
        s.long_grace = true;
        return;
    }
    session_bounds::hold_ip_slot(state, s, data->ip_key);
    s.grace_until = std::chrono::steady_clock::now() + std::chrono::seconds(g_grace_secs);
    state.grace_ends.emplace_back(s.grace_until, peer);
}

void end_unlicensed_grace(RelayState& state) {
    std::vector<std::string> ended;
    for (const auto& [peer, s] : state.sessions) {
        if (s.state == session::State::Grace && s.license_key && !state.license.admits(*s.license_key)) {
            ended.push_back(peer);
        }
    }
    for (const auto& peer : ended) end_session(state, peer);
}

// Whether the relay's fold of the identity's rosters still counts `peer` an owner of
// the inbox `room`. With no roster held for that identity there is nothing to judge.
static bool still_owner(RelayState& state, const std::string& room, const std::string& peer) {
    const auto* held = state.roster_book.get(room.substr(sizeof(INBOX_ROOM_PREFIX) - 1));
    if (!held) return true;
    return state.roster_book.fold(*held, wall_now_ms(), relay_roster_crypto()).is_member(peer);
}

// A full socket's fresh session. The table makes room first: each session it names
// ends as on expiry, and a live one's socket closes.
static void mint_session(RelayState& state, SSLWebSocket* ws, PerSocketData* data, const std::string& challenge,
                         const char* resume_failed) {
    const uint64_t share = socket_share(state, data);
    for (const auto& victim : session_bounds::make_room(state, share, data->peer_id)) {
        auto vit = state.sessions.find(victim);
        if (vit == state.sessions.end()) continue;
        SSLWebSocket* live = vit->second.state == session::State::Live ? socket_of(state, vit->second) : nullptr;
        end_session(state, victim);
        if (live && live != ws) live->end(1000, "session_lost");
    }
    session::Session s;
    s.sid = random_hex(session::SID_HEX_LEN / 2);
    s.peer_id = data->peer_id;
    s.door_nonce = challenge;
    s.share = share;
    s.group = data->group;
    s.minted_ms = steady_ms();
    // The fresh-start tier of the device's address block, told so a pacing client starts
    // its mirror there (quantized: it says only whether the block's pool ran dry).
    const int64_t credit = fresh_credit(state, data);
    begin_payer(state, s.acct, s.peer_id, breaker::Kind::Full, credit);
    data->sid = s.sid;
    json ok = {{"type", "auth_ok"},       {"sid", s.sid},      {"grace_secs", g_grace_secs},
               {"hb_secs", session::HB_SECS}, {"credit", credit}};
    // A pacing client mirrors the credit always and waits only on a relay that enforces.
    if (breaker::enforced()) ok["enforced"] = true;
    // The relay answers `roster_check`: told on every login and resume, so a client never
    // asks a relay a restart replaced by one without it.
    ok["roster_check"] = true;
    say_client_floor(state, ok);
    // The relay takes quiet directs (0x0B): told on login and resume like `roster_check`.
    ok["quiet_direct"] = true;
    if (resume_failed) ok["resume_failed"] = resume_failed;
    state.sessions[data->peer_id] = std::move(s);
    write_raw(ws, ok.dump(), uWS::OpCode::TEXT);
}

// Others see the device as its session asks: shown while active, hidden while inactive
// (plan section 8, decision 6). One pass tells every room it is in; the next waits at least
// PRESENCE_PASS_MS, longer after a pass that walked many peers. A change inside the gap waits
// for its end, and one undone meanwhile tells nobody. A socket whose session ended is on its
// way out and stays as it is.
static void settle_presence(RelayState& state, SSLWebSocket* ws, PerSocketData* data) {
    session::Session* s = live_session(state, data);
    if (!s || s->inactive == data->hidden) return;
    const auto now = std::chrono::steady_clock::now();
    if (now < data->next_presence_pass) {
        if (!data->presence_pass_queued) {
            data->presence_pass_queued = true;
            state.presence_due.emplace(data->next_presence_pass, data->peer_id);
        }
        return;
    }
    const bool hide = s->inactive;
    // The device pays one W per room its pass walks, when the pass runs (a deferred pass
    // too, never one its resume runs, which is flat); the announcements themselves are not
    // charged per recipient (M2).
    if (s->acct.ready && breaker::g_uncharged == 0) {
        s->acct.spend_w(static_cast<int64_t>(s->rooms.size()), steady_ms(), limits());
    }
    breaker::Uncharged per_room;
    uint64_t walked = 0;
    for (const auto& [room, owner] : s->rooms) {
        walked++;
        auto rit = state.ws_rooms.find(room);
        if (rit == state.ws_rooms.end()) continue;
        WsRoom& r = rit->second;
        auto pit = r.peers.find(data->peer_id);
        if (pit == r.peers.end() || pit->second != ws) continue;
        const Audience aud = audience(state, r, room);
        if (!aud.sees(data->peer_id)) continue;
        walked += r.peers.size();
        announce_door_change(r, aud, room, data->peer_id, hide ? "peer_left" : "peer_joined");
    }
    data->hidden = hide;
    data->next_presence_pass =
        now + std::max<std::chrono::microseconds>(std::chrono::milliseconds(PRESENCE_PASS_MS),
                                                  std::chrono::microseconds(walked * PRESENCE_PASS_US_PER_PEER));
}

// The session comes back on `ws`: from grace, or moved from a socket it is still live
// on, which closes silently. Nothing is rejoined and nothing resubscribed; what changed
// meanwhile is judged again, then in order: kill signals, one `members` per room, the
// ring after the device's count, and `peer_joined` where its presence had gone.
static void resume_session(RelayState& state, SSLWebSocket* ws, PerSocketData* data, session::Session& s,
                           uint64_t in_h, const std::string& challenge) {
    const std::string peer = data->peer_id;
#ifdef HOLLOW_RELAY_MEASURE
    if (data->meter) data->meter->resumed = true;
#endif
    // A resume costs a flat RESUME_W_PER_ROOM per room held (its `members`, the came-back
    // announcements, the grace before it); the one after a breaker pause costs nothing.
    breaker::Uncharged flat;
    drop_long_grace(state, s, peer);
    {
        const int64_t now = steady_ms();
        if (!s.acct.ready) begin_payer(state, s.acct, peer, breaker::Kind::Full, limits().w_full.start);
        s.acct.refill(now, limits());
        if (s.breaker_free) {
            s.breaker_free = false;
            s.breaker_until_ms = 0;
        } else {
            const int64_t w = breaker::RESUME_W_PER_ROOM * static_cast<int64_t>(s.rooms.size());
            s.acct.spend_w(w, now, limits());
        }
        s.group = data->group;
    }
    SSLWebSocket* old = s.state == session::State::Live ? socket_of(state, s) : nullptr;
    if (s.state == session::State::Grace) session_bounds::release_ip_slot(state, s);
    s.state = session::State::Live;
    s.unacked_in = 0;
    data->sid = s.sid;
    // What the device was already sent of its mailbox, from the socket it leaves.
    data->mailbox_mark = old ? old->getUserData()->mailbox_mark : s.mailbox_mark;
    data->pending_identity = s.pending_identity;
    data->pending_gen = s.pending_gen;
    // Proofs stay bound to the nonce the session was minted with; one back from a
    // snapshot has no door standing left and proves again on this socket's challenge.
    const bool reprove = s.restored;
    if (s.restored) s.door_nonce = challenge;
    s.restored = false;
    data->door_nonce = s.door_nonce;
    data->subscriptions = s.subscriptions;
    data->subscription_topics = 0;
    for (const auto& [room, topics] : s.subscriptions) data->subscription_topics += topics.size();
    // A socket the session moves from hands on what its rooms were told and its pace; back
    // from grace, the rooms saw it go and it comes back as the session asks.
    if (old) {
        data->hidden = old->getUserData()->hidden;
        data->next_presence_pass = old->getUserData()->next_presence_pass;
    } else {
        data->hidden = s.inactive;
    }
    // How presence reaches the device stays what its first join fixed.
    data->presence_v = old ? old->getUserData()->presence_v : s.presence_v;
    state.peer_sockets[peer] = ws;
    data->online_since = old ? old->getUserData()->online_since : std::chrono::steady_clock::now();
    auto& rooms_of = state.peer_rooms[peer];
    rooms_of.clear();

    std::vector<std::string> came_back;
    for (auto& [room, owner] : s.rooms) {
        rooms_of.insert(room);
        WsRoom& r = state.ws_rooms[room];
        // An owner the roster fold no longer counts loses the inbox.
        if (owner && is_inbox_room(room) && !still_owner(state, room, peer)) owner = false;
        if (owner) {
            r.owners.insert(peer);
            if (is_inbox_room(room)) data->inbox_identity = room.substr(sizeof(INBOX_ROOM_PREFIX) - 1);
        } else {
            r.owners.erase(peer);
        }
        auto pit = r.peers.find(peer);
        const bool present = old && pit != r.peers.end() && pit->second == old;
        r.peers[peer] = ws;
        r.held.erase(peer);
        if (!present) came_back.push_back(room);
    }
    if (old) {
        old->getUserData()->superseded = true;
        old->end(1000, "moved");
    }

    const bool gap = s.ring.gap_after(in_h);
    json resumed = {{"type", "resumed"},         {"h", s.in_h},          {"gap", gap},
                    {"reprove", reprove},        {"grace_secs", g_grace_secs}, {"hb_secs", session::HB_SECS}};
    // Said again on a resume: a restart may have brought up a relay that enforces.
    if (breaker::enforced()) resumed["enforced"] = true;
    resumed["roster_check"] = true;
    say_client_floor(state, resumed);
    resumed["quiet_direct"] = true;
    write_raw(ws, resumed.dump(), uWS::OpCode::TEXT);
    session_bounds::ring_ack(state, s, in_h);
    send_kill_signals(state, ws, peer);
    for (const auto& [room, owner] : s.rooms) {
        // Moved from a live socket, it is owed what that socket was not yet sent.
        WsRoom& r = state.ws_rooms[room];
        send_members(ws, room, r, peer, members_of(state, room, r, peer, owner).dump(), /*flush=*/old != nullptr,
                     /*withholdable=*/false);
    }
    s.ring.replay_after(in_h, [ws](const session::Frame& f, uint64_t n) {
        if (n) {
            write_raw(ws, session::gap_frame(n), uWS::OpCode::TEXT);
        } else {
            write_raw(ws, *f.bytes, f.binary ? uWS::OpCode::BINARY : uWS::OpCode::TEXT);
        }
    });
    // A mailbox deposit that fell into the gap would never come back: a resume joins
    // nothing, and only an inbox join replays the mailbox. So an inbox the session
    // still owns replays it here, counted like any stream frame.
    if (gap) {
        for (const auto& [room, owner] : s.rooms) {
            if (owner && is_inbox_room(room)) {
                replay_mailbox_no_delete(ws, room.substr(sizeof(INBOX_ROOM_PREFIX) - 1), room, state, /*all=*/true);
            }
        }
    }
    for (const auto& room : came_back) {
        WsRoom& r = state.ws_rooms[room];
        const Audience aud = audience(state, r, room);
        if (aud.sees(peer) && !data->hidden) announce_door_change(r, aud, room, peer, "peer_joined");
    }
    // The app is back and in sync, so its servers' channel pushes start over.
    for (const auto& [room, owner] : s.rooms) state.channel_pace.reset(peer, room);
    // A pass the old socket still owed.
    settle_presence(state, ws, data);
}

// --- The operator denylist (deny_list.h, design t14-deny) --------------------------------
//
// The refusals sit where each frame arrives: socket open, login, join, lock read and
// write, the three direct handlers and the deposit choke point. What follows is what an
// entry ADDED to the list does to what the relay already holds. It runs as the relay's
// own work (uncharged), collects every socket to close first and closes after (a close
// enters grace, which erases from the rooms walked), and logs counts only.

// The sockets an apply closes, each with the hint its client reads.
using DenyCloses = std::vector<std::pair<SSLWebSocket*, std::string_view>>;

static void run_closes(const DenyCloses& closes) {
    std::unordered_set<SSLWebSocket*> done;
    for (const auto& [ws, hint] : closes) {
        if (!done.insert(ws).second) continue;
        close_once(ws, 1008, hint == NETWORK_DENIED ? "network_denied" : "account_denied", hint);
    }
}

// Every buffered DM-queue frame `drop` names leaves, keeping the byte budget in step.
template <typename Pred>
static void drop_offline_where(RelayState& state, Pred drop) {
    for (auto it = state.offline_buffer.begin(); it != state.offline_buffer.end();) {
        auto& q = it->second;
        for (auto m = q.begin(); m != q.end();) {
            if (drop(it->first, *m)) {
                state.buffer_index.released(m->seq);
                m = q.erase(m);
            } else {
                ++m;
            }
        }
        it = q.empty() ? state.offline_buffer.erase(it) : std::next(it);
    }
}

// The same for the frames of every topic ring.
template <typename Pred>
static void drop_ring_frames_where(RelayState& state, Pred drop) {
    for (auto& [key, tb] : state.topic_buffers) {
        for (auto f = tb.frames.begin(); f != tb.frames.end();) {
            if (drop(*f)) {
                tb.bytes -= std::min(tb.bytes, f->frame.size());
                state.buffer_index.released(f->seq);
                f = tb.frames.erase(f);
            } else {
                ++f;
            }
        }
    }
}

// A denied server's or meeting's room goes whole: everyone in it is told once (a
// session in grace into its ring, replayed on resume) and nothing of the room stays
// for delivery, presence or a resume to find. No `peer_left`: everyone goes at once.
static void drop_denied_room(RelayState& state, const std::string& room) {
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return;
    WsRoom& r = rit->second;
    const Bytes notice = shared_bytes(room_denied(room).dump());
    std::set<std::string> holders;
    for (auto& [pid, sock] : r.peers) {
        holders.insert(pid);
        send_stream(sock, notice, false, Meta::answer());
        PerSocketData* d = sock->getUserData();
        d->fetch_rooms.erase(room);
        d->presence_withheld.erase(room);
        if (auto sub = d->subscriptions.find(room); sub != d->subscriptions.end()) {
            d->subscription_topics -= std::min(d->subscription_topics, sub->second.size());
            d->subscriptions.erase(sub);
        }
    }
    for (const auto& pid : r.held) {
        holders.insert(pid);
        send_held(state, pid, notice, false, Meta::answer());
    }
    for (const auto& pid : holders) {
        if (auto pr = state.peer_rooms.find(pid); pr != state.peer_rooms.end()) pr->second.erase(room);
        if (auto sit = state.sessions.find(pid); sit != state.sessions.end()) {
            sit->second.rooms.erase(room);
            sit->second.subscriptions.erase(room);
        }
    }
    state.door_grace_rooms.erase(room);
    erase_room(state, rit);
}

// Servers added: their rooms, rings (the `~join` parking ring too) and buffered copies
// go, and their channel-push throttles. The join lock record stays, frozen.
static void deny_servers(RelayState& state, const std::set<std::string>& servers) {
    if (servers.empty()) return;
    auto listed = [&](std::string_view room) { return servers.count(deny::lower(room)) != 0; };
    std::vector<std::string> rooms;
    for (const auto& [name, r] : state.ws_rooms) {
        if (listed(name)) rooms.push_back(name);
    }
    for (const auto& name : rooms) drop_denied_room(state, name);
    state.channel_pace.forget_servers([&](const std::string& server) { return listed(server); });
    for (auto it = state.topic_buffers.begin(); it != state.topic_buffers.end();) {
        it = listed(std::string_view(it->first).substr(0, it->first.find('\0'))) ? erase_topic_buffer(state, it)
                                                                                 : std::next(it);
    }
    drop_offline_where(state, [&](const std::string&, const RelayState::BufferedMsg& m) { return listed(m.room); });
}

// A listed identity's devices and the master itself: every socket of theirs closes, a
// session in grace ends, and nothing they registered stays (decision 3). The frames
// they put into anyone's buffer or ring go too, now or (`scan` false, a device learned
// on a show) on the next deny tick, so a flood of fresh devices costs one walk a tick.
static void purge_denied_peers(RelayState& state, const std::set<std::string>& peers, DenyCloses& closes,
                               bool scan) {
    if (peers.empty()) return;
    for (auto* ws : state.open_sockets) {
        const PerSocketData* d = ws->getUserData();
        if (d->authenticated && !d->closing && peers.count(d->peer_id)) closes.push_back({ws, ACCOUNT_DENIED});
    }
    for (const auto& p : peers) {
        if (grace_session(state, p)) end_session(state, p);
        state.push_tokens.erase(p);
        state.push_prefs.erase(p);
        state.offline_optin.erase(p);
        forget_pace(state, p);
        state.registrations.remove(p);
        // Its own queue, and for the master its mailbox.
        if (auto q = state.offline_buffer.find(p); q != state.offline_buffer.end()) {
            for (const auto& m : q->second) state.buffer_index.released(m.seq);
            state.offline_buffer.erase(q);
        }
    }
    if (!scan) {
        state.deny.scan_due.insert(peers.begin(), peers.end());
        return;
    }
    drop_offline_where(state, [&](const std::string&, const RelayState::BufferedMsg& m) { return peers.count(m.sender) != 0; });
    drop_ring_frames_where(state, [&](const RelayState::TopicFrame& f) { return peers.count(f.sender) != 0; });
}

// Networks added: every socket from one closes, and a session in grace that last came
// from one ends.
static void deny_networks(RelayState& state, const std::set<std::string>& nets, DenyCloses& closes) {
    if (nets.empty()) return;
    for (auto* ws : state.open_sockets) {
        const PerSocketData* d = ws->getUserData();
        if (!d->closing && !d->ip_key.empty() && nets.count(d->ip_key)) closes.push_back({ws, NETWORK_DENIED});
    }
    std::vector<std::string> ended;
    for (const auto& [peer, s] : state.sessions) {
        if (s.state == session::State::Grace && nets.count(s.ip_key)) ended.push_back(peer);
    }
    for (const auto& peer : ended) end_session(state, peer);
}

// What `d` changes about what the relay holds; the list it compares against is already
// the one every refusal reads.
static void apply_denials(RelayState& state, const deny::Diff& d) {
    breaker::Uncharged relay_work;
    for (const auto& m : d.removed.identities) state.deny.learned.forget(m);
    std::set<std::string> peers(d.added.identities.begin(), d.added.identities.end());
    for (const auto& m : d.added.identities) {
        if (const auto* held = state.roster_book.get(m)) {
            const roster::State st = state.roster_book.fold(*held, wall_now_ms(), relay_roster_crypto());
            state.deny.learn_fold(m, st.members, st.pending);
        }
        for (auto& dev : state.deny.learned.devices_of(m)) peers.insert(std::move(dev));
    }
    DenyCloses closes;
    deny_servers(state, d.added.servers);
    purge_denied_peers(state, peers, closes, /*scan=*/true);
    deny_networks(state, d.added.networks, closes);
    run_closes(closes);
}

// Devices learned on a show since the last call: their sockets close and their data
// goes now, their frames in other people's buffers on the next deny tick. Runs after a
// loop iteration (main.cpp), never inside a handler.
void deny_settle(RelayState& state) {
    if (state.deny.purge_due.empty()) return;
    try {
        breaker::Uncharged relay_work;
        const std::set<std::string> peers(state.deny.purge_due.begin(), state.deny.purge_due.end());
        state.deny.purge_due.clear();
        DenyCloses closes;
        purge_denied_peers(state, peers, closes, /*scan=*/false);
        run_closes(closes);
    } catch (const std::exception&) {
        fprintf(stderr, "[deny] settling learned devices stopped short\n");
    }
}

static void deny_scan(RelayState& state) {
    if (state.deny.scan_due.empty()) return;
    const std::set<std::string> peers = std::move(state.deny.scan_due);
    state.deny.scan_due.clear();
    drop_offline_where(state, [&](const std::string&, const RelayState::BufferedMsg& m) { return peers.count(m.sender) != 0; });
    drop_ring_frames_where(state, [&](const RelayState::TopicFrame& f) { return peers.count(f.sender) != 0; });
}

static void print_deny_counts(const char* what, const deny::List& l) {
    fprintf(stderr, "[deny] %s: %zu servers, %zu identities, %zu networks\n", what, l.servers.size(),
            l.identities.size(), l.networks.size());
}

static void deny_take(RelayState& state, const deny::Loaded& l) {
    deny::take(state.deny, l, [&state](const deny::Diff& d) { apply_denials(state, d); });
}

// Once, before the relay listens and after the restart snapshot is back: the file, or
// when it is missing or unreadable the list the previous process held (review D8, D9).
void deny_start(RelayState& state, const std::string& path) {
    deny::State& st = state.deny;
    deny::Loaded l = deny::load(path);
    if (l.read != deny::Read::Ok) {
        const char* why = l.read == deny::Read::Missing ? "missing" : "unreadable";
        if (st.carried) {
            fprintf(stderr, "[deny] WARNING %s is %s at start: keeping the list the previous process held\n",
                    path.c_str(), why);
            l.list = *st.carried;
        } else {
            fprintf(stderr, "[deny] WARNING %s is %s at start and no previous list came over: nothing is refused\n",
                    path.c_str(), why);
        }
        if (l.read == deny::Read::Bad) fprintf(stderr, "[deny] %s\n", l.error.c_str());
        // Judged as it stands (its stamp is kept): an unchanged file is not read again.
        l.read = deny::Read::Ok;
    }
    for (const auto& [master, devices] : st.carried_learned) {
        if (!l.list.identities.count(master)) continue;
        for (const auto& dev : devices) st.learned.learn(master, {dev});
    }
    st.carried.reset();
    st.carried_learned.clear();
    try {
        deny_take(state, l);
    } catch (const std::exception&) {
        fprintf(stderr, "[deny] applying the list at start stopped short; the next tick tries again\n");
    }
    print_deny_counts("loaded", st.list);
}

// Every two seconds (main.cpp): what learned devices left in other people's buffers,
// then the file if it changed. A file missing or unreadable keeps the list in force.
void deny_tick(RelayState& state, const std::string& path) {
    try {
        deny_settle(state);
        deny_scan(state);
        if (!deny::due(state.deny, file_stamp(path))) {
            if (state.deny.applied != state.deny.list) deny_take(state, deny::Loaded{deny::Read::Bad, {}, {}, state.deny.judged});
            return;
        }
        const deny::Loaded l = deny::load(path);
        if (l.read != deny::Read::Ok) {
            fprintf(stderr, "[deny] %s is %s, keeping the previous list (%zu servers, %zu identities, %zu networks)\n",
                    path.c_str(), l.read == deny::Read::Missing ? "missing" : "unreadable",
                    state.deny.list.servers.size(), state.deny.list.identities.size(),
                    state.deny.list.networks.size());
        }
        deny_take(state, l);
        if (l.read == deny::Read::Ok) print_deny_counts("loaded", state.deny.list);
    } catch (const std::exception&) {
        fprintf(stderr, "[deny] applying the list stopped short; the next tick tries again\n");
    }
}

#ifdef HOLLOW_RELAY_TEST_LOOPBACK
std::string presence_test_report(const std::string& peer) {
    if (!g_state) return "{}";
    const RelayState& state = *g_state;
    auto it = state.presence_subjects.find(peer);
    return json{{"subjects", state.presence_subjects.size()},
                {"rooms_naming_peer", it == state.presence_subjects.end() ? 0 : it->second.size()},
                {"pending", state.presence_pending.size()}}
        .dump();
}

// What the relay still holds of `peer` and `room` (test builds only): the live tests read
// each layer of a refusal through it.
std::string deny_test_report(const std::string& peer, const std::string& room, const std::string& net) {
    if (!g_state) return "{}";
    RelayState& state = *g_state;
    const std::string want = deny::lower(room);
    size_t queued_for = 0, queued_in_room = 0, sent_by = 0, rings = 0;
    if (auto q = state.offline_buffer.find(peer); q != state.offline_buffer.end()) queued_for = q->second.size();
    for (const auto& [target, q] : state.offline_buffer) {
        for (const auto& m : q) {
            if (!want.empty() && deny::lower(m.room) == want) queued_in_room++;
            if (m.sender == peer) sent_by++;
        }
    }
    for (const auto& [key, tb] : state.topic_buffers) {
        if (!want.empty() && deny::lower(std::string_view(key).substr(0, key.find('\0'))) == want) rings++;
        for (const auto& f : tb.frames) sent_by += f.sender == peer;
    }
    return json{{"queued_for", queued_for},
                {"queued_in_room", queued_in_room},
                {"sent_by", sent_by},
                {"rings", rings},
                {"room", !want.empty() && state.ws_rooms.count(room) != 0},
                {"token", state.push_tokens.count(peer) != 0},
                {"prefs", state.push_prefs.count(peer) != 0},
                {"session", state.sessions.count(peer) != 0},
                {"learned", state.deny.learned.has(peer)},
                {"lock", state.join_locks.get(join_lock::record_key(room, "")) != nullptr},
                {"server_denied", state.deny.server_denied(room)},
                {"peer_denied", state.deny.peer_denied(peer)},
                {"network_denied", state.deny.network_denied(net)},
                {"woken", state.dm_pace.woken(peer)},
                {"dm_waits", state.dm_pace.waiting(peer)},
                {"push_servers", state.channel_pace.servers(peer)},
                {"listed", json::array({state.deny.list.servers.size(), state.deny.list.identities.size(),
                                        state.deny.list.networks.size()})}}
        .dump();
}
#endif

// The relay's count of what the device sent, which lets the device drop what it kept.
static void send_ack(SSLWebSocket* ws, session::Session& s) {
    // The relay's own bookkeeping: never charged to the device (N3).
    breaker::Uncharged uncharged;
    write_raw(ws, json{{"type", "ack"}, {"h", s.in_h}}.dump(), uWS::OpCode::TEXT);
    s.unacked_in = 0;
}

// A stream frame arrived from the device. Counted on arrival, before any handler or
// gate decides on it: a frame a gate refuses was still handled.
static void count_in(RelayState& state, SSLWebSocket* ws, session::Session& s) {
    if (s.count_in(std::chrono::steady_clock::now())) state.acks_due.emplace_back(s.ack_due, s.peer_id);
    if (s.unacked_in >= session::ACK_EVERY_FRAMES) send_ack(ws, s);
}

static bool json_h(const json& j, uint64_t& h) {
    auto it = j.find("h");
    if (it == j.end() || !it->is_number_unsigned()) return false;
    h = it->get<uint64_t>();
    return true;
}

// One fresh `members` for each room whose presence was withheld while inactive. Never one
// per room held: a frame costing the relay a pass over thousands of rooms is a stall any
// client could ask for at will.
static void send_withheld_members(RelayState& state, SSLWebSocket* ws, PerSocketData* data,
                                  const session::Session& s) {
    // Paid with the pass `active` asks for (one W per room).
    breaker::Uncharged uncharged;
    for (const auto& room : data->presence_withheld) {
        auto held = s.rooms.find(room);
        auto rit = state.ws_rooms.find(room);
        if (held == s.rooms.end() || rit == state.ws_rooms.end()) continue;
        send_members(ws, room, rit->second, s.peer_id, members_of(state, room, rit->second, s.peer_id, held->second).dump(),
                     /*flush=*/false, /*withholdable=*/false);
    }
    data->presence_withheld.clear();
}

static bool handle_session_control(SSLWebSocket* ws, PerSocketData* data, const json& j, const std::string& type,
                                   RelayState& state) {
    if (type != "hb" && type != "ack" && type != "inactive" && type != "active" && type != "end") return false;
    session::Session* s = live_session(state, data);
    uint64_t h = 0;
    if (type == "hb") {
        // An `h` out of range acks nothing.
        if (s && json_h(j, h)) session_bounds::ring_ack(state, *s, h);
        // `now` lets the client notice its clock moving while the socket lives.
        breaker::Uncharged uncharged;
        write_raw(ws, json{{"type", "hb_ack"}, {"h", s ? s->in_h : 0}, {"now", now_unix_secs()}}.dump(),
                  uWS::OpCode::TEXT);
        if (s) s->unacked_in = 0;
        return true;
    }
    if (type == "ack") {
        if (s && json_h(j, h)) session_bounds::ring_ack(state, *s, h);
        return true;
    }
    if (type == "inactive") {
        if (s) {
            s->inactive = true;
            settle_presence(state, ws, data);
        }
        return true;
    }
    if (type == "active") {
        if (s) {
            s->inactive = false;
            send_withheld_members(state, ws, data, *s);
            settle_presence(state, ws, data);
        }
        return true;
    }
    if (type == "end") {
        if (s) {
            end_session(state, data->peer_id);
            ws->end(1000, "end");
        }
        return true;
    }
    return false;
}

// Acks that fell due, presence passes whose pace is up, and graces that ran out. Each queue
// gives its earliest deadline first, so a tick with nothing due reads three fronts.
static void sweep_sessions(RelayState& state) {
    const auto now = std::chrono::steady_clock::now();
    // A socket that dropped a write: closed abnormally (not 1008), so its session enters
    // grace and the client resumes from the frames it counted.
    std::vector<std::string> dropped;
    dropped.swap(state.dropped_writes);
    for (const auto& peer : dropped) {
        auto it = state.peer_sockets.find(peer);
        if (it != state.peer_sockets.end() && it->second->getUserData()->write_dead) close_once(it->second, 0, {});
    }
    // The send-buffer budget, once a second: charge every inbound frame spanning reads
    // (and release a finished one's kept capacity), then close the sockets a write was
    // refused on or doomed, the ones not REALLY draining or receiving for STALL_MS, and the
    // heaviest share's while the budget (or, under pressure, a share) is over its line.
    // Each close frees what the socket held; a session resumes from its ring.
    const int64_t budget_now = steady_ms();
    for (SSLWebSocket* ws : state.open_sockets) {
        std::string& in = inbound_buffer(ws);
        if (in.empty() && in.capacity() > send_budget::ENDED_KEEP_BYTES) std::string().swap(in);
        const PerSocketData* d = ws->getUserData();
        state.send_ledger.in(ws, in.empty() ? 0 : in.capacity(), in.size(), d->inbound_messages, budget_now,
                             d->budget_share);
    }
    for (SSLWebSocket* ws : state.send_ledger.doomed()) close_once(ws, 0, {});
    for (SSLWebSocket* ws : state.send_ledger.stalled(budget_now, g_stall_ms)) {
        if (close_once(ws, 0, {})) state.diag.budget_closed++;
    }
    for (SSLWebSocket* ws : state.send_ledger.over_budget()) {
        if (close_once(ws, 0, {})) state.diag.budget_closed++;
    }
    session_bounds::sweep_rate_windows(state, now);
    while (!state.presence_due.empty() && state.presence_due.top().first <= now) {
        const std::string peer = state.presence_due.top().second;
        state.presence_due.pop();
        auto it = state.peer_sockets.find(peer);
        if (it == state.peer_sockets.end()) continue;
        // An entry an older socket of the device left behind may come early: the pass keeps
        // the pace itself and queues again.
        PerSocketData* d = it->second->getUserData();
        if (!d->presence_pass_queued) continue;
        d->presence_pass_queued = false;
#ifdef HOLLOW_RELAY_MEASURE
        measure::Scope measure_scope(d->meter.get());
#endif
        settle_presence(state, it->second, d);
    }
    while (!state.acks_due.empty() && state.acks_due.front().first <= now) {
        const auto due = state.acks_due.front().first;
        const std::string peer = std::move(state.acks_due.front().second);
        state.acks_due.pop_front();
        auto it = state.sessions.find(peer);
        if (it == state.sessions.end()) continue;
        session::Session& s = it->second;
        if (s.state != session::State::Live || s.unacked_in == 0 || s.ack_due != due) continue;
        if (SSLWebSocket* ws = socket_of(state, s)) send_ack(ws, s);
    }
    while (!state.grace_ends.empty() && state.grace_ends.front().first <= now) {
        const auto due = state.grace_ends.front().first;
        const std::string peer = std::move(state.grace_ends.front().second);
        state.grace_ends.pop_front();
        auto it = state.sessions.find(peer);
        if (it != state.sessions.end() && it->second.state == session::State::Grace && it->second.grace_until == due) {
            end_session(state, peer);
        }
    }
    while (!state.long_grace_ends.empty() && state.long_grace_ends.begin()->first <= now) {
        const auto due = state.long_grace_ends.begin()->first;
        const std::string peer = state.long_grace_ends.begin()->second;
        state.long_grace_ends.erase(state.long_grace_ends.begin());
        auto it = state.sessions.find(peer);
        if (it != state.sessions.end() && it->second.state == session::State::Grace && it->second.grace_until == due) {
            end_session(state, peer);
        }
    }
    // The breaker's tables forget what is over, every ten seconds.
    if (now - state.breaker_swept >= std::chrono::seconds(10)) {
        state.breaker_swept = now;
        const int64_t ms = steady_ms();
        state.cooldowns.sweep(ms, limits());
        state.start_pools.sweep(ms, limits());
        state.clean_seen.sweep(ms, limits());
        state.strangers.sweep(ms);
    }
}

// Sessions a snapshot brought back (relay-bounds' restore runs before this): every one
// in grace, its timer restarting now, its rooms held again, no door standing.
static void adopt_restored_sessions(RelayState& state) {
    const auto until = std::chrono::steady_clock::now() + std::chrono::seconds(g_grace_secs);
    for (auto& [peer, s] : state.sessions) {
        s.peer_id = peer;
        s.state = session::State::Grace;
        s.restored = true;
        // A restart is not the client's doing: every restored session starts in full.
        s.acct.begin(breaker::Kind::Full, limits().w_full.start, steady_ms(), limits());
        s.unacked_in = 0;
        s.grace_until = until;
        state.grace_ends.emplace_back(until, peer);
        for (const auto& [room, owner] : s.rooms) {
            WsRoom& r = state.ws_rooms[room];
            r.held.insert(peer);
            if (owner) r.owners.insert(peer);
        }
    }
}

static std::string json_type(const json& j) {
    if (!j.is_object()) return std::string();
    auto t = j.find("type");
    return t != j.end() && t->is_string() ? t->get<std::string>() : std::string();
}

// Every session tick: acks that fell due, graces that ran out. Created once; a
// fallthrough timer, so it never keeps the loop alive past a SIGTERM's app.close(),
// and never closed (closing one would take a poll count it never added).
static struct us_timer_t* g_session_timer = nullptr;
// The presence logs' windows end on this tick (presence_batch.h WINDOW_MS).
static struct us_timer_t* g_presence_timer = nullptr;
static constexpr int PRESENCE_TICK_MS = 25;
static constexpr int SESSION_TICK_MS = 250;
static constexpr unsigned int MAX_BACKPRESSURE = 64 * 1024 * 1024;

static unsigned int max_backpressure([[maybe_unused]] const Config& config) {
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
    if (config.test_max_backpressure) return config.test_max_backpressure;
#endif
    return MAX_BACKPRESSURE;
}

#ifdef HOLLOW_RELAY_MEASURE
// What a client frame asks for, charged to its socket's meter (measure.h).
static void measure_text(PerSocketData* d, const json& j, const std::string& type) {
    measure::Meter* m = d->meter.get();
    if (!m) return;
    auto text = [&](const char* field) -> std::string {
        if (!j.is_object()) return std::string();
        auto it = j.find(field);
        return it != j.end() && it->is_string() ? it->get<std::string>() : std::string();
    };
    if (type == "join") {
        m->add(measure::JOINS, 1);
        m->room(measure::hash_of(text("room")));
    } else if (type == "leave") {
        m->add(measure::LEAVES, 1);
    } else if (type == "direct") {
        m->add(measure::DIRECTS, 1);
        m->target(measure::hash_of(text("target")));
    } else if (type == "msg") {
        m->add(measure::BCASTS, 1);
    } else if (type == "hb" || type == "ack" || type == "inactive" || type == "active" || type == "end" ||
               type == "auth" || type == "auth_hello") {
    } else {
        m->add(measure::CTRL, 1);
        if (type == "lock_put") m->add(measure::LOCKPUTS, 1);
    }
}

static void measure_binary(PerSocketData* d, std::string_view raw) {
    measure::Meter* m = d->meter.get();
    if (!m || raw.size() < 2) return;
    std::optional<std::string_view> target;
    switch (static_cast<uint8_t>(raw[0])) {
        case 0x02:
            if (auto f = binary_frame::parse_chunk(raw)) target = f->target;
            break;
        case 0x04:
        case 0x08:
        case 0x0B:
            if (auto f = binary_frame::parse_direct(raw)) target = f->target;
            break;
        case 0x09:
            if (auto f = binary_frame::parse_channel_direct(raw)) target = f->target;
            break;
        case 0x03:
        case 0x07:
        case 0x0A:
            m->add(measure::BCASTS, 1);
            return;
        default:
            m->add(measure::CTRL, 1);
            return;
    }
    m->add(measure::DIRECTS, 1);
    if (target) m->target(measure::hash_of(*target));
}

// Records a closing socket after the close's own work was charged to it.
struct MeasureClose {
    PerSocketData* d;
    ~MeasureClose() noexcept {
        if (!d->meter) return;
        d->meter->fetch = d->is_fetch;
        d->meter->guest = d->is_guest;
        d->meter->session = !d->sid.empty();
        d->meter->authed = d->authenticated;
        try {
            measure::bury(std::move(d->meter));
        } catch (...) {
        }
    }
};

std::string measure_report() {
    return measure::report([](auto&& emit) {
        if (!g_state) return;
        for (auto& [peer, ws] : g_state->peer_sockets) emit(ws->getUserData()->meter.get());
    });
}
#endif

// --- The circuit breaker's judgement of one inbound frame (breaker.h, design section 3) ---

// Who pays for `data`'s frames: its session's device, else the socket; nobody for the
// configured forwarder.
static breaker::Account* breaker_payer(RelayState& state, PerSocketData* data) {
    if (!g_forwarder_peer_id.empty() && data->peer_id == g_forwarder_peer_id) return nullptr;
    if (session::Session* s = live_session(state, data)) return s->acct.ready ? &s->acct : nullptr;
    if (!data->acct.ready && !data->is_fetch && !data->is_guest) {
        // A full socket whose session ended under it goes on at the low tier.
        begin_payer(state, data->acct, data->peer_id, breaker::Kind::Full, limits().w_low);
    }
    return data->acct.ready ? &data->acct : nullptr;
}

// The deliveries one room broadcast makes, walked once with the delivery loops' own
// predicate (Cast::writes) for both judges: whoever shares the room with the sender (the
// members part), for a public frame the sockets outside its audience too, and the copies
// the send budget counts (at most so many per block and share, as fanout_bytes does).
struct CastWalk {
    breaker::Tally members;
    breaker::Tally outside;
    size_t live = 0;
    uint64_t budget_copies = 0;
    bool hidden = false;
    std::optional<door_room::ReachPicks> picks;
};

static CastWalk walk_cast(RelayState& state, const PerSocketData* data, const WsRoom& r, const std::string& room,
                          bool to_all, const std::string* topic, std::string_view frame) {
    CastWalk w;
    const Audience aud = audience(state, r, room);
    Cast cast = cast_of(aud, r, data->peer_id, room, to_all, topic, frame);
    send_budget::Recipients counted(state.send_ledger.limits);
    for (const auto& [pid, sock] : r.peers) {
        const PerSocketData* d = sock->getUserData();
        if (!cast.writes(pid, d)) continue;
        const bool shares = aud.shares(pid, data->peer_id);
        // A guest is no member device the poster can count (presence never lists one), so
        // the room's allowance pays for it, in an unlocked room too (MED 5).
        (shares && !d->is_guest ? w.members : w.outside).add(d->group);
        w.live++;
        if (counted.take(recipient_block(d), d->budget_share)) w.budget_copies++;
    }
    for (const auto& pid : r.held) {
        if (!cast.reaches_held(pid)) continue;
        const bool shares = aud.shares(pid, data->peer_id);
        const session::Session* s = grace_session(state, pid);
        if (!s || (topic && !subscribed(s->subscriptions, room, *topic))) continue;
        (shares ? w.members : w.outside).add(s->group);
    }
    w.hidden = cast.hidden;
    w.picks = std::move(cast.picks);
    return w;
}

// A broadcast's exact charge: the frame and its members part, the outside part from the
// room's allowance (each group capped there too); what the allowance cannot cover is free.
static void plan_cast(RelayState& state, const PerSocketData* data, const std::string& room, bool to_all,
                      const std::string* topic, std::string_view frame, size_t frame_bytes, breaker::Plan& plan,
                      CastSeen* seen) {
    plan.exact = true;
    plan.w = 1;
    if (seen) {
        *seen = CastSeen{true, room, to_all, topic != nullptr, topic ? *topic : std::string()};
    }
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end() || !rit->second.peers.count(data->peer_id)) return;
    CastWalk w = walk_cast(state, data, rit->second, room, to_all, topic, frame);
    if (seen) {
        seen->walked = true;
        seen->budget_copies = w.budget_copies;
        seen->picks = std::move(w.picks);
    }
    plan.recipients = w.live;
    plan.frame_bytes = frame_bytes;
    plan.w = 1 + w.members.cost();
    // A hidden sender reaches a few, but the relay walks the whole room to find them.
    if (w.hidden) {
        const int64_t walked = static_cast<int64_t>(rit->second.peers.size());
        plan.w += (walked + breaker::IDS_PER_W - 1) / breaker::IDS_PER_W;
    }
    plan.outside = w.outside.cost();
    if (plan.outside > 0) plan.room = room;
}

// Whether a deposit to `target` reaches a stranger: nobody holding a socket or a session
// for it, or one sharing no room with the sender.
static bool is_stranger(RelayState& state, const std::string& sender, const std::string& target) {
    const std::unordered_set<std::string>* theirs = nullptr;
    auto pit = state.peer_rooms.find(target);
    std::unordered_set<std::string> held;
    if (state.peer_sockets.count(target) && pit != state.peer_rooms.end()) {
        theirs = &pit->second;
    } else if (const session::Session* s = grace_session(state, target)) {
        for (const auto& [room, owner] : s->rooms) held.insert(room);
        theirs = &held;
    }
    if (!theirs) return true;
    auto mine = state.peer_rooms.find(sender);
    if (mine == state.peer_rooms.end()) return true;
    const auto& small = mine->second.size() < theirs->size() ? mine->second : *theirs;
    const auto& large = mine->second.size() < theirs->size() ? *theirs : mine->second;
    for (const auto& room : small) {
        if (large.count(room)) return false;
    }
    return true;
}

// A direct the relay deposits rather than delivers, counted when its target is a stranger.
// A push fetch in the target's place changes nothing for the sender, who cannot see it.
static void plan_deposit(RelayState& state, const PerSocketData* data, const std::string& room,
                         const std::string& target, bool empty_room_deposits, breaker::Plan& plan) {
    if (!is_peer_id_shape(target)) return;
    auto rit = state.ws_rooms.find(room);
    bool deposits;
    if (rit == state.ws_rooms.end()) {
        deposits = empty_room_deposits && !state.peer_sockets.count(target);
    } else {
        deposits = rit->second.peers.count(data->peer_id) &&
                   (!rit->second.peers.count(target) || fetch_slot(rit->second, target)) &&
                   !rit->second.held.count(target);
    }
    if (deposits && is_stranger(state, data->peer_id, target)) plan.stranger = breaker_hash(state, 't', target);
}

// Keys named "sig" in a shown roster, a few levels deep.
static int64_t sig_count(const json& j, int depth = 0) {
    if (depth > 6) return 0;
    int64_t n = 0;
    if (j.is_object()) {
        for (auto it = j.begin(); it != j.end(); ++it) {
            if (it.key() == "sig") n++;
            n += sig_count(it.value(), depth + 1);
        }
    } else if (j.is_array()) {
        for (const auto& e : j) n += sig_count(e, depth + 1);
    }
    return n;
}

// The visible deliveries a join or leave of `peer` would announce.
static breaker::Tally walk_announce(RelayState& state, const std::string& room, const std::string& peer) {
    breaker::Tally t;
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end()) return t;
    const Audience aud = audience(state, rit->second, room);
    for (const auto& [pid, sock] : rit->second.peers) {
        const PerSocketData* d = sock->getUserData();
        if (pid != peer && !d->is_guest && !d->is_fetch && aud.shares(pid, peer)) t.add(d->group);
    }
    return t;
}

static breaker::Plan plan_text(RelayState& state, const PerSocketData* data, const json& j, const std::string& type,
                               size_t frame_bytes, CastSeen* seen) {
    breaker::Plan plan;
    if (type == "hb" || type == "ack" || type == "inactive" || type == "active" || type == "end") {
        plan.control = true;
        plan.w = 1;
        return plan;
    }
    if (!j.is_object()) return plan;
    if (type == "msg") {
        const auto f = msg_plan::fields(j);
        plan_cast(state, data, json_text(j, "room"), false, nullptr, f ? f->data : std::string_view(), frame_bytes,
                  plan, seen);
    } else if (type == "join") {
        const std::string room = json_text(j, "room");
        breaker::Tally t = walk_announce(state, room, data->peer_id);
        const int64_t listed = static_cast<int64_t>(t.deliveries()) + 1;
        plan.join = true;
        plan.w = 2 + (json_text(j, "door_proof").empty() ? 0 : breaker::DH_W) +
                 (listed + breaker::IDS_PER_W - 1) / breaker::IDS_PER_W + t.cost();
        auto roster = j.find("inbox_roster");
        if (roster != j.end()) plan.w += breaker::SIG_W * 2 * sig_count(*roster);
    } else if (type == "leave") {
        // Only a member's leave is announced: a non-member's costs no walk of the room.
        const std::string room = json_text(j, "room");
        auto rit = state.ws_rooms.find(room);
        const bool member = rit != state.ws_rooms.end() && rit->second.peers.count(data->peer_id);
        plan.w = breaker::leave_w(member, member ? walk_announce(state, room, data->peer_id).cost() : 0);
    } else if (type == "direct") {
        plan.w = 3;
        plan_deposit(state, data, json_text(j, "room"), json_text(j, "target"), false, plan);
    } else if (type == "topic_catchup") {
        plan.w = 2 + static_cast<int64_t>(MAX_TOPIC_BUFFER_MSGS);
    } else if (type == "lock_put") {
        auto links = j.find("links");
        const int64_t n = links != j.end() && links->is_array() ? static_cast<int64_t>(links->size()) : 0;
        auto rit = state.ws_rooms.find(json_text(j, "server"));
        const door_room::Doors* doors = rit == state.ws_rooms.end() ? nullptr : &rit->second.doors;
        plan.w = breaker::lock_put_w(n, doors ? doors->proofs.size() : 0, doors ? doors->pending.size() : 0);
        // The held chain's checks the rules make past the links' own (crypto.cpp charges
        // each as it runs; the plan judges them before).
        const json* first = n > 0 && (*links)[0].is_object() ? &(*links)[0] : nullptr;
        const auto held_it = first ? state.join_locks.records.find(join_lock::record_key(json_text(j, "server"), json_text(j, "owner")))
                                   : state.join_locks.records.end();
        if (held_it != state.join_locks.records.end() && !held_it->second.empty()) {
            const std::vector<LockLink>& held = held_it->second;
            auto num = first->find("n");
            const bool tip_next = num != first->end() && num->is_number_unsigned() && num->get<uint64_t>() == held.back().n + 1;
            plan.w += breaker::lock_put_held_w(first->contains("owner"), json_text(*first, "sig") == held.front().sig, tip_next,
                                               static_cast<int64_t>(held.size()));
        }
    } else if (type == "lock_get") {
        auto locks = j.find("locks");
        const size_t n = locks != j.end() && locks->is_array() ? std::min<size_t>(locks->size(), 256) : 0;
        plan.w = 1 + 2 * static_cast<int64_t>(n);
    } else if (type == "check_peers") {
        plan.w = 2 + breaker::CHECK_PEERS_SCAN_W;
    } else if (type == "discover_peers") {
        auto rit = state.ws_rooms.find(json_text(j, "room"));
        const int64_t n = rit == state.ws_rooms.end() ? 0 : static_cast<int64_t>(rit->second.peers.size());
        plan.w = 2 + (n + breaker::IDS_PER_W - 1) / breaker::IDS_PER_W;
    } else if (type == "roster_check") {
        plan.w = 2 + breaker::ROSTER_CHECK_W;
    } else if (type == "kill_deposit") {
        auto targets = j.find("targets");
        const int64_t n = targets != j.end() && targets->is_array() ? static_cast<int64_t>(targets->size()) : 0;
        plan.w = 2 + breaker::SIG_W * 66 + std::min<int64_t>(n, static_cast<int64_t>(KillList::MAX_TARGETS_PER_DEPOSIT));
    } else if (type == "mute_siblings") {
        auto servers = j.find("servers");
        const int64_t n = servers != j.end() && servers->is_array()
                              ? std::min<int64_t>(static_cast<int64_t>(servers->size()), sib::MAX_SERVERS)
                              : 0;
        const auto* held = state.roster_book.get(json_text(j, "master"));
        plan.w = breaker::mute_siblings_w(held ? roster_sigs(held->roster) : 0, n);
    }
    return plan;
}

static breaker::Plan plan_binary(RelayState& state, const PerSocketData* data, std::string_view raw, CastSeen* seen) {
    breaker::Plan plan;
    plan.w = 1;
    if (raw.size() < 2) return plan;
    switch (static_cast<uint8_t>(raw[0])) {
        case 0x03:
        case 0x0A:
            if (auto f = binary_frame::parse_broadcast(raw)) {
                plan_cast(state, data, std::string(f->room), raw[0] == 0x0A, nullptr, f->payload,
                          f->payload.size() + f->room.size() + data->peer_id.size() + 3, plan, seen);
            }
            break;
        case 0x07:
            if (auto f = binary_frame::parse_topic(raw)) {
                const std::string topic(f->topic);
                plan_cast(state, data, std::string(f->room), false, &topic, f->payload,
                          f->payload.size() + f->room.size() + f->topic.size() + data->peer_id.size() + 4, plan,
                          seen);
            }
            break;
        case 0x02:
            plan.w = 3;
            break;
        case 0x04:
        case 0x08:
        case 0x0B:
            plan.w = 3;
            if (auto f = binary_frame::parse_direct(raw)) {
                plan_deposit(state, data, std::string(f->room), std::string(f->target), true, plan);
            }
            break;
        case 0x09:
            // The copy, its deposit and its push, whoever the target: one W in all.
            plan.exact = true;
            if (auto f = binary_frame::parse_channel_direct(raw)) {
                plan_deposit(state, data, std::string(f->room), std::string(f->target), false, plan);
            }
            break;
        default:
            break;
    }
    return plan;
}

// --- The send budget's judgement of one inbound broadcast (send_budget.h) ---

// The bytes a broadcast from `data` holds at once in send buffers: from the breaker's walk
// when it made one of this broadcast, else walked here.
static uint64_t cast_budget_bytes(RelayState& state, const PerSocketData* data, const std::string& room, bool to_all,
                                  std::string_view frame, const std::string* topic, uint64_t per_copy,
                                  CastSeen& seen) {
    if (seen.matches(room, to_all, topic)) {
        return seen.walked ? send_budget::held_bytes(seen.budget_copies, per_copy) : 0;
    }
    seen = CastSeen{true, room, to_all, topic != nullptr, topic ? *topic : std::string()};
    auto rit = state.ws_rooms.find(room);
    if (rit == state.ws_rooms.end() || !rit->second.peers.count(data->peer_id)) return 0;
    // Audience keeps a view of the name: hand it the map's key, never a temporary.
    const Audience aud = audience(state, rit->second, rit->first);
    Cast cast = cast_of(aud, rit->second, data->peer_id, rit->first, to_all, topic, frame);
    const uint64_t bytes = fanout_bytes(cast, rit->second, per_copy, state);
    seen.picks = std::move(cast.picks);
    return bytes;
}

// Judges a fan-out of `predicted` bytes from `ws`: over the budget, the heaviest share's
// least progressed sockets other than the sender are closed until it fits (none of them
// is in a loop here), else the sender trips.
static send_budget::Admit admit_fanout(SSLWebSocket* ws, uint64_t predicted, RelayState& state) {
    if (predicted == 0) return send_budget::Admit::Pass;
    return state.send_ledger.admit(predicted, ws, ws->getUserData()->budget_share, [&](SSLWebSocket* const& v) {
        if (close_once(v, 0, {})) state.diag.fanout_evicted++;
    });
}

// How the send budget judges a binary broadcast (0x03/0x0A broadcast, 0x07 topic). Parses
// only to size the fan-out; the handler parses again to deliver. Pass for any other frame
// and a malformed one (the handler drops it and it still counts).
static send_budget::Admit binary_fanout_plan(SSLWebSocket* ws, std::string_view raw, RelayState& state,
                                             CastSeen& seen) {
    if (raw.size() < 2) return send_budget::Admit::Pass;
    const uint8_t opcode = static_cast<uint8_t>(raw[0]);
    const PerSocketData* data = ws->getUserData();
    if (opcode == 0x07) {
        const auto f = binary_frame::parse_topic(raw);
        if (!f) return send_budget::Admit::Pass;
        const std::string room(f->room), topic(f->topic);
        const uint64_t per = binary_frame::out_frame_size({room, topic, data->peer_id}, f->payload);
        return admit_fanout(ws, cast_budget_bytes(state, data, room, false, f->payload, &topic, per, seen), state);
    }
    if (opcode != 0x03 && opcode != 0x0A) return send_budget::Admit::Pass;
    const auto f = binary_frame::parse_broadcast(raw);
    if (!f) return send_budget::Admit::Pass;
    const std::string room(f->room);
    const uint64_t per = binary_frame::out_frame_size({room, data->peer_id}, f->payload);
    return admit_fanout(
        ws, cast_budget_bytes(state, data, room, /*to_all=*/opcode == 0x0A, f->payload, nullptr, per, seen), state);
}

// How the send budget judges the text "msg" broadcast. Never throws (it runs outside the
// handler's try): a field of the wrong type passes here and is refused by the handler.
static send_budget::Admit text_msg_fanout_plan(SSLWebSocket* ws, const json& j, RelayState& state,
                                               CastSeen& seen) {
    const auto f = msg_plan::fields(j);
    if (!f) return send_budget::Admit::Pass;
    const PerSocketData* data = ws->getUserData();
    const uint64_t per = msg_plan::out_size(*f->room, data->peer_id, f->data);
    return admit_fanout(ws, cast_budget_bytes(state, data, *f->room, false, f->data, nullptr, per, seen), state);
}

// Acts on the send budget's verdict; true when the frame stops here. A Trip closes the
// sender UNCOUNTED, so its resume re-sends the frame once buffers drain; a Refuse is
// COUNTED first, as it can never be held, so the client drops it instead of reconnecting
// forever (N7). Either closes 1013 after a plain reconnect hint (never 1008, which ends
// the session): no breaker trip, so no pause, no ladder step and no breaker count. The
// hint's small wait keeps a client that re-sends an absurd frame from spinning while the
// stall sweep frees room.
static bool budget_stops(RelayState& state, SSLWebSocket* ws, session::Session* s, send_budget::Admit verdict) {
    if (verdict == send_budget::Admit::Pass) return false;
    if (verdict == send_budget::Admit::Refuse) {
        if (s) count_in(state, ws, *s);
        state.diag.fanout_refused++;
    } else {
        state.diag.fanout_tripped++;
    }
    close_once(ws, 1013, "send budget", drain::hint(session::DRAIN_MIN_MS));
    return true;
}

// The socket whose frame is being handled, and whether its own handler closed it: past a
// close its user data is gone and nothing may touch it.
struct FrameGuard {
    SSLWebSocket* ws = nullptr;
    bool closed = false;
};
static FrameGuard* g_frame = nullptr;

// Whether a guest's broadcast, binary or the JSON `msg` twin, is past this minute's
// GUEST_BINARY_PER_MIN; both forms share one count. Counts one it lets through.
static bool guest_broadcast_refused(PerSocketData* data) {
    auto now = std::chrono::steady_clock::now();
    if ((now - data->minute_window_start) > std::chrono::seconds(60)) {
        data->binary_frames_this_minute = 0;
        data->minute_window_start = now;
    }
    if (data->binary_frames_this_minute >= GUEST_BINARY_PER_MIN) return true;
    data->binary_frames_this_minute++;
    data->last_binary_activity = now;
    return false;
}

// Whether a guest's binary frame is refused: no directs and no topic frames (the web viewer
// only reads, and 0x07 feeds the catch-up rings), and broadcasts within the minute's count.
static bool guest_refuses(PerSocketData* data, std::string_view message) {
    if (message.size() < 2) return false;
    const uint8_t opcode = static_cast<uint8_t>(message[0]);
    if (opcode == 0x04 || opcode == 0x07 || opcode == 0x08 || opcode == 0x09 || opcode == 0x0B) return true;
    if (opcode != 0x03 && opcode != 0x0A) return false;
    return guest_broadcast_refused(data);
}

// Judges a frame before it is counted. True when the breaker tripped (enforced mode): the
// socket is closing 1013 after a reconnect hint, and the frame is neither counted nor
// handled, so the client's resume resends it. In shadow mode it books the trip exactly as
// enforcement would, counts it once per would-be pause, and lets the frame through.
static bool breaker_trips(RelayState& state, SSLWebSocket* ws, PerSocketData* data, breaker::Account& a,
                          const breaker::Plan& plan) {
    const int64_t now = steady_ms();
    const breaker::Limits& l = limits();
    const breaker::Verdict v = breaker::judge(a, plan, now, l, state.strangers, stranger_key(state, data->peer_id, a.kind));
    if (v == breaker::Verdict::Pass) return false;
    if (!breaker::enforced() && now < a.shadow_until_ms) return false;
    const breaker::Pause pause = breaker::pause_for(a, plan, v, state.cooldowns, breaker_hash(state, 'd', data->peer_id),
                                                    socket_share(state, data), now, l);
    breaker::g_stats.count_trip(a.kind, v, pause.ladder);
    a.tripped = true;
    if (!breaker::enforced()) {
        a.shadow_until_ms = now + pause.wait_ms;
        return false;
    }
    if (session::Session* s = live_session(state, data)) {
        s->breaker_until_ms = a.kind == breaker::Kind::Full ? now + pause.wait_ms : 0;
        s->breaker_free = true;
    }
    close_once(ws, 1013, "breaker", json{{"type", "reconnect"}, {"after_ms", pause.wait_ms}, {"breaker", true}}.dump());
    return true;
}

// Charges what a handled frame cost: the plan where it was exact, else the frame and the
// work its handler did. A public frame's outside part is the room's allowance's.
static void breaker_charge(RelayState& state, PerSocketData* data, const breaker::Plan& plan, int64_t worked) {
    breaker::Account* a = breaker_payer(state, data);
    if (!a) return;
    const int64_t now = steady_ms();
    breaker::charge(*a, plan.exact ? plan.w : 1 + worked, plan, now, limits(), state.strangers,
                    stranger_key(state, data->peer_id, a->kind), socket_share(state, data));
    if (plan.outside > 0) {
        auto rit = state.ws_rooms.find(plan.room);
        if (rit != state.ws_rooms.end()) rit->second.allowance.cover(plan.outside, now, limits());
    }
}

#ifdef HOLLOW_RELAY_TEST_LOOPBACK
// The W the breaker judged each peer's last frame at, for the live tests' plan-level checks.
static std::unordered_map<std::string, int64_t> g_test_plan_w;

// How many frames of each peer's were judged as deposits to a stranger.
static std::unordered_map<std::string, int64_t> g_test_strangers;
static void note_test_plan(const PerSocketData* data, const breaker::Plan& plan) {
    if (g_test_plan_w.size() > 4096) {
        g_test_plan_w.clear();
        g_test_strangers.clear();
    }
    g_test_plan_w[data->peer_id] = plan.w;
    if (plan.stranger) g_test_strangers[data->peer_id]++;
}

// The live tests read one payer's buckets (test builds only).
std::string breaker_test_report(const std::string& peer) {
    if (!g_state) return "{}";
    RelayState& state = *g_state;
    const breaker::Account* a = nullptr;
    auto sit = state.sessions.find(peer);
    if (sit != state.sessions.end()) a = &sit->second.acct;
    auto pit = state.peer_sockets.find(peer);
    if ((!a || !a->ready) && pit != state.peer_sockets.end()) a = &pit->second->getUserData()->acct;
    json out = {{"ready", a && a->ready}};
    if (a && a->ready) {
        breaker::Account copy = *a;
        copy.refill(steady_ms(), limits());
        out["w"] = copy.w.level();
        out["joins"] = copy.joins.level();
        out["spent"] = copy.spent;
        out["start"] = copy.start_credit;
        out["tripped"] = copy.tripped;
    }
    auto planned = g_test_plan_w.find(peer);
    out["plan_w"] = planned == g_test_plan_w.end() ? int64_t(-1) : planned->second;
    out["strangers"] = g_test_strangers.count(peer) ? g_test_strangers.at(peer) : int64_t(0);
    auto built = g_test_picks_built.find(peer);
    out["picks_built"] = built == g_test_picks_built.end() ? int64_t(0) : built->second;
    out["cooldown_ms"] = state.cooldowns.remaining_ms(breaker_hash(state, 'd', peer), steady_ms(), limits());
    out["session_paused_ms"] =
        sit != state.sessions.end() ? std::max<int64_t>(0, sit->second.breaker_until_ms - steady_ms()) : 0;
    out["long_grace"] = std::any_of(state.long_grace_ends.begin(), state.long_grace_ends.end(),
                                    [&](const auto& e) { return e.second == peer; });
    return out.dump();
}
#endif

// The anonymous trip counts for /server-stats (http_handlers.cpp).
nlohmann::json breaker_stats() {
    return server_stats::breaker_block(breaker::g_stats, breaker::enforced(), g_state ? g_state->cooldowns.size() : 0);
}

// The box's total RAM in bytes, 0 when unknown (/proc/meminfo is Linux-only; the live
// tests on other systems fall back to the floored default).
static uint64_t mem_total_bytes() {
    FILE* f = fopen("/proc/meminfo", "r");
    if (!f) return 0;
    char line[256];
    uint64_t kb = 0;
    while (fgets(line, sizeof(line), f)) {
        if (strncmp(line, "MemTotal:", 9) == 0) {
            kb = strtoull(line + 9, nullptr, 10);
            break;
        }
    }
    fclose(f);
    return kb * 1024;
}

// The send-buffer budget: a quarter of the box by default, an operator override
// (HOLLOW_SEND_BUDGET_BYTES) floored at the honest maximum, or a tiny test budget.
static void init_send_budget(RelayState& state, [[maybe_unused]] const Config& config) {
    state.send_share_key = random_hex(32);
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
    if (config.test_send_budget) {
        state.send_ledger.limits = send_budget::limits_for(config.test_send_budget, /*test=*/true);
        return;
    }
#endif
    const uint64_t mem = mem_total_bytes();
    uint64_t budget = send_budget::default_limit(mem);
    if (const char* e = getenv("HOLLOW_SEND_BUDGET_BYTES")) {
        const uint64_t v = strtoull(e, nullptr, 10);
        if (v) budget = std::max(v, send_budget::floor_for(mem));
    }
    state.send_ledger.limits = send_budget::limits_for(budget);
}

// A socket let in at `.open` joins the pre-login window and the connected budget; whoever
// gives way for it is closed now (1008: a refusal, or 1013 with the reconnect hint for a
// socket carrying a session, which resumes). False when the newcomer itself is refused.
static bool admit_pending(RelayState& state, SSLWebSocket* ws, PerSocketData* data, const std::string& remote) {
    const int64_t now = steady_ms();
    const uint64_t share = socket_share(state, data);
    auto shed = state.conns.open(reinterpret_cast<conn_book::Key>(ws), share);
    if (shed && shed->refused) {
        close_once(ws, 1008, "relay_full");
        return false;
    }
    std::vector<SSLWebSocket*> gone;
    if (shed) gone.push_back(reinterpret_cast<SSLWebSocket*>(shed->key));
    const conn_book::Class shed_class = shed ? shed->cls : conn_book::Class::Pending;
    for (login_window::Key k : state.login_window.open(reinterpret_cast<login_window::Key>(ws), share,
                                                       login_block(remote), now, state.limits.login_per_block,
                                                       state.limits.login_total)) {
        auto* victim = reinterpret_cast<SSLWebSocket*>(k);
        // The connected book's victim may be this one: closed here, its user data is gone.
        gone.erase(std::remove(gone.begin(), gone.end(), victim), gone.end());
        state.conns.close(k);
        close_once(victim, 1008, "login_busy");
    }
    for (SSLWebSocket* victim : gone) {
        state.login_window.leave(reinterpret_cast<login_window::Key>(victim));
        if (shed_class == conn_book::Class::Held) {
            close_once(victim, 1013, "relay_full", drain::hint(session::DRAIN_MIN_MS));
        } else {
            close_once(victim, 1008, "relay_full");
        }
    }
    return true;
}

// The socket logged in: it leaves the pre-login window and counts by whether it carries a session.
static void logged_in(RelayState& state, SSLWebSocket* ws, const PerSocketData* data) {
    state.login_window.leave(reinterpret_cast<login_window::Key>(ws));
    state.conns.reclass(reinterpret_cast<conn_book::Key>(ws),
                        data->sid.empty() ? conn_book::Class::Loose : conn_book::Class::Held);
}

void setup_ws_handler(uWS::SSLApp& app, RelayState& state, const Config& config) {
    g_push_port.store(config.push_port);
    g_diag = &state.diag;
    g_state = &state;
    g_forwarder_peer_id = config.forwarder_peer_id;
#ifdef HOLLOW_RELAY_TEST_GRACE_SECS
    // The live tests (test/run_live.sh) watch graces run out in seconds; a variant whose
    // graces must outlast a keys.json reload asks for longer ones.
    const char* test_grace = getenv("HOLLOW_RELAY_TEST_GRACE");
    g_grace_secs = test_grace && *test_grace ? std::atoll(test_grace) : HOLLOW_RELAY_TEST_GRACE_SECS;
#else
    g_grace_secs = std::clamp(config.session_grace_secs, session::MIN_GRACE_SECS, session::MAX_GRACE_SECS);
#endif
    state.limits = config.limits;
    state.conns.set_max(state.limits.connected);
    // An operator's BREAKER_MODE decides; unset, the build's default (enforce, but a live
    // test's shadow build compiles this unit with HOLLOW_BREAKER_ENFORCE=0).
    const char* breaker_mode = getenv("BREAKER_MODE");
    breaker::g_enforce = breaker_mode && *breaker_mode ? state.limits.breaker_enforce : HOLLOW_BREAKER_ENFORCE;
    door_key_mint(state.door_key);
    state.door_domain = auth_domain(config.domain);
    state.breaker_key = random_hex(32);
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
    state.breaker_limits = breaker::scaled(breaker::DEFAULT, config.test_breaker_w, config.test_breaker_t);
#endif
    init_send_budget(state, config);
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
    if (config.test_stall_ms) g_stall_ms = config.test_stall_ms;
#endif
    adopt_restored_sessions(state);
    if (!g_session_timer) {
        auto* loop = reinterpret_cast<struct us_loop_t*>(uWS::Loop::get());
        g_session_timer = us_create_timer(loop, 1, sizeof(RelayState*));
        *reinterpret_cast<RelayState**>(us_timer_ext(g_session_timer)) = &state;
        us_timer_set(g_session_timer, [](struct us_timer_t* t) {
            sweep_sessions(**reinterpret_cast<RelayState**>(us_timer_ext(t)));
        }, SESSION_TICK_MS, SESSION_TICK_MS);
    }
    if (!g_presence_timer) {
        auto* loop = reinterpret_cast<struct us_loop_t*>(uWS::Loop::get());
        g_presence_timer = us_create_timer(loop, 1, sizeof(RelayState*));
        *reinterpret_cast<RelayState**>(us_timer_ext(g_presence_timer)) = &state;
        us_timer_set(g_presence_timer, [](struct us_timer_t* t) {
            sweep_presence(**reinterpret_cast<RelayState**>(us_timer_ext(t)));
        }, PRESENCE_TICK_MS, PRESENCE_TICK_MS);
    }
    app.ws<PerSocketData>("/ws", {
        .compression = uWS::DISABLED,
        .maxPayloadLength = 64 * 1024 * 1024,
        // Clients beat every 15 s, so a silent socket is a dead one well before this.
        .idleTimeout = 45,
        .maxBackpressure = max_backpressure(config),
        .sendPingsAutomatically = true,

        .open = [&state, &config](SSLWebSocket* ws) {
            auto* data = ws->getUserData();

            // Per-IP connection limiting (in-memory only, never logged)
            const std::string remote(ws->getRemoteAddressAsText());
            std::string ip = ip_limit_key(remote);
            data->share_block = share_block(remote);
            data->budget_share = share_id(state.send_share_key, data->share_block);
            state.open_sockets.insert(ws);

            // A listed network takes no slot and spends no rate budget (deny_list.h).
            if (state.deny.network_denied(ip)) {
                close_once(ws, 1008, "network_denied", NETWORK_DENIED);
                return;
            }

            // A refused socket never took a slot, so its close must give none back:
            // `ip_key` is set only once the slot is taken. At the cap, a socket comes in
            // only against a grace slot the address holds, and ends nobody yet: its login
            // settles it (settle_ip_slot), once the device is known, so a device coming
            // back takes back its own slot.
            const bool rate_exempt = config.conn_rate_exempt.contains(ip);
            switch (session_bounds::admit_socket(state, ip, rate_exempt, std::chrono::steady_clock::now(),
                                                 state.limits.family(ip))) {
                case session_bounds::Admission::RateLimit:
                    ws->end(1008, "rate_limit");
                    return;
                case session_bounds::Admission::IpLimit:
                    note_refusal(state, Refusal::IpLimit);
                    ws->end(1008, "ip_limit");
                    return;
                case session_bounds::Admission::In:
                    break;
            }
            data->ip_key = ip;
            data->group = breaker_hash(state, 'i', ip);
            if (!admit_pending(state, ws, data, remote)) return;
#ifdef HOLLOW_RELAY_MEASURE
            data->meter = std::make_unique<measure::Meter>();
#endif

            // 10-second auth timeout
            auto* loop = reinterpret_cast<struct us_loop_t*>(uWS::Loop::get());
            auto* timer = us_create_timer(loop, 0, sizeof(SSLWebSocket*));
            *reinterpret_cast<SSLWebSocket**>(us_timer_ext(timer)) = ws;
            data->auth_timer = timer;
            us_timer_set(timer, [](struct us_timer_t* t) {
                auto* target_ws = *reinterpret_cast<SSLWebSocket**>(us_timer_ext(t));
                auto* d = target_ws->getUserData();
                // Detach timer BEFORE end() — end() triggers close handler
                // which would double-free if auth_timer is still set
                d->auth_timer = nullptr;
                if (!d->authenticated) {
                    std::string err = R"({"type":"auth_failed","error":"Authentication failed"})";
                    target_ws->send(err, uWS::OpCode::TEXT);
                    target_ws->end(1008, "auth_timeout");
                }
                us_timer_close(t);
            }, 10000, 0);
        },

        .message = [&state, &config](SSLWebSocket* ws, std::string_view message, uWS::OpCode opCode) {
            auto* data = ws->getUserData();
#ifdef HOLLOW_RELAY_MEASURE
            measure::Scope measure_scope(data->meter.get());
            if (data->meter) {
                data->meter->add(measure::FRAMES, 1);
                data->meter->add(measure::BYTES, message.size());
                if (opCode == uWS::OpCode::BINARY) measure_binary(data, message);
            }
#endif
            data->inbound_messages++;
            // A finished message leaves nothing in flight: its inbound charge goes now, not
            // at the next sweep, or a sender would trip on its own last frame.
            if (state.send_ledger.holds(ws)) {
                state.send_ledger.in(ws, 0, 0, data->inbound_messages, steady_ms(), data->budget_share);
            }

            // Nothing a client sends may unwind into uSockets' C frames: that ends
            // the process, and an abnormal exit takes no snapshot.
            if (!data->authenticated) {
                state.login_window.progress(reinterpret_cast<login_window::Key>(ws),
                                            is_auth_hello(message) ? login_window::Stage::Challenged
                                                                   : login_window::Stage::Signed,
                                            steady_ms());
                // Past an end() the user data is gone: only a socket still standing is read.
                bool stands = false;
                try {
                    stands = handle_auth(ws, data, message, state, config);
                } catch (const std::exception&) {
                    ws->end(1008, "bad_auth");
                }
                if (stands && data->authenticated) logged_in(state, ws, data);
                return;
            }

            // Before the breaker plans this frame and outside its charge: whoever this device's
            // own announcement is still owed to hears it before anything the device sends.
            if (!state.presence_subjects.empty()) {
                breaker::Uncharged uncharged;
                flush_presence_of(state, data->peer_id);
            }

            session::Session* s = live_session(state, data);
            FrameGuard guard{ws};
            FrameGuard* const outer = g_frame;
            g_frame = &guard;
            struct Restore {
                FrameGuard* outer;
                ~Restore() { g_frame = outer; }
            } restore{outer};
            breaker::Account* payer = data->closing ? nullptr : breaker_payer(state, data);
            if (opCode == uWS::OpCode::TEXT) {
                // Text past the cap is never parsed; it still counts, like text that
                // does not parse.
                const json j = message.size() <= 1024 * 1024 ? client_json::parse(message)
                                                              : json(json::value_t::discarded);
                const std::string type = json_type(j);
#ifdef HOLLOW_RELAY_MEASURE
                measure_text(data, j, type);
#endif
                // Refused before either judge, like a guest's binary broadcast.
                const bool refused = data->is_guest && type == "msg" && guest_broadcast_refused(data);
                // The breaker judges first (in shadow mode it counts what enforcement would
                // trip), then the send budget from the walk the breaker's plan made.
                breaker::Plan plan;
                CastSeen seen;
                if (payer) {
                    if (refused) {
                        plan.w = 1;
                    } else {
                        try {
                            plan = plan_text(state, data, j, type, message.size(), &seen);
                        } catch (const std::exception&) {
                            plan = breaker::Plan();
                            seen = CastSeen();
                        }
                    }
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
                    note_test_plan(data, plan);
#endif
                    if (breaker_trips(state, ws, data, *payer, plan)) return;
                }
                if (type == "msg" && !refused && budget_stops(state, ws, s, text_msg_fanout_plan(ws, j, state, seen))) return;
                if (s && session::client_type_counts(type)) count_in(state, ws, *s);
                breaker::Scope scope;
                if (!j.is_discarded() && !refused) {
                    // A field of the wrong JSON type makes value() throw, and an
                    // exception unwinding into uSockets' C frames would end the
                    // process on one malformed frame from any client.
                    try {
                        std::optional<breaker::Uncharged> exact;
                        if (plan.exact) exact.emplace();
                        handle_text_message(ws, data, j, type, state, config, seen);
                    } catch (const std::exception&) {
                    }
                }
                if (payer && !guard.closed) breaker_charge(state, data, plan, scope.spent());
            } else if (opCode == uWS::OpCode::BINARY) {
                // Refused before either judge: a frame never delivered must not trip its
                // guest or make the send budget close anyone for it.
                const bool refused = data->is_guest && guest_refuses(data, message);
                breaker::Plan plan;
                CastSeen seen;
                if (payer) {
                    if (refused) {
                        plan.w = 1;
                    } else {
                        plan = plan_binary(state, data, message, &seen);
                    }
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
                    note_test_plan(data, plan);
#endif
                    if (breaker_trips(state, ws, data, *payer, plan)) return;
                }
                if (!refused && budget_stops(state, ws, s, binary_fanout_plan(ws, message, state, seen))) return;
                breaker::Scope scope;
                struct Charge {
                    RelayState& state;
                    PerSocketData* data;
                    const breaker::Plan& plan;
                    const breaker::Scope& scope;
                    const FrameGuard& guard;
                    bool payer;
                    ~Charge() {
                        if (payer && !guard.closed) breaker_charge(state, data, plan, scope.spent());
                    }
                } charge{state, data, plan, scope, guard, payer != nullptr};
                std::optional<breaker::Uncharged> exact;
                if (plan.exact) exact.emplace();
                if (s) count_in(state, ws, *s);
                // 1-byte 0x00 = guest keepalive, don't process or count
                if (message.size() == 1 && static_cast<uint8_t>(message[0]) == 0x00) {
                    return;
                }
                if (refused) return;
                if (message.size() > 1) {
                    uint8_t opcode = static_cast<uint8_t>(message[0]);

                    try {
                    switch (opcode) {
                        // 0x01 intentionally unhandled — see the note above
                        // handle_binary_direct. It was an unauthorized
                        // cross-room broadcast primitive with no live callers.
                        case 0x02:
                            handle_binary_direct(data, message, state);
                            break;
                        case 0x03:
                            handle_binary_msg(data, message, state, /*to_all=*/false, seen);
                            break;
                        case 0x0A:
                            handle_binary_msg(data, message, state, /*to_all=*/true, seen);
                            break;
                        case 0x04:
                            handle_binary_direct_msg(data, message, state);
                            break;
                        case 0x08:
                            // Direct message carrying an inlined image —
                            // buffered under the per-peer image cap when offline.
                            handle_binary_direct_msg(data, message, state, /*is_image=*/true);
                            break;
                        case 0x0B:
                            handle_binary_direct_msg(data, message, state, /*is_image=*/false, /*quiet=*/true);
                            break;
                        case 0x07:
                            handle_binary_topic_msg(data, message, state, seen);
                            break;
                        case 0x09:
                            // Targeted channel message for an offline server
                            // member — buffered + prefs-filtered channel push.
                            handle_binary_channel_direct(data, message, state);
                            break;
                        default:
                            break;
                    }
                    } catch (const std::exception&) {
                        return;
                    }
                }
            }
        },

        .drain = [&state](SSLWebSocket* ws) {
            // uWS drained some of this socket's backpressure: lower its charge in the
            // memory budget and mark it as making progress (the stall sweep spares it).
            PerSocketData* d = ws->getUserData();
            state.send_ledger.out(ws, ws->getBufferedAmount(), steady_ms(), d->budget_share);
        },

        .ping = [&state](SSLWebSocket* ws, std::string_view /*payload*/) {
            // uWS has answered with a pong outside write_raw: charge what it buffered, so a
            // ping flood into a socket that never reads is counted and swept like any other.
            PerSocketData* d = ws->getUserData();
            state.send_ledger.out(ws, ws->getBufferedAmount(), steady_ms(), d->budget_share);
        },

        .pong = [](SSLWebSocket* ws, std::string_view payload) {
            ws->getUserData()->fetch_proof.answered(payload);
        },

        .close = [&state](SSLWebSocket* ws, int code, std::string_view /*reason*/) {
            auto* data = ws->getUserData();
#ifdef HOLLOW_RELAY_MEASURE
            MeasureClose measure_close{data};
            measure::Scope measure_scope(data->meter.get());
#endif
            data->closing = true;
            if (g_frame && g_frame->ws == ws) g_frame->closed = true;
            // A close's presence is the socket's lifecycle, never a frame's work.
            breaker::Uncharged uncharged;
            // The socket's send buffer is freed with it: drop its charge (never negative).
            state.send_ledger.forget(ws);
            state.open_sockets.erase(ws);
            // Whatever ended the socket, authenticated or refused after its key was judged,
            // the license seat it took goes back with it (#153).
            state.license.release_seat(seat_token(ws));
            state.login_window.leave(reinterpret_cast<login_window::Key>(ws));
            state.conns.close(reinterpret_cast<conn_book::Key>(ws));

            // A session socket that is gone starts its grace, holding its per-IP slot;
            // a policy close (a revoked license) ends the session instead.
            session::Session* s = data->authenticated ? live_session(state, data) : nullptr;
            if (s && code == 1008) {
                end_session(state, data->peer_id);
                s = nullptr;
            }
            // A session the breaker paused holds no slot through its pause.
            const bool paused = s && s->breaker_until_ms > steady_ms();

            // IP tracking cleanup (in-memory only).
            if ((!s || paused) && !data->ip_key.empty()) session_bounds::free_ip_slot(state, data->ip_key);

            if (data->is_guest) {
                state.guest_sockets.erase(ws);
            }

            if (data->auth_timer) {
                us_timer_close(data->auth_timer);
                data->auth_timer = nullptr;
            }
            if (data->authenticated && data->is_fetch) {
                end_fetch_reads(state, data, code == 1000 || code == 1005);
                // A fetch socket leaves only the slots it still holds.
                for (const auto& room : data->fetch_rooms) {
                    leave_room(state, data->peer_id, room, ws);
                }
            } else if (s) {
                enter_grace(state, ws, data, *s);
            } else if (data->authenticated && !data->superseded) {
                // privacy: no connection logging
                // Pass the closing socket so cleanup only fires if THIS socket
                // still owns the peer's state — a stale duplicate that was
                // already superseded by a newer connection is a no-op here and
                // must not evict the live socket from its rooms.
                cleanup_peer(state, data->peer_id, ws);
            }

            // end() runs this at once but keeps the socket's unsent buffer until it drains (a
            // trickle reader keeps it for good), outside the budget once its charge left
            // above: past ENDED_KEEP_BYTES it goes now, its session replaying from the ring.
            // WebSocket::close() does nothing once end() began; the socket stays allocated
            // until this loop iteration ends, so end() may finish after this returns.
            auto* raw = reinterpret_cast<us_socket_t*>(ws);
            if (!us_socket_is_closed(1, raw) && ws->getBufferedAmount() > send_budget::ENDED_KEEP_BYTES) {
                us_socket_close(1, raw, 0, nullptr);
            }
        }
    });
}
