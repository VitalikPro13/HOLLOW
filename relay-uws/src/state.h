#pragma once
#include <string>
#include <vector>
#include <deque>
#include <functional>
#include <queue>
#include <set>
#include <unordered_map>
#include <unordered_set>
#include <chrono>
#include <cstdint>

#include <App.h>
#include "crypto.h"
#include "deny_list.h"
#include "door_room.h"
#include "join_lock.h"
#include "kill_list.h"
#include "link_guess.h"
#include "license.h"
#include "operator_note.h"
#include "conn_book.h"
#include "conn_limits.h"
#include "conn_rate.h"
#include "login_window.h"
#include "presence_batch.h"
#include "fair_share.h"
#include "session.h"
#include "offline_index.h"
#include "online_people.h"
#include "reports.h"
#include "roster_book.h"
#include "measure.h"
#include "breaker.h"
#include "old_clients.h"
#include "send_budget.h"
#include "wake_pace.h"

// No soft backpressure — let uWebSockets buffer handle delivery.
// Hard limit (.maxBackpressure = 64MB) catches truly dead connections.

// Open sockets and new ones a minute per address are operator settings (conn_limits.h).
// Logins a minute at one full address that may end a neighbour's session in grace for its
// slot (session_bounds::settle_login); past them the newcomer waits, as before sessions.
static constexpr size_t MAX_GRACE_TAKEOVERS_PER_MIN_PER_IP = 3;
// No byte quotas of any kind (the 10 GB/day per-IP budget was removed
// 2026-08-28). Volume fairness lives BELOW the relay: the host shapes egress
// with CAKE per destination host, so a saturated line is shared equally and
// an idle line is free to anyone. Abuse is bounded by fair share, never a cap.
static constexpr size_t MAX_GUEST_ROOMS = 3;
static constexpr int GUEST_IDLE_SECS = 1800;
static constexpr uint32_t GUEST_BINARY_PER_MIN = 10;

// Offline message store-and-forward buffer (RAM only).
// Bridges the gap between "sender sends to offline peer" and "peer's FCM
// fetch node (or full app) wakes up and joins the DM room". Holds ciphertext
// only — E2EE preserved. Durable delivery is still owned by full-node DM-sync;
// this buffer just makes push-notification previews accurate.
static constexpr size_t MAX_BUFFERED_MSGS_PER_PEER = 100;
// Separate, tiny cap for inlined-image frames: a push notification can only
// show ONE image preview and we send one notification per peer, so buffering
// more than the latest image per peer is wasted RAM.
static constexpr size_t MAX_BUFFERED_IMAGES_PER_PEER = 1;
static constexpr int64_t OFFLINE_BUFFER_TTL_SECS = 86400;  // 24 hours

// Channel push notifications (0x09 frames — per-offline-member channel
// message copies fanned out by the SENDER; the relay never learns server
// membership). Separate buffer cap so chatty servers can't evict buffered DMs.
static constexpr size_t MAX_BUFFERED_CHANNEL_MSGS_PER_PEER = 30;

// Offline-buffer eviction is FAIR-SHARE, not per-sender-capped and not rate
// limited (see buffer_offline_msg in ws_handler.cpp). When a per-peer cap is hit
// the relay drops the oldest frame of whichever address share occupies the most
// slots, so a peer flooding someone else's buffer can only evict itself.
// A flat per-sender cap would silently truncate a real conversation, and a
// per-minute limit would silently drop reconnection bursts — both are the
// message-loss class of bug the relay refuses to introduce (feedback_relay_rules).

// Opt-in offline delivery ("message-availability cache") — the relay stays an
// availability HELPER, never a source of truth: it retains the SAME E2EE,
// Ed25519-signed ciphertext it already routes, the receiver verifies + dedups
// exactly as if a peer served it, and peer-to-peer sync remains the
// correctness floor. RAM only (nothing survives a restart — deliberate).
// Opted-in peers get a bigger DM text/FileHeader window + their own retention;
// inlined-image frames stay at the 24h push baseline (no media bytes ride the
// extended tier).
static constexpr size_t MAX_OPTIN_MSGS_PER_PEER = 500;
// Opted-in peers keep several inlined offline images (the push baseline keeps
// exactly ONE — a push notification shows one preview, but an offline inbox
// user expects every image sent while away). Still 24h TTL — inlined bytes
// never ride the extended retention.
static constexpr size_t MAX_OPTIN_IMAGES_PER_PEER = 8;
static constexpr int64_t OFFLINE_RETENTION_MIN_SECS = 3600;            // 1 hour
static constexpr int64_t OFFLINE_RETENTION_MAX_SECS = 7 * 86400;       // 7 days
// Per-channel topic ring buffers (server-owner opt-in, registered by member
// clients on connect). One copy per channel serves every late joiner —
// deletion is by retention expiry, never by delivery, because "everyone got
// it" is unknowable to a relay that refuses to learn membership.
static constexpr size_t MAX_TOPIC_BUFFER_MSGS = 200;                    // frames per channel
static constexpr size_t MAX_TOPIC_BUFFER_BYTES = 1024 * 1024;           // 1 MB per channel
static constexpr size_t MAX_TOPIC_CHANNELS_PER_CALL = 128;              // defensive cap
// Rings on the relay. Past it the address share that created the most loses its
// least recently used ring (fair_share.h) rather than the new one being refused.
static constexpr size_t MAX_TOPIC_BUFFERS_TOTAL = 65536;
// Rings one server may have: per room, and per owner in a legacy (32-hex) room.
static constexpr size_t MAX_TOPIC_BUFFERS_PER_ROOM = 512;
static constexpr int64_t TOPIC_BUFFER_IDLE_EXPIRE_SECS = 7 * 86400;     // no member re-registered
// Global budget across ALL buffered frames (DM + topic), each weighed with its
// overhead (OfflineIndex::FRAME_OVERHEAD_BYTES). Past it the address share
// holding the most loses its oldest frame; organic use never gets near this.
static constexpr size_t MAX_BUFFER_TOTAL_BYTES = 512ull * 1024 * 1024;

// What one identity registers outlives its connection (push token, push prefs,
// the offline opt-in), and identities are free. Past this budget the address share
// holding the most loses its least recently refreshed identity's registrations,
// which that app sends again on its next connect.
static constexpr size_t MAX_REGISTRATION_BYTES = 128ull * 1024 * 1024;
// An FCM or APNs token, or a UnifiedPush endpoint URL, with room to spare.
static constexpr size_t MAX_PUSH_TOKEN_BYTES = 4096;
// Channel-push throttle entries per target, one per server room. Past it the
// entry pushed longest ago goes: losing one lets that server push once more.
static constexpr size_t MAX_PUSH_SERVERS_PER_TARGET = 256;
// Topic subscriptions per socket, in rooms and in topics. A set past either is
// dropped, which leaves that room unfiltered: more frames, never fewer.
static constexpr size_t MAX_SUBSCRIPTION_ROOMS = 1024;
static constexpr size_t MAX_SUBSCRIPTION_TOPICS = 16384;

// Anti-spam: non-mention channel pushes are heavily throttled — the banner has
// no content until the device fetches, so repeats add nothing. Mentions are
// urgent and bypass the long window.
static constexpr int CHANNEL_PUSH_DEBOUNCE_SECS = 120;         // non-mention, per (peer, server)
static constexpr int CHANNEL_PUSH_MENTION_DEBOUNCE_SECS = 10;  // mention, per (peer, server)
static constexpr int CHANNEL_PUSH_MIN_GAP_SECS = 5;            // any channel push, per peer
static constexpr uint32_t CHANNEL_PUSH_MAX_WHILE_OFFLINE = 3;  // non-mention cap until app reconnects

// Rolling per-target ceiling on DM push wake-ups (RELAY-7). The 10-second
// debounce bounds the RATE but not the TOTAL: a sender willing to wait ten
// seconds between frames could keep a phone waking all night. 30 an hour is
// generous for the thing a push actually does — a woken device connects and
// drains everything waiting, so the wake-ups after the first carry no new
// information until it goes offline again, and pushes only fire for targets
// that are offline in the first place. Over budget the deposit STILL buffers;
// only the wake-up is skipped, so nothing is ever lost, it just arrives when
// the device next connects.
static constexpr uint32_t MAX_PUSH_WAKEUPS_PER_HOUR = 30;
static constexpr int PUSH_BUDGET_WINDOW_SECS = 3600;

// Link-code guessing defence (RELAY-5). A link code is the passphrase of a full
// identity backup over a 36^6 keyspace, so a failed resolve is a guess at a
// secret, not traffic.
static constexpr uint32_t LINK_RESOLVE_FREE_ATTEMPTS = 5;   // before any block
static constexpr int LINK_RESOLVE_BLOCK_BASE_SECS = 60;     // doubling per further failure
static constexpr int LINK_RESOLVE_BLOCK_MAX_SECS = 900;     // 15 minutes
static constexpr size_t MAX_LINK_GUESS_KEYS = 65536;
static constexpr int LINK_GUESS_EXPIRE_SECS = 900;          // idle entries swept after 15 min

// How long one key hashes address blocks into share ids (fair_share.h).
static constexpr int SHARE_KEY_LIFETIME_SECS = 3600;

// One socket's presence passes (`inactive` tells every room it is in that the device left,
// `active` that it is back) come at least this far apart, and a change inside the gap waits
// for its end: a client toggling cannot make the relay walk its rooms at will (HOL-SEC-164).
static constexpr int PRESENCE_PASS_MS = 2000;
static constexpr char INBOX_ROOM_PREFIX[] = "inbox:";
// After a big pass the gap grows by this much per room walked and per peer in it, so one
// session's passes hold the relay's loop well under 1% of the time whatever its rooms hold
// (a peer costs about 1.3 us of a pass, measured with RELAY_LIVE_PROBE=hide).
static constexpr int PRESENCE_PASS_US_PER_PEER = 250;

using SSLWebSocket = uWS::WebSocket<true, true, struct PerSocketData>;

struct PerSocketData {
    std::string peer_id;
    bool authenticated = false;
    struct us_timer_t* auth_timer = nullptr;
    std::string license_key;
    bool is_guest = false;
    std::string ip_key;
    // The address block this socket's writes are charged to (share_block).
    std::string share_block;
    bool is_fetch = false;  // Invisible background fetch mode (FCM wake-up)
    // The auth v2 challenge this socket was handed; empty until it asks. One per
    // socket, so a signature over it cannot open a second connection.
    std::string auth_nonce;
    // The challenge this socket logged in with (auth v2), which its door proofs
    // (door_room.h) are bound to; `auth_nonce` is spent by the login. A socket that
    // resumes a session takes the session's.
    std::string door_nonce;
    // The session this socket carries (RelayState::sessions), "" for none: v2 logins,
    // fetch and guest sockets, and a socket whose session ended under it.
    std::string sid;
    // Rooms whose presence was withheld from this socket while its session was inactive:
    // what `active` answers for. Always rooms the socket is in (a leave takes its room out).
    std::unordered_set<std::string> presence_withheld;
    // Its rooms were told the device left because its session said `inactive`: no list,
    // presence frame or online answer names it, while delivery still reaches it.
    bool hidden = false;
    // The master whose `inbox:` this socket last became an owner of; it counts only while
    // that room's `owners` still hold the device (RelayState::people_online).
    std::string inbox_identity;
    // The master whose held roster had this device as a pending join (its master signed,
    // the device consented) when the device last showed it, and that record's generation.
    // Counting only, never ownership: it stands while the record is unchanged.
    std::string pending_identity;
    uint64_t pending_gen = 0;
    // When this socket's next presence pass may run, and whether one waits for it.
    std::chrono::steady_clock::time_point next_presence_pass{};
    bool presence_pass_queued = false;
    // A fetch socket's rooms, kept apart from `RelayState::peer_rooms`: that set
    // belongs to the device's full socket, whose auth resets it, and a fetch slot
    // it forgot would outlive the fetch socket.
    std::unordered_set<std::string> fetch_rooms;
    // The rooms a fetch socket read its device's grace ring DMs for, kept past a leave.
    session::FetchReads grace_reads;
    // Set when a NEWER socket for the same peer_id authenticates and takes over
    // this peer's room/socket state. A superseded ghost must NOT run the shared
    // peer cleanup on close (it would evict the live successor from every room);
    // it only cleans up its own per-connection accounting (IP/guest). See
    // handle_auth supersede path + cleanup_peer guard in ws_handler.cpp.
    bool superseded = false;
    std::chrono::steady_clock::time_point last_binary_activity;
    uint32_t binary_frames_this_minute = 0;
    std::chrono::steady_clock::time_point minute_window_start;

    // Per-room channel subscriptions (room_code -> set of topic strings).
    // Empty set = wildcard (receive all messages for that room).
    std::unordered_map<std::string, std::unordered_set<std::string>> subscriptions;
    size_t subscription_topics = 0;  // across every room in `subscriptions`

    // Link-code guessing, per connection (RELAY-5). Counts FAILED resolves of a
    // 36^6 code that is the passphrase of a full identity backup; a successful
    // resolve clears both. See handle_resolve_link_code.
    uint32_t link_resolve_failures = 0;
    std::chrono::steady_clock::time_point link_resolve_block_until{};

    // This socket's share of a presence digest (presence_view.h), cached on first use.
    uint64_t presence_tag = 0;
    // How presence reaches this socket, fixed by its first join (or the session it resumes):
    // 0 undecided, 1 a frame per change, 2 batched `presence` frames (presence_batch.h).
    uint8_t presence_v = 0;
    // A write to this session's socket was dropped past maxBackpressure: it writes
    // nothing more and closes on the next session tick (RelayState::dropped_writes).
    bool write_dead = false;
    // Any write to this socket uWS dropped (a socket without a session keeps writing).
    bool write_dropped = false;
    // The address share this socket's held bytes are charged to in RelayState::send_ledger,
    // under a key that lives as long as the process (a share never splits mid-socket).
    uint64_t budget_share = 0;
    // Messages this socket has finished: an inbound frame spanning reads makes progress
    // when one finishes (send_budget stall sweep).
    uint64_t inbound_messages = 0;
    // The newest mailbox entry (its OfflineIndex seq) this socket was replayed: a later
    // owning join replays only past it (AR-36). Never raised by a live deposit, so a
    // socket that proves late still reads what arrived before.
    uint64_t mailbox_mark = 0;
    // Set by the first close of this socket (close_once, the close handler): the breaker
    // never judges a socket on its way out, and no second close is attempted.
    bool closing = false;
    // The address group (ip_limit_key, keyed) this socket's received writes tally under.
    uint64_t group = 0;
    // The buckets of a socket without a session: fetch, guest, a session-less full login.
    breaker::Account acct;
#ifdef HOLLOW_RELAY_MEASURE
    std::unique_ptr<measure::Meter> meter;
#endif
};

struct WsRoom {
    std::unordered_map<std::string, SSLWebSocket*> peers;
    // In an `inbox:{master}` room, the peers that proved on join that they are
    // devices of that master. Empty in every other room.
    std::unordered_set<std::string> owners;
    // In a server room with a join lock here, who proved its newest door.
    door_room::Doors doors;
    // Devices whose session holds the room while their socket is gone: absent from
    // presence, still reached by delivery (into their ring). Their `owners` and `doors`
    // entries stay while they hold it.
    std::unordered_set<std::string> held;
    // What public frames reaching sockets outside its audience draw on (breaker.h).
    breaker::Allowance allowance;
    // Presence changes not yet told to its batching viewers.
    presence_batch::Log log;
};

// An address holding a socket, or holding none with connects in the last minute
// (`RelayState::ip_idle`). Changed only through session_bounds.h.
struct IpState {
    uint32_t active_count = 0;
    conn_rate::Gcra rate;
    conn_rate::Window<MAX_GRACE_TAKEOVERS_PER_MIN_PER_IP> takeovers;
};

// Delivery diagnostics (counters ONLY — the relay logs nothing, and these
// carry no identities). Added 2026-08-07 for the vanished-fwd-frame
// investigation: uWS send() silently returns DROPPED past maxBackpressure and
// send_to_peer used to ignore the status entirely, so a delivery failure left
// zero trace anywhere. Exposed via /server-stats.
struct DeliveryDiag {
    uint64_t send_backpressure = 0;  // sends that increased user-space backpressure
    uint64_t send_dropped = 0;       // sends uWS discarded (buffered > maxBackpressure)
    uint64_t fwd_delivered = 0;      // 0x04/0x08 directs delivered live to the configured media forwarder
    uint64_t fwd_buffered = 0;       // ...that fell into the offline buffer instead (membership loss!)
    uint64_t ghost_left_suppressed = 0; // peer_left broadcasts withheld because a newer socket of the same peer took over
    // The send-buffer memory breaker (send_budget.h): fan-outs tripped (sender closed 1013,
    // re-sends on resume) and fan-outs refused (larger than the whole budget, dropped once).
    // A healthy relay leaves both at zero; non-zero means slow or hostile readers.
    uint64_t fanout_tripped = 0;
    uint64_t fanout_refused = 0;
    uint64_t fanout_evicted = 0;  // sockets of a heavier share closed so a fan-out fits
    uint64_t budget_refused = 0;  // writes refused to a receiver (socket/share cap, ceiling)
    uint64_t budget_closed = 0;   // sockets the sweep closed: stalled, or over budget/share cap
};

struct ServerStatsCache {
    std::string cached_json;
    std::chrono::steady_clock::time_point fetched_at;
    uint64_t prev_rx_bytes = 0;
    uint64_t prev_tx_bytes = 0;
    std::chrono::steady_clock::time_point prev_sample_at;
    double rx_mbps = 0.0;
    double tx_mbps = 0.0;
    bool has_prev = false;

    bool is_fresh() const {
        return (std::chrono::steady_clock::now() - fetched_at) < std::chrono::seconds(5);
    }
};

struct RelayState {
    // The HTTP signaling table (`signaling_rooms`, `PeerEntry`) is GONE along
    // with /register, /unregister and /bootstrap — see the note in
    // http_handlers.cpp. It was the one place the relay held a peer_id next to
    // a caller-supplied address list, and no client has used it since July 2026.

    // WebSocket rooms
    std::unordered_map<std::string, WsRoom> ws_rooms;

    // peer_id -> set of room codes
    std::unordered_map<std::string, std::unordered_set<std::string>> peer_rooms;

    // peer_id -> WebSocket pointer (for license kicks + online count)
    std::unordered_map<std::string, SSLWebSocket*> peer_sockets;

    // peer_id -> its resumable session, live or in grace (session_bounds.h).
    std::unordered_map<std::string, session::Session> sessions;
    // Which of them gives way first at the table cap or a full address (session_bounds.h).
    session::Book session_book;
    // When each grace ends and when each owed ack falls due, in that order (the grace
    // length is fixed per process, the ack delay fixed): the session timer pops the
    // front, and an entry whose session moved on since is skipped.
    std::deque<std::pair<std::chrono::steady_clock::time_point, std::string>> grace_ends;
    std::deque<std::pair<std::chrono::steady_clock::time_point, std::string>> acks_due;
    // Presence passes waiting for their socket's pace, earliest first, by device: one per socket
    // with a pass owed, beside whatever entries the device's closed sockets left, which the
    // sweep skips or queues again. Each socket's pace ends at its own time, so the entries do not
    // come in deadline order.
    using PresenceDue = std::pair<std::chrono::steady_clock::time_point, std::string>;
    std::priority_queue<PresenceDue, std::vector<PresenceDue>, std::greater<PresenceDue>> presence_due;

    // Per-IP connection tracking (in-memory only, never logged/persisted)
    std::unordered_map<std::string, IpState> ip_states;
    // The entries above holding no socket, bounded and fair: an address that closes each
    // socket before it opens the next is still counted.
    conn_rate::IdleBook ip_idle;
    // The connection limits in force (conn_limits.h), read once at start.
    conn_limits::Limits limits;
    // Sockets that have not logged in yet, and every open socket (login_window.h, conn_book.h).
    login_window::Window login_window;
    conn_book::Book conns{conn_limits::Limits{}.connected};
    // Rooms whose presence log holds events, and for each peer the rooms holding events about
    // it (the subject flush, keyed by peer so a session's move keeps it). Bytes all logs hold.
    std::unordered_set<std::string> presence_pending;
    std::unordered_map<std::string, std::unordered_set<std::string>> presence_subjects;
    size_t presence_bytes = 0;
    std::unordered_set<SSLWebSocket*> guest_sockets;

    LicenseState license;
    // The operator's once-a-minute lines about refused logins (operator_note.h).
    struct {
        MinuteNote seats_full, cooldown, ip_limit;
    } notes;
    ReportsState reports;
    ServerStatsCache stats_cache;
    DeliveryDiag diag;

    // Temporary nickname registry (RAM only, released on disconnect, 10-min TTL).
    // The TTL + a dead-holder live-check on claim/resolve prevent a stale binding
    // (an old identity that never cleanly released) from permanently blocking the
    // nickname for a new claimer — the bug where "123" stayed bound to a dead peer.
    std::unordered_map<std::string, std::string> nickname_to_peer;  // nickname -> peer_id
    std::unordered_map<std::string, std::string> peer_to_nickname;  // peer_id -> nickname
    std::unordered_map<std::string, uint64_t>    nickname_expiry;   // nickname -> expiry unix secs
    // nickname -> claimer's self-reported MASTER identity ("" never stored).
    // Returned on resolve so a stranger's friend request targets inbox:{master}
    // — the claimer's WS-auth peer_id is a DEVICE id whose inbox nobody joins.
    std::unordered_map<std::string, std::string> nickname_to_master;
    // The master's signature on a nickname claim, handed back on resolve so the
    // resolver checks it again. RAM only, like the nicknames.
    struct NicknameProof {
        std::string master_key;
        int64_t ts_ms = 0;
        std::string sig;
    };
    std::unordered_map<std::string, NicknameProof> nickname_proof;

    // Multi-device link-code registry (RAM only, released on disconnect, 5-min TTL,
    // consumed on resolve). Mirrors the nickname registry. Used by Step 4 device
    // linking so an empty device can find its populated sibling by a short code.
    std::unordered_map<std::string, std::string> linkcode_to_peer;  // code -> peer_id
    std::unordered_map<std::string, std::string> peer_to_linkcode;  // peer_id -> code
    std::unordered_map<std::string, uint64_t>    linkcode_expiry;   // code -> expiry unix secs

    // Push notification tokens (RAM only — re-registered on each app launch)
    // peer_id -> { token, platform ("android"/"ios") }
    struct PushToken {
        std::string token;
        std::string platform;
    };
    std::unordered_map<std::string, PushToken> push_tokens;
    // Every identity holding a push token, push prefs or the offline opt-in,
    // charged to the address share that last registered it.
    FairShare<std::string> registrations;
    // Debounce: track last push time per peer to avoid flooding
    std::unordered_map<std::string, std::chrono::steady_clock::time_point> last_push_sent;
    // Rolling hourly wake-up budget per target (RELAY-7). Keys are a subset of
    // push_tokens (no token, no push, no budget entry), and cleanup_peer drops
    // a peer's entry on disconnect so every offline stretch starts fresh.
    struct PushBudget {
        std::chrono::steady_clock::time_point window_start{};
        uint32_t count = 0;
    };
    std::unordered_map<std::string, PushBudget> push_budget;
    // A DM wake asked for inside a device's debounce, sent when it ends (wake_pace.h).
    // RAM only and never snapshotted: an entry lives at most one debounce.
    wake_pace::Table held_wakes;

    // Offline message buffer (RAM only). Key = target peer_id.
    // Each entry is the fully-formed 0x06 direct-message frame to replay when
    // the target joins the matching DM room. Capped per-peer + TTL-swept.
    struct BufferedMsg {
        std::string room;              // DM/server room code the frame belongs to
        std::string frame;             // ready-to-send 0x06 binary frame
        std::string sender;            // authenticated peer that buffered it
        std::chrono::steady_clock::time_point at;
        bool is_image = false;         // inlined-image frame (separate cap)
        bool is_channel = false;       // channel message frame (separate cap)
        uint64_t seq = 0;              // eviction-index stamp (OfflineIndex)
        uint64_t share = 0;            // the depositor's address share
    };
    std::unordered_map<std::string, std::deque<BufferedMsg>> offline_buffer;

    // Every frame in BOTH buffers by seq, charged to its sender's address share.
    // Must stay exact: every path that removes a frame calls released(seq).
    OfflineIndex buffer_index;

    // Opt-in offline delivery registry (RAM only — re-registered on every
    // connect like push prefs). Presence = opted in; value = retention secs
    // (clamped to OFFLINE_RETENTION_MIN/MAX_SECS).
    std::unordered_map<std::string, int64_t> offline_optin;

    // Per-channel topic ring buffers. Key = room + '\0' + topic. Frames are
    // stored in the outbound 0x08 fan-out form (room/topic/sender/payload) so
    // catch-up replay is a straight send. Ciphertext only — E2EE preserved.
    struct TopicFrame {
        std::string frame;
        std::string sender;  // catch-up skips the requester's own frames
                             // (live fan-out never echoes the sender; MLS
                             // can't decrypt your own ciphertext)
        std::chrono::steady_clock::time_point at;
        uint64_t seq = 0;    // eviction-index stamp (OfflineIndex)
        // The ring's retention when this frame arrived: a later, longer retention
        // never keeps a frame past what was promised when it was sent. 0 = unknown.
        int64_t retention_secs = 0;
        uint64_t share = 0;  // the sender's address share
    };
    struct TopicBuffer {
        std::deque<TopicFrame> frames;
        size_t bytes = 0;
        // Cleared registrations stop taking new frames but keep the ones they
        // already hold until retention expires them. `clear` is authorized only
        // by room membership, so it must not be an instant-destruction verb.
        bool accepting = true;
        int64_t retention_secs = 86400;
        std::chrono::steady_clock::time_point last_registered;
    };
    std::unordered_map<std::string, TopicBuffer> topic_buffers;
    // Every ring charged to the address share that created it, used when a member
    // registers it or a frame lands in it.
    FairShare<std::string> ring_ledger;
    // Rings per server (ring_namespace), kept with `topic_buffers`.
    std::unordered_map<std::string, size_t> topic_buffers_per_room;

    // Channel push prefs (RAM only — replaced wholesale by set_push_prefs,
    // re-sent by the app on every connect). peer_id -> server room -> pref.
    // Filtering happens HERE because iOS alert pushes can't be suppressed
    // after delivery. A server with no entry takes the reserved `~default`
    // entry's level, else "all" (push_pref.h).
    struct ServerPushPref {
        std::string level;  // "all" / "mentions" / "nothing"
        std::unordered_map<std::string, std::string> channels;  // channel_id -> level
    };
    std::unordered_map<std::string,
        std::unordered_map<std::string, ServerPushPref>> push_prefs;

    // Channel push throttling state. count_since_offline resets when the full
    // app (non-fetch) rejoins the server room.
    struct ChannelPushState {
        std::chrono::steady_clock::time_point last{};
        uint32_t count_since_offline = 0;
    };
    std::unordered_map<std::string,
        std::unordered_map<std::string, ChannelPushState>> channel_push_state;
    // Per-peer floor across ALL channel pushes (multi-server burst guard).
    std::unordered_map<std::string, std::chrono::steady_clock::time_point> last_channel_push_any;

    // Failed link-code guesses per ip_limit_key (RELAY-5, link_guess.h).
    //
    // This is a DELIBERATE, DOCUMENTED EXCEPTION to "per-IP RAM = connection
    // caps only": it counts FAILED link-code guesses, never traffic. A link
    // code is the rendezvous half of a device link (not its secret, HOL-SEC-002), so an unthrottled resolve
    // lets anyone probe for links in progress; the per-connection counter alone
    // is worth nothing because reconnecting resets it. Nothing here counts,
    // delays or drops a message, and a correct guess clears the entry.
    LinkGuesses link_guesses{MAX_LINK_GUESS_KEYS};

    // Destroy signals waiting for devices that are not connected. The relay
    // holds an opaque blob per target device id and hands it over on that
    // device's next auth; only that device's ack removes it.
    KillList kill_list;
    // Join lock chains (join_lock.h): public halves only, re-checked by every reader.
    JoinLocks join_locks;
    // What a door proof is made for (door_room.h): this process's key, and the domain
    // auth v2 binds, which ring control names too (ring_auth.h).
    DoorKey door_key;
    std::string door_domain;
    // Rooms with a prover in its grace, for sweep_door_grace.
    std::unordered_set<std::string> door_grace_rooms;
    // Session sockets that dropped a write since the last session tick, to close then.
    // One entry per socket (`write_dead` is set once).
    std::vector<std::string> dropped_writes;

    // The send-buffer memory budget (send_budget.h): every socket's held buffer, charged
    // to its OWN address share, so a fan-out into non-reading sockets cannot OOM the box.
    // A memory-safety bound, never a volume quota; sized from the box at startup.
    send_budget::Ledger<SSLWebSocket*> send_ledger;
    // The key budget shares hash under: RAM only, minted at start, never rotated (the
    // ledger holds an entry only while its socket holds bytes, never persisted).
    std::string send_share_key;
    // Every open socket, for the sweep that charges inbound frames spanning reads.
    std::unordered_set<SSLWebSocket*> open_sockets;

    // Every identity's roster, folded from the rosters shown on its inbox joins
    // (design ID-1R): who owns each inbox, removals no later roster takes back.
    RosterBook roster_book;

    // The operator denylist (deny_list.h, design t14-deny): operator-written and bounded,
    // never logged, carried across a restart in the snapshot.
    deny::State deny;

    // The key share ids are hashed under, replaced every hour and never persisted,
    // so what the relay keeps past a connection names no address once its hour
    // is over.
    std::string share_key;
    std::chrono::steady_clock::time_point share_key_since{};

    // The circuit breaker (breaker.h): device cooldowns, the fresh-start pools of address
    // blocks and the devices seen clean, keyed under `breaker_key`, minted at start and
    // never rotated (a 24 h cooldown outlives the hourly share key). RAM only, never
    // logged or snapshotted: a restart forgives.
    breaker::Limits breaker_limits = breaker::DEFAULT;
    std::string breaker_key;
    breaker::CooldownBook cooldowns;
    // Devices refused as apps before 0.14 (old_clients.h), under `breaker_key`.
    old_clients::Book old_clients;
    breaker::StartPools start_pools;
    breaker::CleanSeen clean_seen;
    // Every payer's stranger count, in one byte budget (HIGH 1).
    breaker::StrangerBook strangers;
    std::chrono::steady_clock::time_point breaker_swept{};
    // Graces of sessions a breaker trip paused: each runs from its own pause, so not in
    // `grace_ends` order. One entry per paused session, gone when it resumes or ends.
    std::set<PresenceDue> long_grace_ends;

    // The people /server-stats counts online (#150, online_people.h): identities whose
    // devices are on screen, by the inbox each device still owns under the roster fold, or
    // the roster still holding it as a pending join.
    size_t people_online(const std::string& forwarder) const {
        online_people::Tally tally(forwarder);
        std::string room;
        for (const auto& [peer, ws] : peer_sockets) {
            const PerSocketData* d = ws->getUserData();
            const std::string* identity = nullptr;
            if (!d->inbox_identity.empty()) {
                room.assign(INBOX_ROOM_PREFIX).append(d->inbox_identity);
                auto rit = ws_rooms.find(room);
                if (rit != ws_rooms.end() && rit->second.owners.count(peer)) identity = &d->inbox_identity;
            }
            if (!identity && !d->pending_identity.empty()) {
                const RosterBook::Held* held = roster_book.get(d->pending_identity);
                if (held && held->gen == d->pending_gen) identity = &d->pending_identity;
            }
            tally.add(online_people::Seat{peer, d->is_guest, d->hidden, identity});
        }
        return tally.people();
    }
};
