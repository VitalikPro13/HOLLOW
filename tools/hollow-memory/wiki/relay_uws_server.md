# Relay Server — uWebSockets C++ Production Relay

The relay is the ONLY infrastructure component in the entire Hollow distributed system. Every text message, CRDT sync op, MLS key exchange, WebRTC signaling offer, file header, typing indicator, and presence event between peers flows through this single C++ process. It runs on an OVH VPS at `relay.anonlisten.com:443` with native OpenSSL TLS. The relay is zero-knowledge — it routes opaque encrypted payloads between authenticated peers without decrypting or inspecting content.

Source: `relay-uws/src/` (6 source files + 2 headers + `json.hpp`)
Build: CMake, C++20, links against uSockets (static), OpenSSL, libsodium, zlib, pthreads
Binary name: `hollow-relay`

---

## Security model after design A-D4 (2026-09-29, HOL-SEC-063..066)

- **Auth v2** (`auth_frame.h`): `auth_hello` gets a per-socket 32-byte nonce
  (`auth_challenge`, which also carries the relay's unix seconds as `now`, as does every
  `hb_ack`; issue #72); the auth frame (`v:2`) signs `hollow-ws-auth2`, the relay's domain
  (`auth_domain(--domain)`: lowercase, no port), the nonce, device, time, mode
  (`full`/`fetch`/`guest`) and SHA-256 of the license key. One attempt per nonce. A frame
  without `v` (the 0.11 v1 frame) does not parse: refused since 0.12, the code gone in 0.13.
- **Fetch sockets**: rooms in `PerSocketData::fetch_rooms`, never over a full socket's
  slot, no roster/presence (no `members` answer to a join), never in `discover_peers`;
  `leave` passes the socket as `expected_ws`; close leaves only its own slots. The push
  fetch learns its join was handled from the Pong to a Ping it sends behind the join:
  uWS answers pings itself, after the join's replay (live `test_fetch_pong_after_replay`).
  Keep it that way: a replay moved to a timer or a deferred queue would let the Pong
  overtake it and phones would read unread DMs as nothing new.
- **Inbox rooms**: `WsRoom::owners` = sockets whose device the held roster counts a
  member; `receives_in_room` limits every fan-out, roster, presence, discovery and
  check_peers co-membership to owners; a deposit for the master also goes live to the
  owners.
- **Rosters (design ID-1R, 2026-10-02, HOL-SEC-078)**: an inbox join may carry
  `inbox_roster` (the device's own roster, serde JSON). `inbox_owner_by_roster` parses it
  (`roster::from_json`, strict like serde), refuses one over 256 KiB, past a ceiling or
  for another master, and hands it to `RosterBook::show` (`roster_book.h`): verify (a
  statement the held roster already has skips its signature check), merge into the one
  roster held per master, stamp first sights of pending joins (wall clock, keyed
  `base|device` so a recovery restarts them, HOL-SEC-082), fold, judge.
  `roster.h` mirrors `identity/roster.rs` rule for rule; `test/test_roster.cpp` replays
  the vectors the Rust test `roster_vectors_are_current` writes to
  `test/roster_vectors.json` (regenerate with `HOLLOW_WRITE_ROSTER_VECTORS=1`; change
  both or neither). A shown roster decides its socket's ownership on its own; a plain
  re-join keeps an owner. A change drops every owner the fold stops counting
  (`drop_inbox_owners`, peer_left to the owners left). Registry: `FairShare`, 128 MB,
  charged to the member who last showed it; snapshot codec v7 (JSON + first-sight ages);
  restore takes it as held, unverified. The 0.11 master-signed list (`inbox_proof`)
  proves nothing: since 0.13 a join's `inbox_proof` is not read at all, and the
  device-list check, its version marks and `device_list.cpp` are gone (the snapshot's
  `marks` section is written empty and an older relay's is read and dropped). Crypto: `roster_crypto.h`
  (`peer_id_key` = base58 decode, refuses ids over 64 chars; `verify_ed25519_raw`).
- **Rings** (`ring_auth.h`, `ring_evict.h`): control signed by the change key of the
  newest join-lock link as `hollow-ring2` (`"v":2`), which names the relay's
  `auth_domain` (the same `state.door_domain` auth v2 binds), because the client stamps
  it with relay time; `hollow-ring1` and its switch are gone (0.14: a signed control
  without `"v":2` does not parse, live `test_rings` pins it); legacy rooms' topics carry the owner (below),
  unsigned = refresh only (it keeps an existing ring from idling out); eviction by the
  address share holding the most bytes, `MAX_RING_FRAME_BYTES` 256 KB, 512 rings per
  server, the heaviest share's least recently used ring at the global cap, per-frame
  retention; snapshot codec v7 (v6 shares, v7 rosters).
- **Fair shares (HOL-SEC-069/070, session 18)**: every table a stranger can fill charges
  each entry to the writer's address share (`share_block`: v4 address or v6 /48, hashed
  by `share_id` = BLAKE2b under `RelayState::share_key`, replaced hourly, never
  persisted) through `FairShare` (`fair_share.h`); a full table evicts from the share
  holding the most. Waiting frames: ONE 512 MB budget over DM + ring frames, each weighed
  with `FRAME_OVERHEAD_BYTES` (1 KB), exact (`OfflineIndex::released(seq)` on every
  removal); the old per-sender key caps are gone. Rings (65,536), join lock chains (128 MB,
  `JoinLocks::record_bytes`), destroy orders and push registrations
  (128 MB, `charge_registrations`) and failed link-code guess records (`link_guess.h`,
  65,536 per-/64 records, not in the snapshot) all ride it; per-target slots and a ring's frames evict
  the heaviest share. Subscriptions: 1,024 rooms / 16,384 topics per socket, past it that
  room goes unfiltered. Channel-push throttle: 256 servers per target. Snapshot codec v6
  carries every share.
- **Legacy ring topics (HOL-SEC-071)**: in a 32-hex room a signed control's channels must
  be `{owner}.{channel}` for the owner it is signed for (`ring_auth::in_own_topics`); a
  stop reaches only that owner's topics; `ring_namespace` counts the per-server cap per
  owner. The first-signer binding is gone.
- **Nicknames**: `nickname_proof` holds the master's signature (`nickname_claim_message`
  in validate.h); resolve returns it; an unsigned claim (0.11) gets
  `nickname_error`/`invalid_claim` and binds nothing.
- **Compatibility switches**: the four 0.11 switches (`ACCEPT_AUTH_V1`,
  `ACCEPT_UNSIGNED_RING_CONTROL`, `ACCEPT_UNSIGNED_NICKNAME_CLAIMS`,
  `ACCEPT_DEVICE_LIST_INBOX_PROOF`) were OFF from 0.12 (deployed 2026-10-05) and are
  deleted in 0.13 with all the code behind them; each old form has a live refusal test
  (`test_auth`, `test_nicknames`, `test_rings`, `test_inbox_proof`) and the parser test
  refuses a frame without `v`. The last switch, `ACCEPT_RING1_CONTROL`, was deleted in
  0.14 with ring1 itself; `test/run_live.sh` builds the relay once (plus the
  breaker-enforced build).
  The live probes on the box (`~/relay-next/relay_probe.py`, `inbox_probe.py`) expect the
  refusals.
- **Live handler tests (session 32)**: `test/run_live.sh` (called last by `run_tests.sh`)
  builds the real relay (and a breaker-enforced copy), listens on 127.0.0.1
  only (`HOLLOW_RELAY_TEST_LOOPBACK`), self-signed cert, random port, and drives it with
  `test/test_relay_live.cpp` (a TLS WebSocket client doing real auth v2): the 0.11 refusals, the ring1 refusal,
  guest refusals, the fetch slot rule, inbox audiences, D1 door rooms, forwarder rooms,
  hidden sockets' channel copies, the catch-up end mark, 542 checks per
  build (0.13). Negative checks never sleep (a round trip from each side first); each socket
  connects from its own 127.0.x.y; every test relay posts wakes to a free loopback port of
  its own (`HOLLOW_PUSH_PORT`, `push_port.h`; unset = 3001, production's sidecar), which the
  client holds (`RELAY_LIVE_PUSH_PORT`) before it registers a token; a port it cannot hold
  FAILS the case, never skips (until t18 they bound 3001 and silently skipped on the box). Needs the uWebSockets/uSockets submodules and the
  `openssl` CLI, else it skips. ~25 s plain, ~70 s under `SANITIZE=1`.
- **Client JSON depth cap (C-RP-01, session 34)**: every JSON text a client sends (text
  frames, auth frames, a kill deposit's decoded blob) is parsed only through
  `client_json::parse` (`client_json.h`), which refuses nesting past 32 before nlohmann
  builds anything. nlohmann parses and frees any depth iteratively, but `dump()`, copies
  and `==` recurse per level: one join with a 200,000-deep `inbox_roster` (or a deep
  `subscribe` topics array, copied by a ternary) overflowed the stack, a crash that
  skips the snapshot. Real frames nest 5 deep at most. A new client-JSON parse site uses
  it, never `json::parse`; the roster's size is measured as held
  (`roster::to_json(*shown)`), never by re-dumping client JSON. Tests:
  `test_client_json.cpp`, `test_kill_order.cpp`, live `test_deep_json`.
  It also refuses any text holding a NUL byte (0.13, found by fuzzing): nlohmann ends
  its input at a NUL, so `{...}\0junk` read as the value before it while serde refuses it.
- **Fuzzing (0.13, audit G4b)**: `relay-uws/fuzz/` holds libFuzzer targets for every
  parser a stranger reaches: `fuzz_auth_frame` (pre-auth, with the real key derivation
  and signature check), `fuzz_binary_frame` (the opcode parsers, `src/binary_frame.h`,
  lifted out of `ws_handler.cpp`; a split must put the frame back together byte for
  byte), `fuzz_client_json` (the depth rule is exact against nlohmann alone),
  `fuzz_ring_auth`, `fuzz_join_lock` (a held chain always verifies under its record's
  owner), `fuzz_roster` (shows through `RosterBook`: within caps, round-trips, a repeat
  show changes nothing), `fuzz_kill_order`, `fuzz_snapshot_codec`, `fuzz_crypto_inputs`
  (base58 decode and encode agree), `fuzz_deny_list` (the operator denylist file: never a
  throw, every kept entry already in its compared form). Rules behind signatures run on stand-in crypto
  (`fuzz/fuzz_support.h`: a signature counts unless empty or starting with `!`).
  `fuzz/build.sh` builds them (macOS needs Homebrew llvm); `run_tests.sh` replays every
  seed (`fuzz/make_seeds.py`, from the test vectors) and every input in
  `fuzz/regressions/<target>/` through `fuzz/replay_main.cpp`, plain and sanitized.
  A crash a fuzzer finds goes into `fuzz/regressions/` with its fix.
  **No public CI fuzzing** (Vitalik, 2026-10-22): a public repo's workflow artifacts
  would publish every crash input. `.clusterfuzzlite/` stays as dormant config (base
  image pinned by digest) for a private runner later.
  **Daily on the Mac mini**: `fuzz/nightly.sh` via launchd agent
  `com.anonlisten.hollow.fuzz-nightly` (template `fuzz/com.anonlisten.hollow.fuzz-nightly.plist`,
  after login, once per date (`run --daily`), nice 19, background QoS; launchd never starts it twice and a lock skips an
  overlapping manual run). It copies `relay-uws/{src,test,fuzz}` of `~/src/HOLLOW` (only
  read) to a snapshot, builds with Homebrew llvm, runs the ten targets 5 at a time for
  an hour in all from the persistent corpus, then minimizes each corpus (`-merge=1`).
  Everything lives in `~/dev/fuzz-nightly/`: `summary.txt` (last run: rev, execs, cov,
  corpus, crashes per target), `history.txt` (one line per run: ok, CRASH, skipped or
  BUILD FAILED), `logs/<date>/` (7 days), `crashes/<date>/<target>/`, and
  `CRASH_<date>.txt` plus a macOS notification only when a target crashed; a `timeout-` or
  `slow-unit-` input counts only if it is slow again on its own (a busy Mac stalls the job) (replay one:
  `~/dev/fuzz-nightly/build/<target> <input>`). The installed copy
  `~/dev/fuzz-nightly/nightly.sh` runs the tree's script whenever that changed.
  Install or refresh: `bash relay-uws/fuzz/nightly.sh install [--seed-corpus DIR]`;
  run now: `nightly.sh run [--budget SECS] [--src DIR]` or
  `launchctl kickstart gui/$(id -u)/com.anonlisten.hollow.fuzz-nightly`; disable:
  `nightly.sh uninstall` (or `launchctl bootout gui/$(id -u)/com.anonlisten.hollow.fuzz-nightly`);
  the corpus and logs stay.

## Door-proof server rooms (design D1, 2026-10-02, HOL-SEC-091)

- **Locked room** = a 40-hex server id with a join lock record (`room_lock`). Legacy rooms,
  meetings, DM and inbox rooms are unchanged.
- **Proof**: `RelayState::door_key` (X25519, minted at start, RAM only) rides
  `auth_challenge.door_key`; a join's `door_proof` is checked by `door_opens` against the
  newest link's door, bound to `PerSocketData::door_nonce` (the challenge the socket logged
  in with; `auth_nonce` is spent at login). Pure rules in `door_room.h`, unit test
  `test_door_room.cpp` (pinned vector shared with Rust).
- **`Audience`** (`audience()`): `sees` = inbox owners / locked-room provers / everyone;
  `reachable` (directs) = inbox owners / everyone. Every fan-out, discover, check_peers,
  0x09 in-room test and topic catch-up uses it. `shares(pid, other)` = `sees(pid)` and the
  forwarder pairing below: every roster, presence, co-member and broadcast fan-out asks it.
- **0x09 from a hidden socket** (HOL-SEC-127, session 33): `handle_binary_channel_direct`
  takes a channel copy or push only from a socket that `sees` the room.
- **0x0A** = public broadcast, delivered as 0x05; a prover's reaches hidden sockets too. Only old clients send it: public channels were removed from the client in 0.14.4 (`WsCommand::SendPublic` is gone) and every channel rides MLS over 0x03/0x07. The relay still parses 0x0A unchanged; retiring it here is a later relay change.
- **A hidden sender** (0.14, `door_room::ReachPicks`, `Cast` in ws_handler.cpp): its 0x03/0x0A/`msg` reaches only the three live, on-screen provers its frame's seal head ranks first (clients mirror the order in `door_room::reached`), its 0x07 only the `~join` ring and those three; never a session in grace.
- **Lock move** (`relock_room` from `handle_lock_put`): who saw keeps it for
  `door_room::GRACE_MS` (60 s); a stored proof that opens the new door (a lock put back)
  proves at once. `sweep_door_grace` (5 s timer) ends graces: peer_left to provers,
  `members [self] proved:false` to the demoted socket.
- No new state in the snapshot: proofs die with the socket, the key with the process.
- **Forwarder rooms** (HOL-SEC-126, session 33, `fwd_room.h`): `fwd:{X}` pairs every member
  with X (the forwarder the name says, compared with the socket's authenticated id) and
  nobody else: X sees and reaches everyone, the others only X (roster, presence,
  check_peers, discover, broadcasts, topics, JSON and binary directs, deposits, 0x09). A
  `fwd:` room keeps no ring. The VPS forwarder's room holds viewers of every server, so
  before this anyone joining it saw who watched forwarded shares and when. Unit test
  `test_fwd_room.cpp`; MockRelay mirrors it (`RelayInner::paired/shares`).
- Live probe: `relay-uws/test/probes/door_probe.py <url> <domain> [connect host:port]`
  (versioned since t15; the box's `~/relay-next/door_probe.py` is a copy kept in sync).
  Since 0.15 it logs in v3 with a new session and joins with `pv:2`, reading `presence`
  batches as single frames, as a 0.15 relay refuses anything older (`old_clients.h`).
  28 checks on a 0.14 relay: the owner's device shows its roster on `inbox:{master}`,
  a master-only (0.13) first lock and a link from a device the fold does not count are
  refused, the counted device's links are taken, then the D1 door checks and a lock
  move (a move without a device proof refused). A refusal counts only as the relay's
  actual `lock_chain` reply with `put: false` (it always answers); silence or a dropped
  socket fails the check. It WRITES a lock and a roster that a
  restart keeps (memfd snapshot), so it runs against the deploy canary or hollowsrv,
  never the production process. Mind the 10 new connections per minute per address
  when chaining probes.

## Resumable sessions (2026-10-06, RESUMABLE_SESSIONS_PLAN.md section 9)

A device's session outlives its socket: both sides count the stream frames they handled, the relay
keeps every frame it sent until the device acks it, and a socket that dies mid-write costs a resume,
not a loss. Spec: `reports/shipped/relay-and-sync/RESUMABLE_SESSIONS_PLAN.md` section 9 (the wire,
binding) and section 11 (as built). Client half: `rust_networking.md`, ws_client.rs. Files:
`session.h` (constants, the counted-frame classification, sid shape and constant-time `sid_equal`,
`Ring`, `Session`), `session_bounds.h` (the hooks seam), `session_snapshot.h` (restart),
`drain.h` (SIGTERM hint), `offline_index.h` (budget charging), `auth_frame.h` (v3), and the session
code in `ws_handler.cpp` (`mint_session`, `resume_session`, `enter_grace`, `end_session`,
`send_stream`, `send_held`, `send_presence`, `adopt_restored_sessions`, `sweep_sessions`, the
`.open`/`.message`/`.close` handlers). Tests: `test_session.cpp`, `test_session_bounds.cpp`,
`test_auth_frame.cpp`, `test_snapshot_codec.cpp`, the live cases in `test_relay_live.cpp`.
`test/session_vectors.json` (v3 auth bytes, session shapes, counted frames) pins `test_session.cpp`
and `test_auth_frame.cpp` to the Rust client's `relay_session.rs` tests.

- **Handshake.** `auth_challenge` always carries `"session":1`. Only a full v3 login has a session:
  `"new"` mints one (`mint_session`: 128 random bits as 32 hex, the socket's challenge kept as the
  session's door nonce, the minting address share), and a sid resumes (`resume_session`) when
  `state.sessions[peer]` holds that sid (`sid_equal`, constant time; another device's sid is
  answered exactly like an unknown one) and `ring.can_resume_from(in_h)` (`acked <= in_h <= sent`).
  Otherwise the same socket gets a fresh session with `resume_failed: "unknown"` or `"bad_h"`.
  Shape rules (`auth_frame.h:session_fields`): full takes `"new"` or a sid, fetch and guest take
  `"none"`, and `"new"` or `"none"` with `in_h` other than 0 is `bad_auth`. A v2 login or `"none"`
  gets a plain `auth_ok` and no session. `auth_ok` and `resumed` advertise `grace_secs` and
  `hb_secs`; the client ignores both.
- **Any non-fetch login ends a session the device still holds** (`handle_auth` calls `end_session`
  before the supersede): v2 full, guest, v3 `"new"`, a `resume_failed`. Its ring hands off as on
  expiry and its grace rooms are let go silently. Fetch sockets never touch sessions.
- **States**: `Live` or `Grace`; gone = erased from `RelayState::sessions` (keyed by the device
  peer id, one per device). `PerSocketData::sid` names the session a socket carries;
  `live_session(state, data)` (same sid, Live, not superseded), `grace_session(peer)`,
  `socket_of(session)`.
- **Presence follows the socket, delivery follows the session.** `enter_grace` (the close handler,
  for a socket whose session is live): the device leaves each room's `peers` now (`peer_left` to
  whoever saw it, unless it was hidden already) and goes into `WsRoom::held`; it leaves `peer_sockets` and `peer_rooms`
  (`go_offline`: offline for push, its DM wake pace started over; after `ONLINE_SETTLED` (60 s) online every wait and held channel push goes, before that only the DM waits whose message it has read (`unread_dm_senders`: not in `offline_buffer`, not unacked in the session ring; a wait a push fetch took copies of stays, `Pace::taken`); the closing socket's license seat goes back in the close handler itself, see the License section); the session keeps
  its rooms with owner flags and door standing, its subscriptions, nickname, link code and inactive
  flag, and the closing socket's per-IP slot (`hold_ip_slot`; the close handler skips its own
  decrement). A room holding only `held` devices is not erased (`leave_room`). Every fan-out walks
  `peers` (live sockets, `send_stream`) and then `held` (`send_held`, ring only) under the same
  audience gates; topic frames to a grace session pass the session's stored filter. A device whose
  fetch socket holds the room slot while its full session is in grace gets both copies (the
  receiver dedups by message id). A fetch socket that JOINS a room while its own device's session
  is in grace also gets that room's ring DMs (`Direct`, `DirectImage`; an inbox only once proved),
  uncounted and left in the ring (`replay_grace_directs`), so a push-woken NSE or fetch node shows
  the text during grace instead of a name-only banner. **Once per socket and room**
  (`PerSocketData::grace_reads`, a `session::FetchReads`): the record survives a leave and holds
  at most `FETCH_READ_ROOMS` (64) rooms, past which the socket reads no further room; a leave and
  a re-join cost a few bytes and used to buy up to 8 MiB of ring each time (AR-36 item 2). A room
  is recorded only when the session is in grace, so a join made before the grace keeps its read,
  and every ring frame reaches one fetch socket at most once this way. The next push wake opens a
  fresh socket, which reads once again (`node/fetch.rs` joins one room per socket). Tests:
  `hs_fetch_reads_grace_once` (`RELAY_LIVE_ONLY=fetch_grace` runs the fetch-in-grace cases alone)
  and `test_session.cpp`.
- **Send-site classification** (every relay-to-client write is one of these):
  - `send_stream(ws, bytes, binary, Meta)`: a stream frame. On a live session's socket it enters
    the ring (`ring_in` -> `session_bounds::ring_push`) BEFORE `write_raw`. Every forwarded frame
    (0x02, 0x05, 0x06, 0x08, JSON `msg` and `direct`), buffered and mailbox replays, topic
    catch-ups, counted answers.
  - `send_held(state, peer, ...)`: the same frame for a session in grace: into its ring only.
  - `send_presence(ws, text)`: unasked presence (`peer_joined`, `peer_left`, a door-grace
    `members`): never counted or ringed, and withheld while the session is `inactive`.
  - `send_json(ws, j)`: an answer, counted and ringed (`Meta::answer()`, charged to the receiver's
    own share) unless its type is uncounted (`session::relay_type_counts`), as `kill_signal` is.
  - `write_raw`: the auth answers, `resumed`, `hb_ack`, `ack`, the resume `members`, and the
    `members` answer to a join, which an inactive session gets too (it asked for it).
  - `Meta` carries the sender's address share (`fair_share.h`) and, for the 0x06 kinds
    `offline_buffer` takes (`Kind::Direct`, `DirectImage`, `ChannelCopy`), the kind and room the
    expiry hand-off files the frame under. Everything else is `Kind::Other`.
- **CRITICAL: classify every new send site, and every new JSON type the same way on both sides**
  (`session::relay_type_counts` / `client_type_counts`, `relay_session.rs`, `session_vectors.json`).
  A stream frame written with `write_raw` is never ringed and is lost to a dead socket; a frame one
  side counts and the other does not shifts every later ack and resume by one, silently.
- **Counting on arrival** (`.message`): a stream frame from the device is counted (`count_in`)
  before any handler or gate decides on it; a frame a gate refuses was still handled. Text over
  1 MiB is never parsed but still counts, as does text that does not parse. The relay acks
  `{"type":"ack","h":in_h}` after 16 frames, or 2 s after the first unacked one (the `acks_due`
  queue, popped by `sweep_sessions` on a 250 ms session timer). One ack is queued per session at
  a time (`Session::count_in`): a frame after an ack or a heartbeat rides the one still waiting,
  so a client beating between frames cannot grow the queue (HOL-SEC-165). `hb` is answered at once with
  `hb_ack { h: in_h }` and acks the ring at the `hb`'s own `h`; `hb` on a socket without a session
  gets `hb_ack { h: 0 }`. An `h` out of range acks nothing.
- **The ring** (`session::Ring`): its entries cover `(acked, sent]` exactly once, in order, each a
  real frame or a tombstone run. Per-session caps 8 MiB and 4096 real frames (`enforce`): past them
  the oldest real frame of the sender share holding the most weight (bytes plus 1 KiB per frame)
  becomes a tombstone (`evict_one`, `bury`). The ring indexes its frames by sender share (weight,
  oldest first), so every step is logarithmic or amortized constant: a full ring takes every frame
  of a fan-out (HOL-SEC-171). A tombstone merges with a neighbour where the erase is cheap and at
  the next compaction otherwise; a replay sends each run of tombstones as one gap either way. A frame over 8 MiB is
  still written live but enters the ring as a tombstone (`push_gap`). A tombstone replays as one
  counted `{"type":"gap","n":N}`, only the part after the client's `in_h`. The rings of one fan-out
  share one buffer (`shared_ptr`). No refusal and no dropped socket: overflow only ever becomes a gap.
- **Resume** (`resume_session`): a grace session gives back its held IP slot (the new socket took
  its own); a session still live on another socket (a make-before-break transfer) marks that socket
  superseded and closes it 1000 `moved`, silently. Re-checks: each inbox it owned stays owned only
  while `still_owner` (the roster book's fold counts the device; no roster held for the identity =
  kept). The socket takes the session's subscriptions and door nonce; a `restored` session takes the
  new challenge instead and answers `reprove: true`. Answers `resumed { h: in_h, gap:
  ring.gap_after(in_h), reprove, grace_secs, hb_secs }`, acks the ring at the client's `in_h`, then
  in order: every waiting `kill_signal`, one `members` per session room (`proved` in locked rooms),
  the ring replay after `in_h`, on `gap` the `inbox:` mailbox of every inbox room it still owns
  (`replay_mailbox_no_delete(..., all=true)`; a resume joins nothing, so a deposit that fell into the
  gap would never come back otherwise). Outside a gap a socket reads its mailbox once:
  `PerSocketData::mailbox_mark` (the newest OfflineIndex seq replayed, never raised by a live
  deposit or past a dropped write), carried through grace and a move in `Session::mailbox_mark`,
  never snapshotted (a restore renumbers seqs), and `peer_joined` only in rooms where its presence had gone (a live
  transfer sends none). It also resets the channel-push offline cap for its rooms.
- **Push in grace**: a device in grace is not in `peer_sockets`, so it is offline for push. A 0x04,
  0x08 or JSON `direct` into a grace ring also calls `try_push_notify` (paced as any wake), unless
  the device's fetch socket holds the room slot and took the frame live. 0x02 chunks never push. 0x09
  is unchanged: a grace target is not in the room's `peers`, so it buffers and pushes as an offline
  member.
- **Ending** (`end_session`): grace expiry (the `grace_ends` queue, `sweep_sessions`), the client's
  `end` (then close 1000 `end`), table eviction, a per-IP slot taken over, any non-fetch login of the
  device, and a 1008 close (a revoked license) instead of grace. `ring_take_all` then `hand_off`:
  only the binary 0x06 kinds move to `offline_buffer` under their room, each under its own cap there
  (`buffer_offline_msg`, charged again), so the replay on join and push take over. Broadcasts, topic
  frames, 0x02 chunks, JSON answers and JSON `direct` frames do not (topic rings, sync and file asks
  cover them). A grace session then lets go of its rooms (`let_go`: held, owner flag, door standing;
  the room goes with its last peer) and of its nickname and link code (`release_bindings`); a live
  one leaves its socket without a session (`sid` cleared). The held IP slot is freed.
- **`inactive` / `active`**: `inactive` sets the flag (presence withheld by `send_presence`, which
  notes the room in `PerSocketData::presence_withheld`; a leave takes it out); `active` clears it and
  sends one `members` for each room whose presence was withheld (`send_withheld_members`), nothing
  when none was. Every other room's presence the device already has; a flag toggled in a loop costs
  nothing more (HOL-SEC-164). The flag survives grace, resume and the snapshot. `end` without a session is ignored.
- **Hidden while inactive** (plan section 8, decision 6: a phone shows online only while the app is
  on screen). `settle_presence` makes others see what the flag asks: on `inactive` every room the
  session holds tells whoever sees the device `peer_left`, on `active` `peer_joined`, and the socket
  records what was told (`PerSocketData::hidden`). While hidden the device is in no `members`
  (`members_of`, the join answer, `roster_for`), no `discover_peers` or `check_peers` answer, not
  in the `/server-stats` people count (`people_online`), and nothing announces it: a join, a leave (`is_invisible_in_room`), its socket dropping
  (`enter_grace`), a resume (`came_back`), a relock, a door grace ending (`sweep_door_grace`), a
  roster dropping its inbox (`drop_inbox_owners`). Delivery is untouched: it stays in `peers` and
  `peer_sockets`, gets every frame live, sends as before, and is never pushed (a hidden live
  socket is not offline). A resume from grace starts as the flag says (an inactive session comes
  back announcing nothing); a move hands on the mark and the pace. **Passes are paced** per
  socket: the next waits `PRESENCE_PASS_MS` (2 s, state.h) or, after a big pass,
  `PRESENCE_PASS_US_PER_PEER` (250 us) per room walked and per peer in it, so one session's passes
  hold the loop well under 1% of the time (a pass costs about 1.3 us per room and peer,
  `RELAY_LIVE_PROBE=hide`). A change inside the gap waits on `presence_due` (a min-heap: each
  socket's gap ends at its own time; one entry per socket, popped by `sweep_sessions`; an entry
  whose socket moved on is skipped, and one an older socket left that comes early only queues
  again, since `settle_presence` keeps the pace itself) and one undone meanwhile tells nobody. Without the pace a toggle loop would walk every room and its members per frame (the
  HOL-SEC-164 stall, times room size). The device's
  own siblings see it hidden too. Tests: the `presence:` cases in `test_relay_live.cpp`
  (`RELAY_LIVE_ONLY=presence`; the door grace one needs `=door_grace`, about 70 s) and the restored
  inactive session in `hs_restart`.
- **Nickname**: a binding whose holder has a session, live or in grace, is not stale
  (`nickname_binding_is_stale`).
- **The hooks seam, `session_bounds.h`**: every ring mutation, mint and end goes through
  `ring_push`, `ring_ack`, `ring_take_all`, `make_room`, `hold_ip_slot`, `release_ip_slot`,
  `grace_slot_victim`, `admits`, `settle_login`. **CRITICAL: never mutate a `Ring` directly, nor
  add or erase a session outside these**: the rings' pool, the book and the per-IP counts then
  drift silently. **Never `ring_push` while iterating a ring**: a push appends
  and may bury entries, which invalidates the deque's iterators (`resume_session` replays the ring
  with `write_raw`, and the gap mailbox replay, which does push, runs after the ring loop). A
  `ring_push` never drops a buffered DM or topic frame, because it runs inside loops over those
  buffers (a replay on join, a topic catch-up): the rings' pool is apart from their budget.
- **The rings' pool** (`offline_index.h`, HOL-SEC-170): ring frames have a 256 MiB pool of their
  own (`OfflineIndex::rings`, `ring_budget`), apart from the 512 MB budget of DM and topic frames,
  so neither ever pushes the other out. A frame's bytes are charged to its sender's share, once per
  fan-out buffer while any ring holds it (keyed by the buffer pointer), and its holding (1 KiB) to
  the share that minted the receiving session: how long a ring keeps a frame is its device's
  choice. Past the pool (`bury_over_pool`, run by every `ring_push`) the share holding the most
  gives way: holding goes as the oldest frame of the heaviest sender in that session's ring, so a
  flood into a ring buries the flood; bytes go as that buffer from every ring holding it.
  **CRITICAL: exact only while every frame leaving a ring goes through `forget(budget_seq)`** (an
  ack, the ring caps, the pool, the session's end: `session_bounds::detail::forget` is the ring's
  on-drop). The ring's device sees a buried frame as a `gap`.
- **The book** (`session::Book`, `RelayState::session_book`, HOL-SEC-171): sessions by share (in
  grace before live, the earlier into grace first) and grace slots by address, kept in step at
  every mint (`make_room`), grace (`hold_ip_slot`), resume (`release_ip_slot`), end
  (`ring_take_all`) and snapshot restore (`place`), and rebuilt from the table only if the two
  disagree. The table cap and the per-IP slots read it instead of walking the table.
- **Table cap** (`make_room(st, share, peer)`, from `mint_session`): at most 262,144 sessions. Past
  it, the address share holding the most sessions (the newcomer counted; a tie goes against the
  newcomer's own share) gives one up: a session in grace before a live one, then the one closest to
  its end. It ends as on expiry; a live victim's socket closes 1000 `session_lost`.
- **Per-IP slots**: a grace session keeps its socket's slot under its family's open cap
  (`conn_limits::Limits`, operator settings since 0.14: `CONN_LIMIT_IPV4` 512 per address,
  `CONN_LIMIT_IPV6` 128 per /64) until gone. In `.open` the rate check (a token bucket,
  `conn_rate::Gcra`: `CONN_RATE_IPV4` 120 / `CONN_RATE_IPV6` 30 new a minute after a burst as
  large as the open cap) runs first; at the cap a socket comes in only
  while the address has more grace slots than sockets over the cap (`admits`), and ends nobody
  then. Once its signature is checked and BEFORE any state changes (no session resumed or ended,
  no supersede), `session_bounds::settle_login` judges every login (fresh, resume from anywhere,
  fetch, guest): a slot the device frees itself (its own grace session or its own older socket at
  this ip_key) settles it; else the grace session there closest to its end, never the logging device's own (its fetch
  socket frees no slot but never ends its own session), gives way only if it is
  past half its grace and the address has a takeover left (`MAX_GRACE_TAKEOVERS_PER_MIN_PER_IP` = 3,
  `IpState::takeovers`); otherwise the login closes `1008 ip_limit` before any answer (0.12.2 backs
  off on it). AR-36, g13; HOL-SEC-172 kept: a device coming back takes back its own slot. `data->ip_key` is set only once the slot is taken,
  so a refused socket gives nothing back on close. Restored sessions hold no slot (addresses are
  never snapshotted). The live tests run the relay with `CONN_LIMIT_IPV4=3` and friends plus
  `HOLLOW_RELAY_TEST_CONN_BURST` (`run_live.sh`).
- **Grace length**: `--session-grace-secs` (Docker `SESSION_GRACE_SECS`, `SELF_HOSTING.md`
  "Dropped connections"), default 120, held to 30..600 (`parse_grace_secs`, clamped again in
  `setup_ws_handler`). The test-only define `-DHOLLOW_RELAY_TEST_GRACE_SECS=5` (`test/run_live.sh`)
  overrides it so the live tests watch a grace run out. `idleTimeout` is 45: clients beat every
  15 s.
- **Snapshot v9** (`session_snapshot.h`, `SessionRec` in `snapshot_codec.h`): per session the sid,
  peer id, minting share, `inactive` flag, `in_h`, rooms with owner flags, subscriptions, nickname
  (with master and proof) and link code with their expiries, the ring's `sent` and `acked`, and its
  entries (tombstones as runs; real frames as an index into `buffers`, where each fan-out buffer is
  written once, plus binary flag, share, kind, room and the old budget stamp). Not carried: door
  standing, the door nonce, the per-IP slot, ack timers. Restore: `prepare` judges each record
  (shapes, `Ring::restore` coverage, the ring cap per frame) and drops a bad one alone
  (`sessions_dropped`), and caps the table by the heaviest share; the ring frames rejoin the rings'
  pool in old-stamp order (`snapshot.cpp:apply`), `place` books every session in grace and holds the
  pool to its budget, and restores a nickname or link code only if unexpired and free. `adopt_restored_sessions` (in `setup_ws_handler`)
  puts every one in grace with the timer starting at load, `restored = true` (its resume answers
  `reprove: true`, its locked rooms come back unproved), its rooms `held` with their owner flags.
- **Drain** (`drain.h`, main.cpp's shutdown tick): on SIGTERM, in one loop tick, every live
  session's socket gets `{"type":"reconnect","after_ms":N}` (uncounted, N uniform in 2000..10000 via
  `randombytes_uniform`), then every held DM wake and channel push (`send_held_wakes(state, true)`: no snapshot keeps
  them), then the snapshot, then `app.close()`. Nothing counted is written after the snapshot.
- **Close reasons**: the relay closes 1000 `moved` (the session moved to a newer socket),
  `superseded` (another login of the device), `end` (after the client's `end`), `session_lost` (a
  live session evicted by the table cap); a 1008 close (`license_revoked`, `license_required` and
  the other policy closes) ends the session, and a keys.json reload also ends the sessions in grace
  it no longer admits (`end_unlicensed_grace`). The client closes 1000 with `suspend`, `drain` or `end`.
- **Nothing about sessions is logged**, not even a count in the snapshot lines.

## config.h — Configuration

### Config struct

All fields have defaults and can be overridden via CLI args:

| Field | Default | CLI Flag | Description |
|-------|---------|----------|-------------|
| `port` | `443` | `--port` | TLS listen port |
| `public_ip` | (empty) | `--public-ip` | DEAD. Parsed and never read; the flag is kept only so old unit files keep starting, and it is out of `print_help` |
| `domain` | `"relay.anonlisten.com"` | `--domain` | The public host clients connect to. `turn_uris()` builds the TURN URIs from it |
| `keys_file` | `"keys.json"` | `--keys-file` | License keys JSON file path |
| `cert_file` | `/etc/letsencrypt/live/relay.anonlisten.com/fullchain.pem` | `--cert-file` | TLS certificate (fullchain) |
| `key_file` | `/etc/letsencrypt/live/relay.anonlisten.com/privkey.pem` | `--key-file` | TLS private key |
| `turn_secret` | (empty) | env `TURN_SECRET` | HMAC secret for TURN credential generation |

### config.h:parse_args()

Reads CLI flags sequentially. `TURN_SECRET` is loaded from the environment variable (not a CLI arg). Returns a `Config` struct. Calls `print_help()` and `exit(0)` on `--help`.

---

## state.h — Server State

### Constants

| Constant | Value | Description |
|----------|-------|-------------|
| `MAX_GRACE_TAKEOVERS_PER_MIN_PER_IP` | 3 | Grace sessions a login may push out per address a minute |
| `MAX_GUEST_ROOMS` | 3 | Max rooms a guest can join |
| `GUEST_IDLE_SECS` | 1800 | Guest idle timeout (30 min no binary activity) |
| `GUEST_BINARY_PER_MIN` | 10 | Max 0x03 binary frames per minute for guests |

### Connection limits are operator settings (0.14, `conn_limits.h`, `login_window.h`, `conn_book.h`)

Read once at start from the environment (the one `.env` / `relay.env`, never a flag), each held
to its range: a value that is not a number keeps the default, one outside the range takes the
nearer end, and the start line names each such value. `hollow-relay --check-limits` prints what is
in force and exits non-zero when a value was not taken as written; `check-host.sh` and the setup's
**Advanced: connection limits** screen run it. SELF_HOSTING.md "Connection limits" has the table.

| Setting | Default | What it limits |
|---|---|---|
| `CONN_LIMIT_IPV4` / `CONN_LIMIT_IPV6` | 512 / 128 | Open sockets per IPv4 address / per IPv6 /64 |
| `CONN_RATE_IPV4` / `CONN_RATE_IPV6` | 120 / 30 | New sockets a minute, after a burst of the open cap (GCRA) |
| `LOGIN_WINDOW_PER_BLOCK` | 256 | Sockets not logged in yet per v4 /24 or v6 /48 (soft) |
| `LOGIN_WINDOW_TOTAL` | 10,000 | Sockets not logged in yet on the whole relay |
| `CONNECTED_LIMIT` | a quarter of RAM at 32 KB a socket (65,536 on 8 GB) | Open sockets of every kind |
| `BREAKER_MODE` | `enforce` | `shadow` counts trips and closes nothing |
| `CLIENT_FLOOR` | `0.15` | The oldest app version admitted and told (`old_clients.h`, below); `M.m`, held to >= 0.14 |
| `OLD_CLIENTS` | `refuse` | `admit` with no `CLIENT_FLOOR` = floor 0: every app in, nothing told |

- **Login window** (`login_window.h`): only a LATER login stage counts as progress (a repeated
  `auth_hello` is no step). Past a window, the sockets that took no step for `STALL_MS` (5 s) go
  first, from the share holding the most of them; a moving burst from one carrier NAT is never cut
  while anyone is stalled. The victim closes `1008 login_busy`.
- **Connected book** (`conn_book.h`): every open socket is charged to its address share; past
  `CONNECTED_LIMIT` the heaviest share gives way (its oldest not-logged-in socket, else one holding
  no session, else a session socket, which resumes), closing `1008 relay_full`; a newcomer whose own
  share is the heaviest is refused instead.
- **Every limit refusal closes 1008** (`ip_limit`, `rate_limit`, `login_busy`, `relay_full`), never
  1013: a 1013 is the breaker's "come back" close only. The fresh-start floor of a share block
  refills at the operator's rate and burst for that block's family (`Limits::floor_rate`).
- `handle_auth` returns whether the socket still stands, so nothing reads its user data after an
  `end()`.
- Proven with 300 devices behind one address on the test relay: fresh logins, zombie resumes and a
  restart, no refusal and no lost session.

### Per-IP keying: `ip_limit_key()` (`src/ip_key.h`, with `share_block`; unit-tested in `test_conn_rate_exempt`)

ALL per-IP accounting (connection caps) keys through `ip_limit_key(getRemoteAddressAsText())`:
- IPv4 → the dotted-quad address.
- **v4-MAPPED addresses are unmapped first** — the relay listens dual-stack on `[::]:443`, so every IPv4 client arrives as `::ffff:a.b.c.d` (uWS prints uncompressed v6 hex; uSockets does NOT unmap). Truncating those to /64 without unmapping collapses ALL IPv4 users into one `::/64` bucket → MAX_CONNS_PER_IP becomes a global cap (caught live 2026-07-05).
- Real IPv6 → truncated to the **/64 prefix** (`"2001:db8:1:2::/64"`) — one host owns a whole /64, per-address caps are trivially bypassed.
Any future per-IP feature MUST reuse this helper.

### No byte quotas (2026-08-28)

The 10 GiB/day per-IP byte budget (`DAILY_BYTE_BUDGET`, `bytes_today`/`budget_day`, `get_bandwidth`, the `1008 "bandwidth_limit"` close, `sweep_ip_budgets`) was REMOVED end to end. It metered every binary WS frame both ways (so share audio over `0x03`, sync, asset pulls all counted) while never touching TURN, a separate process. Volume fairness now lives BELOW the relay:

- **CAKE on the host NIC** — `tc qdisc replace dev ens16 root cake bandwidth 950mbit besteffort dual-dsthost` (persisted as `hollow-cake.service`). Per-destination-host fair share engages ONLY when egress saturates; an idle line is free to anyone. `besteffort` ignores DSCP so a client cannot jump the queue by marking packets. 950 Mbit sits ~9 percent under the MEASURED raw ceiling (2026-08-28, cake removed, 32 curl streams, NIC counters: 1047 Mbit egress to Cloudflare `__up`, 882 Mbit ingress from `proof.ovh.net`), because the shaper must be the bottleneck for fairness to exist. With cake on, the same test pins at exactly the configured number. The earlier ~830 figure was the download source throttling; never size the shaper from a single-source test or the nominal port. `/server-stats` reports `bandwidth_cap_mbps` = the shaper ceiling. Since 0.14 the repo unit is `deploy/hollow-cake.service` (DynamicUser, CAP_NET_ADMIN only, settings in root-only `/etc/hollow-relay/cake.env`); the setup wizard installs it by default and check-host's Fair share section checks it; `/server-stats bandwidth_cap_mbps` comes from `HOLLOW_CAKE_MBIT` and is omitted when the shaper is off or unset.
- **coturn peer lock** — see the TURN section below. The WS relay was already closed by construction (room-membership gated, no exit to the internet); the lock gives TURN the same shape.

Older clients still send `get_bandwidth` every 30 s; it is an unknown command and falls through silently. Rule stays: abuse is bounded by fair share, NEVER by a cap or a silent drop.

### coturn peer lock (2026-08-28)

`/etc/turnserver.conf` on the VPS (backup `turnserver.conf.bak-2026-08-28`; template in `relay-uws/turnserver.conf.example`):

```
denied-peer-ip=0.0.0.0-255.255.255.255
denied-peer-ip=::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff
allowed-peer-ip=<relay v4>
allowed-peer-ip=<relay v6, BOTH global addresses>
no-tcp-relay
```

A TURN allocation may only exchange packets with the relay host itself, i.e. another authenticated Hollow client's allocation on the same coturn. Before the lock the live config had NO `denied-peer-ip` at all and TCP relay (RFC 6062) enabled: an open UDP+TCP proxy for anyone holding 1-hour credentials. Calls lose nothing: `relay<->srflx` pairs now fail at CreatePermission (403) and libwebrtc prunes them, ICE settles on `relay<->relay`, same bytes on the line. Verified with `turnutils_uclient -W <secret>` on the VPS: external peer → `channel bind: error 403 (Forbidden IP)`; client-to-client (`-y`) → 20/20; TCP relay (`-T`) → `error 442`. Multi-relay future: every relay's addresses join the allow list (or each relay allows itself + siblings).

**Port lock (0.13, AR-32, `deploy/turn-port-lock.sh` + `hollow-turn-port-lock.service` + `coturn-port-lock.conf`):** coturn's peer lists take addresses, never ports, so on its own address TURN reached every UDP service there. An nft table `inet hollow_turn` (output hook at RAW priority, so Docker's nat OUTPUT DNAT of published ports at -100 cannot rewrite the destination first) drops UDP from coturn's uid outside coturn's relay ports and the forwarder's to every local address but loopback (`fib daddr type local`, per family; covers a DHCP/DuckDNS box whose address changes) AND to its `allowed-peer-ip` addresses (hairpin NAT, not local); both ranges also go into `net.ipv4.ip_local_reserved_ports`, and (#153, Nov 20 2026) into `/etc/sysctl.d/zz-hollow-turn-ports.conf` (written by `apply` only when it differs; the setup's `turn_lock_remove` and an adopt rollback delete it, `remove` never does because it is the unit's ExecStop and runs at every shutdown): systemd-sysctl applies it in sysinit, before any service, so a daemon that binds a random port at boot (avahi-daemon on Mint/Ubuntu Desktop: one v4 + one v6 legacy-unicast socket) can no longer land in the band. The lock unit itself starts late (it raced avahi on hollowsrv, 18.0 s vs 18.2 s). The file sorts LAST (`zz-`) so its value is the one boot keeps, and that value is the UNION of ours and what the other files give the key at boot (`boot_setting` with ours left out: an operator's sysctl.d file or /etc/sysctl.conf via 99-sysctl.conf); refresh rewrites it within a minute when they change. TRAP (review, Nov 20): an early-named file holding only our ranges wiped an operator's earlier reservation at boot; a test with a range ours already covered hid it, so the tests use 8000-8100. `TURN_LOCK_SYSCTL_FILE`/`TURN_LOCK_SYSCTL_DIRS` exist only for `test_turn_port_lock.sh`. `nftables.service` flushes the ruleset on restart AND reload: the unit is `PartOf=` + `ReloadPropagatedFrom=` it (ExecReload = apply), and `hollow-turn-port-lock-refresh.timer` runs `turn-port-lock.sh refresh` every minute (apply, logging only when the table or reservation was missing or differed; Requisite on the lock unit, so a stop stays stopped). Side effects: a Hollow app ON the relay box loses TURN (coturn's replies to its ephemeral port below the band are dropped; direct candidates still work), and any host service under coturn's uid is held to the same ports. A coturn unit of its own `Requires=` the lock (`coturn-port-lock.conf`, fails closed); NEVER on the Docker compose unit (a lock restart would `docker compose down` the stack, and dockerd restarts coturn anyway): under Docker the lock starts `Before=docker.service`. `check-host.sh` checks priority, rules, uid, ranges, addresses, the reservation, the timer, `no-tcp-relay`, that the boot-time sysctl.d value covers both ranges (`boot_setting`: last setting in systemd-sysctl's file order, /etc hiding same names; a FAIL names the file that wins when it is not ours), that only coturn or the forwarder listens in those ranges (a stray is named `<comm> (pid N) on <addr> and <addr>` with its fix, `sudo systemctl restart <unit>` from `/proc/<pid>/cgroup` (only a unit directly under /system.slice; a session process gets "restart <comm> (pid N)"), `sudo docker restart <name>` for a container, or a kernel socket such as WireGuard's; the pid is taken from the END of ss's users field, because a program's own name comes first and could carry a forged `pid=`), and that the check printed its final `done` line (a check that died part way is a FAIL). After loading the lock the setup restarts avahi-daemon (only it, only when one of its sockets sits in the band: `turn_lock_move_avahi`; mDNS discovery, harmless to restart); anything else is named by check-host, never restarted. Test: `relay-uws/test/test_turn_port_lock.sh` (root in a throwaway netns; ran in a privileged ubuntu:24.04 container on hollowvm).


### IPv6 (2026-07-05)

Relay serves dual-stack natively (uWS binds `[::]:443` by default). coturn listens on all system addresses both families (`listening-ip` pin removed; `external-ip` removed — public v4 is on-interface, no NAT). DNS: `relay.anonlisten.com` has A + AAAA (`2001:41d0:ab01::4:0:d`, the OVH DHCPv6-stable address). Client code is family-agnostic; libwebrtc gathers v6 ICE automatically. See memory `project_relay_ipv6`.

### PerSocketData (per-connection state)

Attached to every WebSocket via uWebSockets' templated user data. Fields:

| Field | Type | Description |
|-------|------|-------------|
| `peer_id` | `std::string` | Hex-encoded Ed25519 public key, set on auth |
| `authenticated` | `bool` | `false` until auth handshake completes |
| `auth_timer` | `us_timer_t*` | 10-second auth timeout timer, nulled after auth or on close |
| `license_key` | `std::string` | The license key this peer authenticated with (empty if license not required) |
| `is_guest` | `bool` | `true` if auth included `"guest": true` flag. Guests are invisible to members, rate-limited, room-capped |
| `ip_key` | `std::string` | Normalized `ip_limit_key` (v4 addr / v6 /64; stored for decrement on close, never logged) |
| `last_binary_activity` | `steady_clock::time_point` | Last 0x03 binary frame timestamp (for guest idle timeout) |
| `binary_frames_this_minute` | `uint32_t` | Guest rate limit counter (reset every 60s) |
| `minute_window_start` | `steady_clock::time_point` | Start of current rate limit window |
| `hidden`, `next_presence_pass`, `presence_pass_queued` | `bool`, `steady_clock::time_point`, `bool` | The device's rooms were told it left (session `inactive`, decision 6); when this socket's next presence pass may run and whether one waits (`presence_due`) |
| `fetch_rooms`, `grace_reads` | `unordered_set<string>`, `session::FetchReads` | A fetch socket's room slots (a leave takes one out), and the rooms it read its device's grace ring DMs for (kept past a leave, at most 64) |

### IpState (per-IP connection tracking)

In-memory only — never logged, never persisted (a restart gives every address a fresh window). Changed ONLY through `session_bounds.h`: `admit_socket` (`.open`: rate, then the cap, then the slot), `free_ip_slot` (`.close` and `release_ip_slot`), `sweep_rate_windows` (the 250 ms session tick).

| Field | Type | Description |
|-------|------|-------------|
| `active_count` | `uint32_t` | Currently open connections from this IP (a grace session's held slot counts) |
| `recent_connects` | `conn_rate::Window<30>` | The last admitted connects within 60 s, a fixed array (`src/conn_rate.h`) |

**Rate (0.14):** `IpState::rate` is a token bucket (`conn_rate::Gcra`) at the family's `CONN_RATE_*` with a burst of the open cap, replacing the 0.13 sliding window (10 a minute holding a socket, 30 holding none). A refusal (`1008 "rate_limit"`) takes nothing. The entry is NOT erased at `active_count == 0` while its window holds connects (before, close-then-open churn was never counted): it waits in `RelayState::ip_idle` (`conn_rate::IdleBook`), bounded at `conn_rate::MAX_IDLE` = 65,536 and fair (`fair_share.h`, share = the exact v4 address or v6 /48 of the key, no hash: the table holds the keys already); a full book forgets the least recently idled address of the heaviest block, which only lets that address in sooner. Measured worst case (every entry its own /48): about 61 MB at the bound, about 980 bytes per idle entry. Swept once the window ends. Tests: `test_conn_rate` (window, shares, book bound and expiry), `test_session_bounds` `test_rate_limit_idle_address`, `test_relay_live` `test_rate_limit_idle_address` (`RELAY_LIVE_ONLY=rate`).

**Rate exemption (`HOLLOW_CONN_RATE_EXEMPT`, `src/conn_rate_exempt.h`, 2026-10-09):** an operator's own addresses, comma/space separated, read from the ENVIRONMENT only (root-only `EnvironmentFile`, never `Environment=` or a flag, never in the repo/memory/logs). Entries normalize through `ip_limit_key` (v4, v4-mapped -> its v4, v6 -> its /64, or `addr/64`); anything else is ignored and counted, and so is an address no client connects from (0/8, 127/8, 224/4, 240/4 incl. broadcast, ::/64 incl. `::`/`::1`, ff00::/8; v4-mapped judged as its v4), since loopback behind a proxy on the box would exempt everybody. Only the loopback test build (`HOLLOW_RELAY_TEST_LOOPBACK`, `config.h` passes `allow_loopback`) keeps v4 loopback entries; a rejected entry is skipped, never fatal. A listed key skips ONLY the per-minute check in `.open` and keeps no window; `MAX_CONNS_PER_IP`/`admits`, fair share, auth, door rooms and every frame rule still apply. Startup prints only `[config] New-connection rate exemption: N address block(s), M entry(s) ignored`, and nothing when unset or empty; no per-connection line ever. No wire or snapshot change. Tests: `test_conn_rate_exempt` (parse + normalization) and `test_relay_live` `RELAY_LIVE_ONLY=rate|rate_exempt` (run_live.sh's third relay run, which also greps the log for the count line and for the absence of the address). Official box: Vitalik's address in `/etc/hollow-relay/relay.env`.

### PeerEntry (signaling registration)

Used for HTTP-based peer discovery (bootstrap):

| Field | Type | Description |
|-------|------|-------------|
| `peer_id` | `std::string` | Peer identity |
| `addresses` | `vector<string>` | Network addresses (up to 5) |
| `last_seen` | `uint64_t` | Unix timestamp of last registration |

### WsRoom

```cpp
struct WsRoom {
    std::unordered_map<std::string, SSLWebSocket*> peers;  // peer_id -> ws pointer
};
```

A room is a named group of connected WebSocket peers. Rooms are created implicitly on first join and destroyed when the last peer leaves. The key is the room code string (typically a hex-encoded server ID or DM channel ID).

### ServerStatsCache

Caches `/server-stats` JSON for 5 seconds to avoid re-reading `/proc` on every request:

`PUBLIC_STATS=off` (env, `.env` / `relay.env`, default on; `server_stats.h`; trimmed, any case, on/true/yes/1 and off/false/no/0, an unknown value = OFF) keeps only `mem_total_kb`, `bandwidth_cap_mbps` and `mem_used_kb` rounded down to whole percent of the total (an allowlist, so a field added later stays out); the 0.13 app then hides the online counter and the bandwidth bar. The official relay keeps the exact count (Vitalik, 10-22).

| Field | Type | Description |
|-------|------|-------------|
| `cached_json` | `string` | Pre-serialized JSON response |
| `fetched_at` | `steady_clock::time_point` | When cache was populated |
| `prev_rx_bytes` / `prev_tx_bytes` | `uint64_t` | Previous sample's network counters |
| `prev_sample_at` | `steady_clock::time_point` | When previous sample was taken |
| `rx_mbps` / `tx_mbps` | `double` | Calculated bandwidth rates |
| `has_prev` | `bool` | Whether a previous sample exists (false on first call) |

`is_fresh()` returns true if cache is less than 5 seconds old.

### RelayState (global server state)

| Field | Type | Description |
|-------|------|-------------|
| `signaling_rooms` | `unordered_map<string, vector<PeerEntry>>` | HTTP signaling: room_code -> registered peers |
| `ws_rooms` | `unordered_map<string, WsRoom>` | WebSocket rooms: room_code -> room with peer map |
| `peer_rooms` | `unordered_map<string, unordered_set<string>>` | Reverse index: peer_id -> set of room codes they're in |
| `peer_sockets` | `unordered_map<string, SSLWebSocket*>` | peer_id -> WebSocket pointer (for license kicks + online count) |
| `ip_states` | `unordered_map<string, IpState>` | Per-IP connection tracking (in-memory only, never logged) |
| `guest_sockets` | `unordered_set<SSLWebSocket*>` | All guest WebSocket pointers (for idle timeout iteration) |
| `license` | `LicenseState` | License key validation state |
| `stats_cache` | `ServerStatsCache` | Cached stats response |

`people_online(forwarder)` (state.h, logic in `online_people.h`, #150) is the `/server-stats`
`online_users` figure: PEOPLE, never sockets. It walks `peer_sockets` (at most once per 5 s stats
cache) and skips guests, the configured media forwarder (`--forwarder-peer-id`) and hidden sessions
(`PerSocketData::hidden`); fetch sockets and sessions in grace are not in `peer_sockets` at all. Each
remaining device counts under the identity whose `inbox:{M}` it owns, i.e. the roster fold counts it
(`PerSocketData::inbox_identity`, noted at the owning join and on resume, and re-checked against that
room's `owners` at count time, so a device the fold dropped stops counting as M at once). A device
the fold holds as a PENDING join (master-signed `pendings` entry plus its own consent, e.g. a
restored phone waiting out its 7 days) counts as M too, for counting only, never ownership: its
inbox join notes M and the held record's generation (`PerSocketData::pending_identity`/`pending_gen`,
also on the session for a resume); every change to M's held roster bumps `RosterBook::Held::gen`
(unique across records) and re-judges the notes of devices in the inbox (`renote_pending`); a noted
device outside the room lapses at the count by generation mismatch and counts as itself until its
next roster join. Only a roster for that very master folds (`RosterBook::show` refuses another
master's), so a stranger can merge nobody. A device that owns no inbox and is not pending counts as
itself; a socket logged in as a bare master key therefore lands on M's own id and never adds a
second person to M. Traps: a device in the moment between its login and its inbox join counts as its
own person (one 5 s read at most); a device the fold promotes to member after it joined (a matured
pending join) keeps its pending note, but one that never noted counts as its own person until its
next roster join (ownership is judged only on a join or resume, as before #150). With
`PUBLIC_STATS=off` nothing is counted at all. The count is an informational public
figure (audit C-RP-12, `PUBLIC_STATS=off` hides it); a stranger can still inflate it with throwaway
identities. Proven by `test_online_people` and live `RELAY_LIVE_ONLY=people` (run_live.sh variant
`people`, its own relay naming a forwarder).

### Backpressure

No soft backpressure limit — removed because it silently dropped CRDT sync messages and broke all offline-to-online flows. Hard limit (64 MB) is set via uWebSockets' `.maxBackpressure` in `setup_ws_handler()` as a safety net for dead connections.

### Type alias

```cpp
using SSLWebSocket = uWS::WebSocket<true, true, struct PerSocketData>;
```

`true, true` = SSL enabled, server-side. Third template param is the per-socket user data type.

---

## main.cpp — Entry Point

### Initialization sequence

1. **`sodium_init()`** — Initialize libsodium. Fatal exit on failure.
2. **`parse_args()`** — Parse CLI args into `Config` struct.
3. **Banner** — Print port and startup info to stderr.
4. **`RelayState` construction** — Default-constructed (all maps empty).
5. **License loading** — `state.license.load_from_file(config.keys_file)`. A missing file = an open relay ("No keys file, license system disabled"); a file that is there but does not read SHUTS the gate (`refuse_unread`, HOL-SEC-220), never opens it.
6. **Signal handlers** — `SIGINT` and `SIGTERM` set `should_shutdown` atomic bool.

### TLS setup

```cpp
auto app = uWS::SSLApp({
    .key_file_name = config.key_file.c_str(),
    .cert_file_name = config.cert_file.c_str(),
    .ssl_prefer_low_memory_usage = 1,
});
```

- `ssl_prefer_low_memory_usage = 1` enables `SSL_MODE_RELEASE_BUFFERS`, which releases read/write buffers when idle — critical for low per-connection memory (contributes to the 13.4 KB/conn figure).

### TLS session resumption

After app creation, the native `SSL_CTX*` is extracted and configured for server-side session caching:

```cpp
SSL_CTX_set_session_cache_mode(ssl_ctx, SSL_SESS_CACHE_SERVER);
SSL_CTX_sess_set_cache_size(ssl_ctx, 20000);
```

Reconnecting clients reuse cached TLS session keys for ~10x faster handshakes. Cache holds 20,000 sessions.

### Handler setup

- `setup_ws_handler(app, state)` — Registers the `/ws` WebSocket endpoint.
- `setup_http_handlers(app, state, config)` — Registers all HTTP routes.

### Listen and timers

On successful bind to `config.port`, three timers are created on the uWS event loop:

| Timer | Interval | Callback | Purpose |
|-------|----------|----------|---------|
| License reload | 30,000 ms | `s->license.try_reload(*s)` | Hot-reload `keys.json`, kick peers with revoked keys |
| Signaling cleanup | 120,000 ms | `cleanup_stale_signaling(*s)` | Remove HTTP signaling entries older than 180s |
| Guest idle | 60,000 ms | Iterate `guest_sockets`, close idle guests | Disconnect guests with >30 min no binary activity |
| Offline buffer sweep | 300,000 ms | `sweep_offline_buffer`, link codes, link guesses, reports save | TTL expiry of every RAM buffer |
| Shutdown check | 1,000 ms | Check `should_shutdown` atomic | Snapshot, then close timers + every socket (see below) |

Timer state pointers are stored via `us_timer_ext()`; the three periodic timers are also recorded in `g_shutdown.timers` so the shutdown tick can close them.

### main.cpp:cleanup_stale_signaling()

Iterates all `signaling_rooms`, removes `PeerEntry` records where `now - last_seen >= 180` seconds. Deletes empty rooms from the map.

### Graceful shutdown (rewritten 2026-09-07)

When `should_shutdown` is true (from SIGINT/SIGTERM), the 1 s shutdown tick, on the loop thread with every buffer intact (`drain::shutdown`):
0. The drain hint `{"type":"reconnect","after_ms":N}` to every live session's socket (see Resumable sessions).
0b. Every waiting DM wake and held channel push goes to the push workers, gaps and per-gap cap aside (`send_held_wakes(state, true)`, `wake_pace::Pace::stop`, `chan_pace::Pace::stop`): the tables are not snapshotted, so the next process would never send them. The queue turns to its stop shape first (`PushQueue::stop`: 16 workers instead of 4, 16,384 jobs a line instead of 4,096, each answer waited for 250 ms instead of 2 s, since the sidecar finishes a post whose caller left). DM wakes join the ordinary line, channel pushes the `last` line behind it; in each, address shares take turns.
1. `snapshot_to_fdstore(state)` (see `snapshot.cpp` below).
2. Closes the periodic timers and itself.
3. `app.close()`: the listen socket plus every connection (`us_socket_context_close` on the HTTP and WS contexts). Close handlers run `cleanup_peer` as usual; the snapshot was taken first because they mutate state.
4. `app.run()` returns, the push workers get up to `PUSH_DRAIN` (5 s) to post what is queued (`drain_pushes`, `PushQueue::drain`; no job starts after it gives up, the detached workers die with the process), reports are saved, the process exits. Every socket is closed by then, so those seconds are the deploy's outage: short beside systemd's 90 s stop timeout (the unit sets none) and Docker's 10 s. Measured 0.6 to 1.8 s with little held. **Best effort, exactly:** 16 workers at 250 ms each post about 300 pushes in the 5 s even if no endpoint answers, about 800 at 100 ms a push; past that, the pushes of the shares holding the most are lost, channel pushes before any DM wake. A push lost there is a missing notification only: the messages are in the snapshot and the next post pushes again. A wait held for a device that logged in under 60 s ago is not sent at the stop. Restart case `push: a wake held when the relay stops goes out as it stops` (a held DM wake and a held channel push).

Until 2026-09-30 step 4 hung whenever the push worker had started (any push since boot): the detached worker waits on a condition variable, `exit()` runs the static destructors, and glibc blocks forever destroying a condition variable that has a waiter. So every production restart after the first push was again a 90 s outage ending in SIGKILL (the snapshot, written first, survived). `push_queue.h` now never frees the worker's shared state; `test/test_push_queue.cpp` exits with the worker parked and `run_tests.sh` runs every test under `timeout 120`, so a hang fails. The fleet restart test missed it because the fleet has no phones, so nothing ever pushed.

Until 2026-09-07 step 3 closed only the listen socket. The timers (`fallthrough=0`, counted in `num_polls`) and every open socket kept `us_loop_run` alive, so every restart was a 90 s brownout for new connections ending in systemd's SIGKILL (`State 'stop-sigterm' timed out. Killing.`), and `reports.save_if_dirty()` after `run()` never ran.

Fatal: if the port bind fails, the process calls `exit(1)` immediately.

## snapshot.cpp / snapshot_codec.h / sd_fdstore.h — Restart persistence (2026-09-07)

Everything the relay holds is RAM. A service restart used to empty it: three days of offline DM frames, the topic rings, and every offline phone's push token (RAM-only, never erased on disconnect, re-sent only on app launch). Now the state that an OFFLINE peer cannot re-send rides systemd's file descriptor store across the restart. Memory `project_relay_restart_persistence` has the decisions; this is the shape.

**What is in the snapshot:** `offline_buffer` (room, frame, sender, age, is_image, is_channel, seq), `offline_optin`, `topic_buffers` (key, accepting, retention_secs, registered age, frames), `push_tokens`, `push_prefs`. Not: rooms and sockets, nickname and link-code claims (relay-scoped by design), push pacing (`dm_pace`, `channel_pace`: a restart starts every pace over, and the held wakes and pushes are sent at the stop instead, best effort, see Graceful shutdown), the two files. Since VERSION 9 also every resumable session, which carries its own rooms, subscriptions, nickname and link code (see Resumable sessions).

**`snapshot_codec.h`** (header-only, no uWS, unit test `test/test_snapshot_codec.cpp`): `snapshot::Data` plus `encode`/`decode`. Magic `HRSN`, `VERSION` (13 since 0.15, a15-relay: one presence byte per session record after the denylist, so a refusing relay resumes no 0.13 session; 12 since 0.14, t14-deny; the header comment lists what each version added), six counted sections (the sixth is the kill list, read only at version 2 or later; a version 1 snapshot decodes with an empty kill list, so a deploy keeps the live buffers), trailer `HRSE`; little-endian fixed-width ints, u32-length strings capped at 64 MB, flags must be 0/1, a count larger than the remaining bytes is refused. `decode` is all-or-nothing: any truncation, bad byte or a version outside the accepted range returns false and leaves the output untouched. Timestamps travel as AGES in seconds; the reader rebuilds `at = now - age`.

**`sd_fdstore.h`** (header-only): `store(fd, name)` sends `FDSTORE=1\nFDNAME=name` with the fd as SCM_RIGHTS over `NOTIFY_SOCKET` (abstract `@` paths handled); `remove(name)` sends `FDSTOREREMOVE=1`; `take(name)` parses `LISTEN_PID`/`LISTEN_FDS`/`LISTEN_FDNAMES`, marks every passed fd close-on-exec, closes the ones not taken, clears the variables. No libsystemd (its dev package is not on the box).

**`snapshot.cpp`:** `snapshot_to_fdstore` = capture → encode → `memfd_create` → write → `remove` (a stale entry would make the store refuse) → `store` → count-only log line. `restore_from_fdstore` (called in `main` before `listen`) = `take` → `remove` BEFORE parsing (a crashing reader cannot loop on the same snapshot) → `lseek(0)` (the store's dup shares the writer's offset) → read → decode → apply → `sweep_offline_buffer` (what aged out in the gap) → `enforce_buffer_budget` (new export of `evict_over_budget`). `apply` places frames first, then re-stamps the OfflineIndex in ascending old-seq order, DM and topic interleaved, and recomputes `buffer_total_bytes` and each ring's `bytes`.

**Unit requirements** (`deploy/hollow-relay.service` and the box): `NotifyAccess=main`, `FileDescriptorStoreMax=1` (without both systemd drops the datagram), `LimitCORE=0`. `FileDescriptorStorePreserve` stays at its default `restart`: the store survives restarts and is cleared on a full `stop`. Host: NO swap (a 2 GB swapfile was live until 2026-09-07) and apport disabled, because the heap and the memfd are ordinary pageable memory and a core dump is the heap on disk. Docker: no fd store, the handoff no-ops.

**Rules:** a new RAM registry an offline peer cannot re-send joins the codec (bump `VERSION`; an old snapshot is then discarded whole, which is intended). VERSION 12 (0.14, t14-deny) carries the operator denylist in force and the devices learned for its identities; a rollback from a v12 relay to a v11 binary (0.13) discards the whole snapshot on that restart, buffers, rings, sessions and push tokens included. VERSION 13 (0.15) adds each session's presence version; a rollback to a 0.14 binary likewise discards the whole v13 snapshot. Snapshot BEFORE `app.close()`. Log counts, never keys. Memory peak at shutdown ≈ 3x buffered bytes, at restore ≈ 2x; stream-encode from state before a multi-GB budget.

**Proof:** `scripts/fleet_relay_restart.ps1` (on the TEST relay box, `FLEET_RELAY_SSH` + `FLEET_RELAY`; two real instances; b closed, a sends a DM and a channel message and closes, relay restarted with nobody connected, b returns alone and sees both). Journal at that restart: `handed to the fd store: 6 DM frames in 2 queues, 4 topic frames in 2 rings, 2 opt-ins` and `restored ... 10 frames live after expiry`.

---

## Operator denylist (t14-deny, 0.14)

One operator file refuses server and meeting ids, master identities and network addresses; the gate rows are wiki `security_write_gates` §66 and the operator guide is `relay-uws/SELF_HOSTING.md`, "Blocking a server, an identity or an address". Shape:

- **File:** `--denylist-file` (systemd `/etc/hollow-relay/denylist.json` 0640 root:hollow-relay; Docker `keys/denylist.json` 0640 root:999 in the read-only `/keys` mount). `{"version":1,"servers":[...],"identities":[...],"networks":[...]}`, entries as strings or objects (`id`, `ip`; an opaque `ref` read past and kept nowhere). Read all or nothing by `deny::parse` (`src/deny_list.h`, pure, never throws). The setup writes a valid empty file once and never over an existing one.
- **Reload:** a 2 s timer compares `file_stamp` (ns mtime, size, inode, device) and applies the difference (`deny::take`: the list in force first, applied and judged only once the apply returns). Missing or unreadable keeps the list in force, at start too (the snapshot's list), with a loud line. Log lines carry counts only.
- **Refusals:** `.open` (network: `auth_failed network_denied`, 1008, no slot), `handle_auth` (listed master or learned device after the signature: `account_denied`), `handle_join` / lock_get / lock_put (`{"type":"room_denied","room":...}`, a counted stream frame), the three direct handlers' tops and `buffer_offline_msg` (no deposit, no wake). Room ids compare lower-cased (`is_valid_room_code` takes upper case).
- **Learning devices:** from the roster FOLD of a listed master's shown rosters (members and consented pending joins), in `inbox_owner_by_roster`, which returns a verdict and never closes; `handle_join` closes the showing socket only when its OWN device was learned and returns before touching any room. Learned devices stay until the entry goes (512 per identity, 262,144 in all).
- **On add:** `apply_denials` empties a server's room (members told `room_denied` once, sessions in grace in their ring), rings incl. `~join`, buffered copies; closes an identity's sockets, ends its grace sessions, drops its registrations, its queue and mailbox and every frame it sent; closes a network's sockets. A device learned later gets the same purge (`deny_settle` after the loop iteration, the frame walk in the next tick). The join lock record stays frozen; kill orders stay parked.
- **Operator tools:** `hollow-relay --check-denylist <path>`; `sudo hollow-relay-setup --deny check | add|remove <server|identity|network> <entry> [ref]`; `check-host.sh` checks owner, mode and that it reads. `/server-stats` names counts per kind only with `PUBLIC_DENY_COUNTS=on` (and public stats on).
- **Tests:** `test_deny_list`, `test_snapshot_codec` (v12), `fuzz_deny_list`, `run_live.sh` variant `deny` (`RELAY_LIVE_ONLY=deny`, file in `RELAY_LIVE_DENYLIST`, test-only `/deny-test` report), `run_restart.sh` (four relays: learned devices survive, an entry added while down drops the restored ring, an unreadable and a missing file at start keep the list).

---

## Hosting: accounts, sandbox, disk (2026-09-30, HOL-SEC-073..075)

Until session 19 the relay, the push sidecar and the forwarder ran as `ubuntu` (passwordless sudo), unsandboxed (9.2 UNSAFE), the relay binary in `~ubuntu/relay-uws/build` writable by the account running it, a certbot hook `chmod 644`-ing every private key, and the TURN secret and push tokens in `Environment=` (any local account reads those with `systemctl show`; a 0600 drop-in hides nothing). Now:

| Service | Account | Program | Settings / secrets | State | Exposure |
|---|---|---|---|---|---|
| hollow-relay | `hollow-relay` | `/usr/local/bin/hollow-relay` (root 0755) | `/etc/hollow-relay/` (0750 root:hollow-relay): `keys.json` 0640, `fullchain.pem` 0644, `privkey.pem` 0640, `relay.env` 0600 root (`TURN_SECRET`, `HOLLOW_PUSH_TOKEN`) | `/var/lib/hollow-relay` (reports) | 1.4 |
| hollow-push | `hollow-push` | `/opt/hollow-push` (root-owned copy of index.js, unifiedpush.js, node_modules) | `/etc/hollow-push/` (0700 root): `service-account.json` (via `LoadCredential=`, `FIREBASE_KEY_PATH=%d/...`), `push.env` (`PUSH_TOKEN`) | none | 1.2 |
| hollow-forwarder | `hollow-fwd` | `/usr/local/bin/hollow-forwarder` | `/etc/hollow-forwarder/forwarder.toml` 0640 root:hollow-fwd | `/var/lib/hollow-forwarder` (key; db = the Olm account only from 0.12, sessions in RAM, C-RP-07; no log file, the old `hollow_debug.log` -> `/dev/null` link is dead) | 1.1 |
| coturn (distro unit) | `turnserver` (in `ssl-cert`) | `/usr/bin/turnserver` | `/etc/turnserver.conf`, LE keys `0640 root:ssl-cert` | none | 1.2 (drop-in `coturn.service.d/hollow-sandbox.conf` = `deploy/coturn-sandbox.conf`) |

The units in the repo ARE the box's units (`deploy/hollow-relay.service`, `deploy/hollow-forwarder.service`, `push-sidecar/hollow-push.service`, no secrets in them). The relay keeps hot-reloading its certificate from its own copy: the certbot deploy hook is `deploy/renewal-hook.sh` (installed as `/etc/letsencrypt/renewal-hooks/deploy/hollow-relay.sh`), it rewrites the copy with those modes, sets the LE keys `0640 root:ssl-cert` and restarts coturn (which reads its cert only at start). The relay logs `TLS certificate reloaded` within 60 s.

**Deploy (relay):** scp sources to `~/relay-uws/`, build there as `ubuntu`, then `sudo install -m 0755 build/hollow-relay /usr/local/bin/hollow-relay && sudo systemctl restart hollow-relay`. NO `setcap` (the capability is ambient from the unit; a file capability plus the empty bounding set of another unit would refuse to exec). Push: copy the changed JS into `/opt/hollow-push` with `sudo install`, then restart. Forwarder: `sudo install` the binary, restart. After any change on the box: `sudo bash relay-uws/deploy/check-host.sh` must print only `ok`. Since session 34 it also checks the sidecar's `PUSH_TOKEN` (set, and equal to the relay's `HOLLOW_PUSH_TOKEN`), kdump and `/var/crash`, the `/etc/hollow-*` and `/var/lib/hollow-*` modes and owners, coturn's live config (`no-cli`, `log-file=/dev/null`, the peer lock against this host's own addresses, read through `/proc/PID/root` so a container's file counts) and stray `turn_*.log` files. The push unit carries `IPAddressDeny=` for every private range under `unifiedpush.js`'s guard (`IPAddressAllow=localhost` for the relay's calls and the 127.0.0.53 resolver; proven with transient units, the filter works without the BPF framework), and the guard also refuses this machine's own addresses (C-RP-13).

**Sandbox rules learned the hard way:**
- `SystemCallErrorNumber=EPERM`, never the default kill: a SIGSYS is an abnormal exit, which skips the snapshot and loses every buffer.
- No `ProcSubset=pid` on the relay: `/relay-status` reads `/proc/meminfo` and `/proc/net/dev`.
- No `MemoryDenyWriteExecute` for Node (V8 JIT). `AF_NETLINK` is needed by anything that resolves names or lists interfaces (Node, the forwarder, coturn).
- `PrivateUsers=yes` only where no privileged port is bound (a capability inside a user namespace does not reach the host's network namespace).
- The fd store handoff works unchanged: sd_notify over the read-only `/run`, `memfd_create` in `@system-service`, and a memfd written by the old process (even under another uid) is read by the new one through the passed descriptor. Proven by a canary unit on a local port (push token + DM frame handed and restored) before production.
- systemd 255 here has no BPF framework, so `SocketBindAllow`/`RestrictNetworkInterfaces` are unavailable.
- Scripts over SSH: `sudo cmp <(...)` fails (sudo closes the extra fds), and a glob like `/var/lib/x/*` typed as `ubuntu` expands to nothing inside a 0700 directory (the forwarder was down 40 s from exactly that). Wrap both in `sudo sh -c`.

**Disk:** the journal is volatile (1 h), and rsyslog drops `:programname, startswith, "hollow-"` plus `turnserver` (`/etc/rsyslog.d/00-hollow-privacy.conf`); the sidecar needs `SyslogIdentifier=hollow-push` or it logs as `node`. `ufw logging off` (blocked late packets of closed 443 connections carried real client addresses). `kernel.core_pattern=|/bin/false`, no swap. Old leaks were scrubbed on 2026-09-30.

**SSH:** `/etc/ssh/sshd_config.d/10-hollow.conf`: keys only, `AllowUsers ubuntu`, no root, no X11, `MaxAuthTries 3`. Change sshd only with a dead-man revert armed first (`systemd-run --on-active=240` that deletes the drop-in and reloads), prove a fresh login, then stop the timer.

**Removed 2026-09-30:** Xray (8443, closed in ufw), shadowsocks, HAProxy and every file of the July anti-censorship spike, including two stale private-key copies.

**Docker path:** relay container `read_only`, `cap_drop: [ALL]`, `no-new-privileges`, and `net.ipv4.ip_unprivileged_port_start=443` (no `setcap` in the image any more; under `no-new-privileges` a file capability is never granted). coturn needs `cap_add: [NET_BIND_SERVICE]` only because the coturn image marks `turnserver` with that file capability and the kernel refuses to exec it when the bounding set lacks it; `no-new-privileges` still keeps it from being granted (CapEff 0 verified). `coturn-start.sh` writes the TURN secret into a 0600 file in `$RUNTIME_DIRECTORY` or a `mktemp -d` and passes `-c`, never `--static-auth-secret` on the command line (visible in the host's `ps`). Proven on the Linux VM.

---

## crypto.cpp / crypto.h — Cryptographic Operations

### crypto.cpp:verify_ed25519()

Verifies an Ed25519 signature for WebSocket and HTTP authentication.

**Parameters:** `pubkey_b64` (base64-encoded protobuf-wrapped public key), `sig_b64` (base64 signature), `message` (plaintext message that was signed).

**Key format:** The public key is NOT raw 32 bytes. It's a 36-byte protobuf-wrapped key:
- Bytes 0-3: protobuf header `08 01 12 20` (Ed25519 key type tag + 32-byte length prefix)
- Bytes 4-35: raw Ed25519 public key (32 bytes)

This matches the key format used by Hollow's Rust `NativeKeypair` (libp2p-compatible protobuf encoding).

**Process:**
1. Base64-decode `pubkey_b64` into 36 bytes. Reject if length != 36.
2. Validate protobuf header bytes. Reject if wrong.
3. Extract 32-byte Ed25519 key from offset 4.
4. Base64-decode `sig_b64` into 64 bytes. Reject if length != 64.
5. Call `crypto_sign_verify_detached()` (libsodium). Return true on success.

Uses `sodium_base64_VARIANT_ORIGINAL` (standard base64, not URL-safe).

### crypto.cpp:hmac_sha1_base64()

Generates HMAC-SHA1 for TURN credential generation (coturn time-limited credentials protocol).

**Parameters:** `secret` (shared TURN secret), `message` (the username string `"expiry:hollow"`).

**Process:**
1. Compute HMAC-SHA1 using OpenSSL `HMAC()` with `EVP_sha1()`.
2. Base64-encode the 20-byte result using libsodium's `sodium_bin2base64()`.
3. Return the base64 string.

### crypto.cpp:hex_encode()

Converts binary data to lowercase hex string. Used to convert 32-byte binary room IDs from binary WebSocket frames into room code strings for map lookups.

### crypto.cpp:now_unix_secs()

Returns current Unix timestamp in seconds using `std::chrono::system_clock`. Used for timestamp validation, TURN credential expiry, and signaling entry staleness.

---

## reports.cpp / reports.h — User Reports (2026-07-07)

The ONE thing the relay persists about peers. Small, but since file v3 (0.14) not minimal: each report sits on disk beside its target and category, oldest first, so a copy of the file shows the order reports arrived in (never who filed one; the fingerprint is keyed).

**`ReportsState`** (member of `RelayState` as `state.reports`):

| Field | Type | Description |
|-------|------|-------------|
| `held` | `unordered_map<string, Held>` | hex `BLAKE2b(key = secret, reporter '\0' target '\0' category)` -> (target, category, n): one report per (reporter, target, category) |
| `carried` | `unordered_map<string, Held>` | `c:{target}:{category}` -> a count carried from a file this key cannot read (reboot, lost key, v1/v2 counts). Filled only by `load_from_file`, OUTSIDE the ledger, so no flood evicts one; past `MAX_CARRIED_BYTES` (64 MiB at `ENTRY_BYTES` each) the smallest counts go first |
| `ledger` | `FairShare<string>` | each held fingerprint charged to the reporter's `socket_share` at the constant `ENTRY_BYTES` (592, so string length never picks a victim); past `budget` (128 MiB) the heaviest share loses its least recently used entry and its count (0.14, b14-bounds) |
| `secret` | `unsigned char[32]` | Random relay secret in RAM only (0.13, AR-32): carried across a service restart in the memfd snapshot (codec v10 `report_key`), fresh after a reboot or under Docker; never on disk, never logged. A `<reports-file>.key` an older relay left is zeroed, synced and unlinked at load, never read |
| `counts` | `unordered_map<string, unordered_map<string, uint64_t>>` | target peer_id → category → count (the operator's view), always the sum of `held` and `carried` |
| `file_path` | `string` | From `--reports-file` (default `reports.json`; the official unit passes `/var/lib/hollow-relay/reports.json`, its StateDirectory) |
| `dirty` | `bool` | Set by `add()`; cleared on successful save |
| `file_is_ours` | `bool` | The file at `file_path` was read clean or written by this process, so a save may keep it as `.bak`; a damaged or foreign file never becomes the backup |
| `last_write_ms` / `last_write_bytes` / `writes_tried` | | The flush cadence's clock (monotonic ms) and the size of the last write tried |

- **WS command:** `{"type":"report","target":<peer_id>,"category":<cat>}` → `handle_report()` in ws_handler.cpp (beside `handle_set_offline_buffer`). Guest-guarded; `target` non-empty/≤128/≠self; category allow-list `ReportsState::is_category` (reports.h): `spam`, `harassment`, `illegal_content`, `impersonation`, and `blocked` (0.12.2, Apple 1.2: the count a client's block sends; same per-target count + keyed dedup, so the relay never holds anyone's block list). Unknown categories get no ack. Replies `{"type":"report_ack","target":..,"category":..}` even on dedup (idempotent from the client's view); relays before 0.14.4 send the bare `{"type":"report_ack"}`. A counted stream frame (default class in `relay_type_counts`), so a resumed session replays it. NO logging — reporter/target ids are user-identifying.
- **Persistence:** `save_if_dirty()` = nlohmann dump → `.tmp` (0600, fsync) → the file it replaces hard-linked to `.bak` (`keep_as_backup`, one rename, only when `file_is_ours`) → `rename()` (atomic). `flush_if_due(now)` on its own 1 s timer (main.cpp) writes a dirty table once the gap after the last write tried has passed: `flush_gap_ms(bytes)` = bytes at 512 KiB/s, clamped to 2 s..5 min, so a member filing reports at line rate (each save rewrites the whole file on the loop) costs at most that much disk and loop time, and a flood can only slow saves back to the old 5-min ceiling; a failing path retries on the same gap. Also after `app.run()` returns (shutdown). **Damaged file** (parse failure, wrong JSON shape): linked aside as `<file>.damaged-<unix secs>[-n]` (owner-only, never over an earlier copy; logged with the path only) WITHOUT unlinking it, then `<file>.bak` is loaded and written back over the main file (tmp + rename, no backup taken, `.bak` left as it was) before `load_from_file` returns, i.e. before listen. Trap: an earlier version only set `dirty`, so an exit before the first 1 s tick (failed listen `exit(1)`, SIGKILL, crash) left no main file, the next boot read Missing = reset and two saves later the good `.bak` was gone. A recovery write that fails leaves the damaged file in place (next boot recovers again) with `file_is_ours` false. With nothing to recover the damaged main is unlinked after its aside copy; a damaged `.bak` is kept aside and unlinked too. A MISSING main file (ENOENT; an unreadable one is not) is an operator's reset: never refilled from `.bak`, and `remove_reset_copies` unlinks `.bak`, `.bak.tmp` and `.tmp` so no copy keeps the reset table. check-host `report_copies` FAILS on any `reports*.damaged-*` and on a `.bak` without its main (deliberate: both are operator actions, neither exists on a clean box). A load that drops fingerprints (reboot, legacy salt) rewrites without a backup and unlinks `.bak`, so no copy keeps fingerprints no key here can read. All names live in the reports file's own directory (the unit's 0700 StateDirectory); `.damaged-*` copies stay until the operator removes them (only a disk fault or a hand edit makes one; check-host flags them). `load_from_file()` in main() AFTER `restore_from_fdstore` (the key rides the snapshot, so the file is judged against it); sets `file_path` even when the file is absent so the first save creates it.
- **Privacy invariant:** who-reported-whom never touches disk or logs; `keys` are KEYED since 2026-09-25 (`BLAKE2b(key = secret, reporter '\0' target '\0' category)`, the old unsalted sha256 let anyone holding the file confirm a guessed "A reported B"), so the file alone confirms nothing (the relay, holding the key, still can). The byte budget bounds RAM/disk; the old refusing cap (500k) is gone.
- **File format v3 (0.14):** `{"version":3,"salt_id":..,"reports":[[fingerprint,target,category,n],...] (oldest first),"counts":{...}}`. Carried counts are written first as `["c:{target}:{category}",target,category,n]`. Fingerprints under another `salt_id` (reboot, lost key) are dropped and their counts carried; a v2 file with the same salt keeps its `keys` for dedup (n 0) and carries its `counts`; v1 (unsalted) keys go, counts carried. Any drop rewrites the file at once. Consequence: a repeat of a pre-migration report counts once more. Tests: `relay-uws/test/test_reports.cpp` (g++, needs libsodium).
- **Restart persistence:** the key rides the memfd snapshot (v10), each fingerprint's share too (v11 `report_shares`, never a disk; own shares are not handed over); a reboot or a Docker restart starts a new key, so dedup starts over (counts kept). Rolling back to a v9 binary discards the whole v10 snapshot, and rolling back to a v10 binary (0.13) discards the whole v11 one, the report key included: every fingerprint is then dropped as under a reboot (counts carried), alongside the buffers, rings and sessions the snapshot held. `check-host.sh` fails on a `reports*.key` under `/var/lib/hollow-relay`.
- **Client path:** FFI `report_user_confirmed(target, category) -> bool` (the Report dialog; `report_user` = fire-and-forget, the block count) (api/network.rs) → `NodeCommand::ReportUser { reply }` → swarm arm → `WsCommand::ReportUser` → `send_command` json arm. One-shot: deliberately NOT cached in `track_room_change`, so never re-sent on reconnect. The swarm keeps every report sent in `report_acks::ReportAcks` (send order, 32 max, 60 s); `WsEvent::ReportAck` settles the report it names (a bare ack the oldest, block counts included so a bare ack never confirms a later report); `SessionLost` answers false to all. The FFI waits 10 s (`REPORT_ACK_WAIT`), then false: the dialog stays on the report step with `reportNotConfirmed` and the pick kept; a retry is safe (relay dedup). Harness `t7rb_*`, unit `report_acks::tests`, `a_report_ack_reaches_the_swarm_named_or_bare`, Dart `report_message_test` (320/375 px), `dialogs_batch1_test`.

## license.cpp / license.h — License Key System

### LicenseResult enum

| Value | Meaning |
|-------|---------|
| `Ok` | Key is valid and has been reserved for this peer |
| `NotRequired` | License system is disabled (`enabled = false`) |
| `InvalidKey` | Key not found in the valid key set |
| `KeyInUse` | Key is valid but already held by `MAX_DEVICES_PER_KEY` (5) other peer_ids |
| `KeyRequired` | License system is enabled but no key was provided |
| `Unreadable` | keys.json is there but has not read since boot: every login refused `keys_unreadable`, close 1013 (clients retry) |

### LicensePool / LicenseState structs

`LicensePool` (`license_pool.h`, header-only, pure, unit-tested by `test/test_license_pool.cpp`) holds the registry; `LicenseState` derives from it and adds the file. Since 2026-09-17 one key admits up to `MAX_DEVICES_PER_KEY = 5` DEVICES (peer ids) at once: a person's linked devices share one key (the linked device inherits it with the imported database) and the relay keeps a dead socket for up to its 45 s idle timeout, so a cap of one refused every second device and every reconnect that raced its own ghost (issue #86's surprise license prompt).

**A seat belongs to the SOCKET that took it (#153).** `validate(key, peer, token)` takes it (token = the socket pointer, `seat_token`), and the ONLY release is `release_seat(token)` at the top of the `.close` handler, run for every socket whatever ended it. A device counts once while ANY of its sockets holds a seat (full, fetch, guest, a superseded ghost, a session moving sockets), and gives the seat back with its last one. Two bugs this shape closed: (1) `handle_auth` judges the key BEFORE the cooldown (1013) and `settle_login` ip_limit (1008) refusals, which close with `authenticated == false`, so the old release in `cleanup_peer` never ran and the refused device kept a seat with no socket (a breaker-paused device for its whole pause); (2) a fresh relogin while the old socket lingered ran `cleanup_peer(ghost) -> go_offline -> release_key(P)` AFTER the successor's validate, so the live successor held no seat (a sixth device got in). Trap: never release a seat by peer id again, and never from `go_offline`/`cleanup_peer`: any refusal added to `handle_auth` later is covered only because the release is per socket in `.close`. Grace holds no seat (the session has no socket); a resume or a fresh login validates again; a restart starts with no seats (sockets do not survive it, holders are not in the snapshot). **The gate off and on (HOL-SEC-220):** a socket let in while the gate is off goes into `keyless` (no seat, out again at its close). A reload that turns the gate on closes every `keyless` socket (`license_key_required`, 1008 `license_required`, which ends its session) besides the holders of dropped keys; a reload that turns it off closes nobody and keeps `holders` as they were, so a seat taken before the gate went off stays while its key does and a key dropped meanwhile ends its sockets once the gate is back. Sessions in grace hold no seat, so `enter_grace` records the key the socket held a seat of in `Session::license_key` ("" = the gate let it in without one, unknown after a restore: a resume judges the key again anyway), and after every reload that reads `end_unlicensed_grace` (main.cpp's timer) ends each one `admits()` no longer covers, as on expiry. A full-key refusal counts `seats_full_refused` (`/server-stats` `license.seats_full`, only on a members-only relay, dropped with `PUBLIC_STATS=off`) and writes the operator's `[license]` line (`operator_note.h`, at most once a minute per kind, counts only; the cooldown and ip_limit refusals have `[breaker]` and `[limits]` lines of their own). Live proof: `run_live.sh` variant `license` (`live_license.inc`).

| Field | Type | Description |
|-------|------|-------------|
| `enabled` | `bool` | Whether license enforcement is active |
| `unread` | `bool` | keys.json did not read at boot: every login refused until a reload reads it (also sets `enabled`, so `/relay-status` says a key is needed) |
| `keys` | `unordered_set<string>` | Set of valid license key strings |
| `keyless` | `unordered_set<SeatToken>` | sockets let in while the gate was off; closed when it turns on |
| `holders` | `unordered_map<string, unordered_map<string, unordered_set<SeatToken>>>` | license_key -> peer_id -> the sockets holding its seat; a key's seats = its peer ids |
| `seats` | `unordered_map<SeatToken, pair<string, string>>` | socket -> (key, peer_id) it holds a seat for |
| `seats_full_refused` | `uint64_t` | logins refused `KeyInUse`, for `/server-stats` |
| `file_path` | `string` | Path to keys.json (saved for reload) |
| `last_mtime` | `time_t` | Last modification time of keys.json (for change detection) |

### keys.json format

```json
{
  "enabled": true,
  "keys": ["key1", "key2", "key3"]
}
```

### license.cpp:load_from_file()

Initial load on startup:
1. Take the file's stamp (`file_stamp.h`: mtime with nanoseconds, size, inode, device), then read it.
2. `parse_keys_file` (`license_pool.h`, never throws): a non-object, an `enabled` that is not a boolean or `keys` that is not a list read as nothing (HOL-SEC-203: `j.value("enabled", false)` on a string threw out of the reload timer and ended the relay with no snapshot). Missing fields: off, no keys; non-text keys skipped.
3. Log key count and enabled status to stderr.
4. Returns `false` if the file doesn't exist (an open relay) or doesn't read. A file that is THERE but does not read calls `refuse_unread()` and logs `[license] <path> is there but does not read: every login is refused until it does` (HOL-SEC-220: it used to leave the gate off, so a members-only relay with a typo ran open). check-host's "Access keys" check runs `hollow-relay --check-keys <path>` (exit 1 only for a file that is there and does not read; prints counts, never a key) and checks the relay account can read the file. Live variant `license_unread`.

### license.cpp:validate_key()

Called during WebSocket auth (`handle_auth()`):
1. If `unread`, return `Unreadable`. If `!enabled`, the socket goes into `keyless` and `NotRequired` is returned (all peers connect freely).
2. If no key provided (`key == nullptr || key->empty()`), return `KeyRequired`.
3. If key not in `keys` set, return `InvalidKey`.
4. If the key already has `MAX_DEVICES_PER_KEY` devices and this peer_id is not one of them, count `seats_full_refused` and return `KeyInUse`.
5. Otherwise this socket takes a seat for the peer_id (one seat per device, however many of its sockets hold it) and `Ok` is returned.

### license.cpp:release_seat()

Called at the top of the `.close` handler for EVERY socket, authenticated or refused after its key was judged. Drops that socket's seat; the device's seat goes with its last socket, and a key with no devices leaves no entry. A socket that holds nothing (or was kicked) changes nothing.

### license.cpp:try_reload()

Called every 30 seconds by the license reload timer:
1. Take the stamp; an unchanged one (or a missing file) returns. The stamp is kept whatever the outcome, so a broken file is judged once per change.
2. `reload_text`: a file that does not read changes nothing ("keeping the previous keys", or while `unread` "every login stays refused"); else `replace_keys()` swaps in `enabled` and `keys` and clears `unread`. Returns true only then; the timer callback in `main.cpp` (in try/catch) then runs `end_unlicensed_grace`.
3. **Active connection revocation:** with the new gate ON, `replace_keys` returns `Kicks{revoked, keyless}`: every SOCKET holding a dropped key (full, fetch and guest alike; before #153 only `peer_sockets`, so a fetch socket of a revoked key stayed), seats forgotten, and every socket the open gate let in. Each still-open one (`open_sockets`, not `closing`) gets `{"type":"auth_failed","error":"invalid_license_key"}` + `ws->end(1008, "license_revoked")`, or `license_key_required` + 1008 `license_required`; the 1008 ends its session. With the new gate OFF it returns nothing. Then every session in grace the new file does not admit ends. Live `license_revoked_key_closes_every_socket`, `license_gate_off_kicks_nobody`, `license_gate_on_ends_the_keyless`, and variant `license_grace` for sessions in grace (test builds keep graces at 5 s; `HOLLOW_RELAY_TEST_GRACE=120`, read only in test builds, makes them outlive a 30 s reload).

The 30-second reload cycle means key revocation takes at most 30 seconds to take effect on active connections.

---

## ws_handler.cpp / ws_handler.h — WebSocket Handler

### Constants

| Constant | Value | Description |
|----------|-------|-------------|
| `MAX_ROOMS_PER_PEER` | 2000 | Maximum rooms a single peer can join |

### ws_handler.cpp:setup_ws_handler() — WebSocket endpoint configuration

Registers the `/ws` endpoint with these settings:

| Setting | Value | Description |
|---------|-------|-------------|
| `.compression` | `uWS::DISABLED` | No per-message compression (content is already encrypted) |
| `.maxPayloadLength` | `64 * 1024 * 1024` (64 MB) | Maximum single message size. NEVER lower — ChannelSyncBatch can exceed 2 MB after MLS+base64. Silently kills connections if exceeded. |
| `.idleTimeout` | `45` seconds | Connection closed if no data (including pings) for 45 s; clients beat every 15 s (see Resumable sessions) |
| `.maxBackpressure` | `64 * 1024 * 1024` (64 MB) | Hard backpressure limit — uWS force-closes truly dead connections at this threshold |
| `.sendPingsAutomatically` | `true` | uWS sends WebSocket pings automatically |

### Connection lifecycle

#### .open handler

When a new WebSocket connects:
1. Initialize `rate_last_refill` to `now`.
2. Create a 10-second one-shot timer (`auth_timer`). If the peer hasn't authenticated within 10 seconds:
   - Detach `auth_timer` pointer from `PerSocketData` BEFORE calling `end()` (prevents double-free since `end()` triggers the close handler).
   - Send `{"type":"auth_failed","error":"Authentication failed"}`.
   - Close with code 1008 reason "auth_timeout".
   - Close the timer.

#### .message handler

1. If `!authenticated`: route to `handle_auth()`. First message MUST be auth.
2. If `TEXT` opcode: reject if >1 MB (silent drop). Route to `handle_text_message()`.
3. If `BINARY` opcode:
   - Dispatch on first byte:
     - `0x01` -> UNHANDLED (removed 2026-08; see below)
     - `0x02` -> `handle_binary_direct()` — peer-to-peer direct via NUL-delimited fields
     - `0x03` -> `handle_binary_msg()` — room broadcast via NUL-delimited room string
     - `0x04` -> `handle_binary_direct_msg()` — peer-to-peer direct via NUL-delimited fields
   - Unknown first bytes are silently ignored.

#### .drain handler

Empty (no-op).

#### .close handler

1. A socket carrying a live session: a 1008 close ends the session (`end_session`); any other close
   starts its grace (`enter_grace`, see Resumable sessions), which keeps the per-IP slot.
2. Otherwise the per-IP slot is given back (only if `ip_key` was set, i.e. the slot was taken).
3. If `auth_timer` is set, close it and null the pointer.
4. A fetch socket leaves only its own slots; a session-less authenticated socket that was not
   superseded calls `cleanup_peer()` to remove it from all rooms and notify peers.

### ws_handler.cpp:handle_auth() — Authentication

Authentication protocol (first message after WebSocket open):

**Expected JSON:**
```json
{
  "type": "auth",
  "peer_id": "<hex-encoded Ed25519 public key>",
  "public_key": "<base64-encoded protobuf-wrapped Ed25519 public key>",
  "timestamp": <unix_seconds>,
  "signature": "<base64-encoded Ed25519 signature>",
  "license_key": "<optional license key string>"
}
```

**Validation steps:**
1. Parse JSON. Reject on parse failure.
2. Check `type == "auth"`. Reject otherwise.
3. Validate `peer_id`, `public_key`, `signature` are non-empty. Reject if any missing.
4. `parse_auth_frame` refuses a frame without `"v":2` or `"v":3` (the 0.11 v1 frame). The timestamp is signed but never judged: the socket's one-use nonce is the freshness proof (since 0.12.1, issue #72: a device with a skewed clock logs in; the client signs relay time anyway).
5. **SECURITY — bind `peer_id` to `public_key`:** recompute the peer_id via `derive_peer_id(public_key)` (crypto.cpp) and reject any mismatch. A peer_id is an identity multihash that INLINES the Ed25519 public key, so it is a pure function of that key. Without this check, step 6 proves only that the sender holds the private half of the key they supplied — NOT that they own the peer_id they claim. Anyone could mint a throwaway keypair, sign an auth frame naming the victim's peer_id with it, and authenticate AS the victim; since a newer socket for an existing peer_id EVICTS the incumbent, that is a persistent remote deauth of any user (peer_ids are public — broadcast in `peer_joined` + member snapshots). Added 0.8.2 after an external report; the same check also guards both legacy HTTP register/unregister endpoints. **The derivation is duplicated in Rust and C++ and is pinned by matching known-answer tests** (`peer_id_derivation_known_answer` / `relay-uws/test/test_derive_peer_id.cpp`) — silent drift fails auth for EVERY client, so change both or neither.
6. Build the signed message: `auth_v2_message` / `auth_v3_message` over the relay's `auth_domain`, this socket's nonce (it must match, one attempt) and every flag.
7. Verify Ed25519 signature via `verify_ed25519()`. Reject if invalid.
7. Validate license key via `state.license.validate_key()`. Handle all `LicenseResult` cases:
   - `Ok` / `NotRequired`: continue.
   - `InvalidKey`: send `{"type":"auth_failed","error":"invalid_license_key"}`, close with "bad_license".
   - `KeyInUse`: send `{"type":"auth_failed","error":"license_key_in_use"}`, close with "bad_license" (the operator's once-a-minute `[license]` line).
   - `KeyRequired`: send `{"type":"auth_failed","error":"license_key_required"}`, close with "bad_license".
   - `Unreadable` (keys.json did not read at boot, HOL-SEC-220): `close_once(1013, "keys_unreadable")` with `{"type":"auth_failed","error":"keys_unreadable"}`; the client reads it as a plain refusal and retries.
   `data->license_key` keeps the key only when it took a seat (`Ok`), "" otherwise; `enter_grace` copies it into the session. The seat an `Ok` took is the socket's from here on: the cooldown and ip_limit refusals below give it back through `.close` (#153).
8. (0.15) Right after the denylist check, a FULL login without a session (auth v2, no `fetch`,
   no `guest`) from anyone but `--forwarder-peer-id` is an app before 0.12.1
   (`old_clients::login_is_old`): the device is marked in `old_clients::Book` (so the same
   phone's push fetch socket is refused at its join), then
   `{"type":"auth_failed","error":"client_outdated"}`, close `1008 client_outdated` via
   `close_once`. Refused AT the login so 0.12.0 (which resets its backoff on every successful
   login) climbs its 1 to 30 s ladder instead of looping. (0.16) A device the kill list holds a
   PROVEN destroy order for is marked but let in (`old_clients::old_login_refused`, the floor's
   `floor_refuses` below asks the same): kill signals go out only with an accepted login
   (`send_kill_signals`, ahead of any join refusal, whose close never drops them). Its first
   join without `pv:2` closes it as any old app's. An opaque deposit buys no login. Known cost: a
   0.12.0 app that turns its proven order away loops about once a second while the order waits
   (each accepted login resets its backoff, and its ack is queued behind the join that closes
   it); only its own phrase holder can cause that, and the per-address connection rate bounds it.
   (0.16) Then the client floor: `old_clients::login_below_floor` on the frame's `app` mark
   (none = 0.14); guests and the configured forwarder pass. Below it: close `1008
   client_outdated` with `auth_failed client_outdated` + `client_floor` for a marked app, or
   `auth_failed cooldown after_ms 86400000` for an unmarked one. A resume is judged here too,
   before the resume branch, so a refused resume leaves the session as it was.
9. (0.15) A resume of a session restored from a snapshot passes `old_clients::resume_is_old`
   first: unless its socket had joined with `pv:2` before the restart (`Session::restored_pv`,
   snapshot v13), it gets `resume_failed: "unknown"` and a fresh session, so its next join is
   judged.

**On success:**
1. Set `data->peer_id`, `data->authenticated = true`, `data->license_key`.
2. Cancel auth timeout timer.
3. Register peer in `state.peer_rooms[peer_id]` (empty room set) and `state.peer_sockets[peer_id]`.
4. Send `{"type":"auth_ok"}`.

All auth failures send `{"type":"auth_failed","error":"Authentication failed"}` (generic, no information leak) except license-specific errors which have distinct error strings. Close code is always 1008.

### ws_handler.cpp:is_valid_room_code()

Room code validation:
- Not empty, max 128 characters.
- Allowed characters: alphanumeric, `:`, `-`, `_`, `.`.

### ws_handler.cpp:send_json()

Helper: serializes `nlohmann::json` to string and sends as TEXT opcode. No backpressure check (used for control messages).

### ws_handler.cpp:send_to_peer()

The CRITICAL message delivery function. All routed messages go through this:

```cpp
ws->send(data, op);
```

No soft limit — sends unconditionally. `maxBackpressure` (64 MB) is the only safety net for dead connections. Previous soft limit (2 MB) silently dropped CRDT sync responses and broke all offline-to-online flows.

### ws_handler.cpp:handle_join() — Room join

**Input:** `{"type":"join","room":"<room_code>"}`

**Process:**
1. Validate room code via `is_valid_room_code()`.
2. Check peer hasn't exceeded `MAX_ROOMS_PER_PEER` (2000). Error if so.
3. Collect list of existing peer IDs in the room.
4. Add this peer to `ws_rooms[room].peers[peer_id]`.
5. Add room to `peer_rooms[peer_id]`.
6. Send `members` message to the joiner containing ALL peers (including self):
   ```json
   {"type":"members","room":"<room>","peers":["peer1","peer2","self"]}
   ```
7. Send `peer_joined` to every OTHER peer in the room — **but ONLY on a genuine join, not a redundant re-join (2026-07-09).** `handle_join` captures `already_present = ws_room.peers.find(peer_id) != end()` BEFORE the map insert; the `peer_joined` broadcast is gated `&& !already_present`. A client re-joins a room it never left (the PeerLeft "still listed → refreshing membership" path fires a JoinRoom per still-shared room); re-broadcasting `peer_joined` on those re-fires the other side's FULL discovery cascade (profile + key-exchange + sync), looping ~10x in seconds during a fresh friend handshake's room churn — which widened the DM/friend establishment races. The joiner still gets its `members` reply (step 6) for stale-membership reconciliation. **This is the ONLY relay change deployed in the 2026-07 establishment-bug fix pass** (byte-identical binary swap on the OG TLS relay). See `feedback_dm_friend_establishment_bugs_2026_07.md`.
   ```json
   {"type":"peer_joined","room":"<room>","peer_id":"<joiner>"}
   ```

Room creation is implicit — joining a room that doesn't exist creates it.

**Presence batching (0.14, `presence_batch.h`).** A socket whose first join says `pv:2` (every
0.14 client) learns other peers' joins and leaves as `{"type":"presence","room":..,"ev":["+id","-id",..]}`
frames instead of one `peer_joined`/`peer_left` each, so a mass join no longer costs the square of
the room size. Each room keeps a log of exactly the per-peer sequence (in order, never cancelled),
flushed after `WINDOW_MS` (100 ms), at `MAX_EVENTS` (256) per frame, or when all logs together pass
`TOTAL_BYTES` (32 MiB). `announce_door_change` is the ONE place a join or leave notice is made
(`test_presence_batch` guards it); a `fwd:` room is pairwise and never batched. A join that sends
`have:true` (the client holds a told view) from a batching, visible, on-screen socket gets the SHORT
answer `{"type":"members","room":..,"digest":..,"count":..}` (the `presence_view.h` digest) instead
of the list. A room leaves the table ONLY through `erase_room`, which also drops what its log put
in the subject table (else that table grows without bound); a session restored from a snapshot
that turns to batched presence is stamped in its rooms so no change reaches it twice. Client side:
`rust_networking` "Presence batches and the short members answer".

**The client floor (0.16, e16-a9, decision Dec 11).** From 0.15.1 every auth frame carries the
app's unsigned version mark `app` (`APP_VERSION`, e.g. `"0.15.1"`; `client_version::parse_app`
reads `M.m` or `M.m.p`, rank major*1000+minor, patch ignored). `Limits::client_floor`
(CLIENT_FLOOR, default 0.15, held to >= 0.14; 0 only from OLD_CLIENTS=admit with no
CLIENT_FLOOR) is the ONE value behind every refusal in `old_clients.h` (the pre-0.14 checks below
run whenever it is not 0) and behind the `client_floor` string every `auth_ok` and `resumed`
carries (`say_client_floor`; absent at floor 0). A login with no mark counts as 0.14 (0.14 and
0.15.0 are identical on the wire), so at the default floor 0.15.0 is refused with the 0.14 apps.
Unmarked refusals are worded as the breaker's day-long pause (`auth_failed cooldown`), which
0.14 and 0.15.0 wait out; a frame with any string `app` (misshapen too, `app_named`) hears
`client_outdated` and the floor, which a 0.16+ client turns into one update prompt and the 6 h
denial retry. A device the kill list holds a PROVEN destroy order for is let in below the floor
(`floor_refuses`), since a refused login never hears its kill signals. The client reads the
floor strictly (`relay_session::version_rank`) and storage-node sends need >= 0.15
(`blob_send::sends_allowed`). Vectors `test/client_floor_vectors.json` (both languages). Live:
the `floor` variant runs the default; the `refuse` variant holds CLIENT_FLOOR=0.14 because its
apps name no version, and so does the restart case's second relay.

**Apps before 0.14 are refused (0.15, `old_clients.h`, decision Nov 20).** Logins before 0.15.1
carry no version. Two marks do: a full login asks for a session (v3, since 0.12.1; only the media
forwarder logs in full without one, see handle_auth step 8), and every join a 0.14 app sends
says `pv:2` (since 0.14.0: `render_join` and, since 0.15, `ws_client::plain_join_text` for the
push fetch and the forwarder; a source guard `every_relay_join_says_pv2` keeps it so). Two 0.14
joins carry no `pv`: the push fetch socket's and the forwarder's join of its own `fwd:{self}`
room. `refuses_old_client`, ahead of `handle_join` in the `join` dispatch:
- `pv:2` (an unsigned number 2; `"2"` is no `pv:2`): passes, and clears the device's mark.
- a GUEST join is never judged and neither marks nor clears: no app logs in as a guest, the
  public-channel web viewer (anonlisten-sites `hollow/src/lib/ws.js`) does and joins without
  `pv`, and resets its delay on every `auth_ok`, so refusing it would loop every open tab.
- a full join without it, other than the forwarder's own room: the device is marked
  (`old_clients::Book`, keyed by `breaker_hash('o', peer)`, 65,536 entries on `FairShare`, the
  heaviest address share's oldest out first, RAM only, never snapshotted or logged), the socket
  gets the uncounted hint `{"type":"reconnect","after_ms":86400000,"breaker":true}` and closes
  `1008 client_outdated` via `close_once`. 1008 ends its session (the close handler), so nothing
  is held for it. 0.13 reads the hint as a breaker pause (capped at 24 h, `MAX_BREAKER_WAIT`)
  and tries again about once a day; 0.12.1/0.12.2 read it as a drain (capped at 30 s) and so
  try again about every 30 s for as long as they run; 0.12.0 is refused at the login and
  climbs its 1 to 30 s backoff (let in only while a proven destroy order waits for it). An app
  restart tries at once and is refused again.
- a fetch join without it: closed `1008 client_outdated` only for a marked device, else passes
  (a fetch socket alone shows no version). A 0.15 fetch join says `pv:2` and clears the mark.
  Trap: a phone marked while on 0.13 that auto-updates to 0.14 keeps its mark until its full
  app joins once (a 0.14 fetch join says no `pv`), so it gets no push until it is opened.
The refusal costs a hash and one table write; the join's plan was judged by the breaker before
it, and nothing is charged after the close. Floor 0 (`OLD_CLIENTS=admit` alone, conn_limits.h)
turns all of it off, which is why the single-frame presence path (`presence_v` 1) stays: an
admitted 0.13 app cannot read batches. Restored sessions: the snapshot (v13) carries each
session's `presence_v`, kept apart as `Session::restored_pv` (a restored session's own
`presence_v` stays 0 until its re-prove join, so the C4 log stamp still runs) and written back
while no join of the new process fixed one. A refusing relay resumes a restored session only
with `restored_pv == 2`; everything restored from a 0.14 relay's v12 snapshot carries 0, so
at the first 0.15 deploy every app logs in once afresh (`resume_failed`), and 0.13 sessions
never resume. Tests: unit `test_old_clients`, `test_conn_limits`, `test_snapshot_codec`,
`test_session_bounds`; live `refuse` variant (`live_old_clients.inc`,
`test_old_clients_refused`); restart `old_clients_restart` (fdstore_restart.py case
`old_clients`: an admitting relay hands over to a refusing one); every other variant and the
`hs_restart` case run `OLD_CLIENTS=admit` because their cases join the old way
(`test_old_clients_admitted` pins that).

### ws_handler.cpp:leave_room() — Room leave

Called explicitly via `{"type":"leave","room":"..."}` or implicitly on disconnect.

**Process:**
1. Remove peer from `ws_rooms[room].peers`.
2. If room is now empty, delete it from `ws_rooms`.
3. Remove room from `peer_rooms[peer_id]`.
4. If room still has peers, send `peer_left` to all remaining:
   ```json
   {"type":"peer_left","room":"<room>","peer_id":"<leaver>"}
   ```

**`suppress_peer_left` (2026-08-15).** `leave_room(state, peer, room, expected_ws,
suppress_peer_left)` — when true, step 4 is SKIPPED and `diag.ghost_left_suppressed`
increments instead. Passed `true` from exactly one call site: the `handle_auth`
supersede path, where a NEWER socket for the same `peer_id` is authenticating and
the "leaver" is demonstrably still present. Broadcasting a departure there is a lie
observers act on (it tore down live media branches after an app restart, which is
why the client and forwarder engine both carry presence-flap tolerance).

Two constraints that are easy to break:
- It must be an EXPLICIT flag: the supersede cleanup runs BEFORE
  `peer_sockets[peer_id]` is re-pointed at the new socket, so any "is there a newer
  socket?" inference is false there.
- The room slot is still ERASED — only the broadcast is withheld. A slot left
  pointing at a closed socket is a dangling pointer on every later fan-out; the
  successor's re-join restores presence via `peer_joined`.

Also fixed in `handle_auth` the same day: `peer_rooms[peer_id] = {}` was outside the
`!is_fetch` guard, so a fetch-mode auth wiped a connected full node's room set (its
close then never called `leave_room`, leaving room slots on a freed socket).

### ws_handler.cpp:handle_msg() — Room text broadcast

**Input:** `{"type":"msg","room":"<room>","data":"<payload>"}`

**Process:**
1. Find the room. Return silently if room doesn't exist.
2. Verify the sender is a member of the room. Return silently if not.
3. Broadcast to ALL other peers in the room:
   ```json
   {"type":"msg","room":"<room>","from":"<sender_peer_id>","data":"<payload>"}
   ```

The `data` field contains opaque encrypted content (MLS ciphertext, Olm ciphertext, plaintext HavenMessage JSON — the relay doesn't know or care).

### ws_handler.cpp:handle_direct() — Peer-to-peer text direct

**Input:** `{"type":"direct","room":"<room>","target":"<target_peer_id>","data":"<payload>"}`

**Process:**
1. Find the room. Return silently if not found.
2. Verify sender is in the room. Return silently if not.
3. Find target in the room. Return silently if not found.
4. Send to target only:
   ```json
   {"type":"direct","room":"<room>","from":"<sender_peer_id>","data":"<payload>"}
   ```

Used for: Olm key exchange (DMs), WebRTC signaling offers/answers, friend requests, direct sync probes.

### ws_handler.cpp:handle_text_message() — Text message dispatcher

Parses JSON and dispatches on `type` field:
- `"join"` -> `handle_join()`
- `"leave"` -> `leave_room()`
- `"msg"` -> `handle_msg()`
- `"direct"` -> `handle_direct()`
- `"check_peers"` -> inline handler: accepts `peers` (array of peer IDs), does O(1) hashmap lookups against `peer_sockets`, returns `{"type":"peer_status","online":[...],"active_rooms":[]}`. Used by the 60s client-side peer liveness timer for offline friend self-healing. Deliberately UNTHROTTLED: peer ids are high-entropy (not enumerable blind), the reply only restates what routing already exposes, and a cap would silently degrade the liveness check that heals offline-friend state. **The `rooms` probe was REMOVED 2026-08** (issue #46): it reported whether an arbitrary room code held any peers, and DM room codes are a deterministic function of the two master peer_ids — so anyone holding two peer_ids could ask the relay whether those two people were talking. `active_rooms` is now always `[]`; the field stays on the wire only because `ServerMsg::PeerStatus` needs it to deserialize on older clients (it is `#[serde(default)]` from 0.9.4). Never reintroduce a room-state lookup keyed on a caller-supplied room code.
- `"discover_peers"` -> inline handler: accepts `room`, returns `{"type":"discovered_peers","room":..}` with the digest and count of the visible peers (since 0.14 it never names an id; a socket outside the room gets `joined:false`). Replaces the HTTP `/bootstrap` poll for peer discovery so it rides the live WS connection instead of paying a fresh TLS handshake per request (which could stall under a WS frame burst on the single event loop). Cheap: one map lookup + bounded copy, no blocking I/O. Client side: `WsCommand::DiscoverPeers` / `WsEvent::DiscoveredPeers`. (Since 2026-07 this IS peer discovery — the client's HTTP signaling task was deleted; the relay keeps the HTTP endpoints for old clients.) **MEMBERS ONLY since 2026-08** (issue #46): the requester must be in the room. It previously answered for any room code, making it a roster dump — hand it a deterministic DM room code and it returned exactly who was in that DM. Clients only ever discover in rooms they have already joined (`active_room` + their own server ids), so the gate costs nothing legitimate. **0.13 (g13):** an ask with `"digest": true` is answered `{"peers":[],"digest":<u64>,"count":n}`, the tag sum (`presence_view.h`, SHA-256 of `"hollow-presence1\n" || id`, first 8 bytes LE) of exactly what `members` would name to this socket (`visible_peers`, the one filter of every roster), after any door grace that ran out is told; `{"joined":false}` when this socket does not hold the room's slot. Since 0.14 every ask gets that answer, flag or not: discovery never names an id (the pre-0.13 list and `LEGACY_CAP` window are gone; live `discover()` checks compare digests). **Dropped writes (g13):** a `write_raw` that uWS DROPs on a socket with a session sets `write_dead` (nothing more is written) and queues the socket in `dropped_writes`; `sweep_sessions` closes it on the next 250 ms tick (never inside a room loop: `enter_grace` erases from `r.peers`), abnormally, so the session enters grace and the client resumes from its own count. Its live test (`hs_dropped_write_writes_nothing_more`) runs against a relay started with `HOLLOW_RELAY_TEST_BACKPRESSURE=1048576` (read ONLY in `HOLLOW_RELAY_TEST_LOOPBACK` builds; production keeps 64 MiB, its binary does not even hold the variable's name), the `backpressure` run of `run_live.sh`: a 1 MiB buffer drains and takes a new frame inside one tick, which a 64 MiB one cannot, since `close()` discards what uWS still buffers. The live client calls `ERR_clear_error()` before every `SSL_*` call: OpenSSL's error queue is per thread, so one socket's stale EOF turned another socket's WANT_READ into SSL_ERROR_SSL (a sanitized-only false failure, g13).
- `"get_turn_credentials"` (2026-07) -> inline handler: HMAC-SHA1 time-limited TURN credentials over the AUTHENTICATED socket — same generation as HTTP `/turn-credentials` (username `{expiry}:hollow`, ttl 3600, 3 URIs) but guest sockets get `{"error":"auth required"}` and no open farmable endpoint is involved. Returns `{"type":"turn_credentials",username,password,ttl,uris[]}`. `setup_ws_handler`/`handle_text_message` now take `const Config&` for `turn_secret`. Client side: `WsCommand::GetTurnCredentials` on connect + 50-min refresh → `NetworkEvent::TurnCredentials` → Dart `iceConfigProvider`.
- `"subscribe"` -> `handle_subscribe()`

Unknown types are silently ignored. Invalid JSON is silently ignored.

### Binary message protocol

Binary messages use a type-byte prefix system for zero-copy routing. Four binary message types exist:

#### Type 0x01 — Binary room broadcast (hash-addressed) — REMOVED 2026-08

**Frame was:** `[0x01][32-byte room hash][payload]`

`handle_binary_broadcast()` is **gone**, and `0x01` is now an unhandled opcode.

It was the one binary handler that never checked room membership at all: it
hex-encoded the caller-supplied 32-byte room hash, looked the room up, and
forwarded the frame verbatim to every peer in it. Anyone authenticated who knew
a room code could therefore inject frames into a room they had never joined.

Nothing sent it. Server broadcasts moved to `0x03` (`handle_binary_msg`, which
is membership-gated) when room codes became NUL-delimited strings; the Rust
client emits only `0x02/0x03/0x04/0x07/0x08/0x09`. Reported publicly via a
semgrep sweep in issue #46. Do not reintroduce a hash-addressed broadcast
without a membership check.

#### Type 0x02 — Binary peer-to-peer direct

**Frame:** `[0x02][room_code\0][target_peer_id\0][payload]`

`handle_binary_direct()`:
1. Parse room code (from offset 1 to first NUL).
2. Parse target peer ID (from after first NUL to second NUL).
3. Extract payload (everything after second NUL).
4. **Rewrite the frame:** Replace the target peer ID with the sender's peer ID, so the receiver knows who sent it:
   ```
   Forwarded: [0x02][room_code\0][sender_peer_id\0][payload]
   ```
5. Route to the target peer only.

Used for: Olm-encrypted DM payloads, WebRTC binary signaling, file stream chunks.

#### Type 0x03 — Binary room broadcast (string-addressed)

**Frame:** `[0x03][room_code\0][payload]`

`handle_binary_msg()`:
1. Parse room code (from offset 1 to NUL).
2. Verify sender is in the room.
3. **Rewrite to type 0x05:** Build forwarded frame:
   ```
   Forwarded: [0x05][room_code\0][sender_peer_id\0][payload]
   ```
4. Broadcast to all other peers in the room.

The type change from 0x03 to 0x05 lets receivers distinguish "this is a forwarded broadcast" from "this is a client-originated broadcast." The sender's peer_id is injected by the relay (cannot be spoofed by the sender).

#### Type 0x04 — Binary peer-to-peer direct (string-addressed)

**Frame:** `[0x04][room_code\0][target_peer_id\0][payload]`

`handle_binary_direct_msg()`:
1. Parse room code (from offset 1 to first NUL).
2. Parse target peer ID.
3. Extract payload.
4. Verify sender is in the room.
5. Verify target is in the room.
6. **Rewrite to type 0x06:** Build forwarded frame:
   ```
   Forwarded: [0x06][room_code\0][sender_peer_id\0][payload]
   ```
7. Route to target peer only.

The type change from 0x04 to 0x06 lets receivers distinguish forwarded direct messages. Sender identity is relay-injected.

### Binary type byte summary

| Client sends | Relay forwards as | Mode | Room addressing |
|-------------|-------------------|------|-----------------|
| `0x01` | — (REMOVED, unhandled) | — | — |
| `0x02` | `0x02` (target->sender rewrite) | Direct | NUL-delimited string |
| `0x03` | `0x05` (type change + sender inject) | Broadcast | NUL-delimited string |
| `0x04` | `0x06` (type change + sender inject) | Direct | NUL-delimited string |
| `0x08` | `0x06` (same as 0x04) | Direct (image) | NUL-delimited string |
| `0x0A` | `0x05` (as 0x03; a prover's also reaches hidden sockets) | Public broadcast, sent only by pre-0.14.4 clients | NUL-delimited string |
| `0x0B` | `0x06` (as 0x04) | Quiet direct (x2-wakes, Dec 18): delivered like 0x04 to a device in the room, in grace or up and not joined; never parked for a device with no socket, never a push wake, ringed as `Kind::Other` (no hand-off to offline_buffer). A copy kept for a device that was up is tagged `BufferedMsg::quiet`: no unread sender for a held wake, no `taken` for a fetch, `Kind::Other` when replayed, never snapshotted. Clients send it only to a relay whose `auth_ok`/`resumed` says `quiet_direct` | NUL-delimited string |

Every surviving type rewrites the routing header to inject the AUTHENTICATED sender, so a client cannot forge who a frame came from at the relay layer. (The removed `0x01` was the one exception — it forwarded verbatim.) `0x08` is identical to `0x04` on the wire/forward path — the only difference is the offline buffer tags it `is_image` so it counts against the per-peer image cap (1) instead of the text cap (100). Used for offline inlined-image delivery (see Push notifications section).

### ws_handler.cpp — Binary rate limiting (REMOVED)

Previously used a token bucket algorithm (removed — broke reconnection bursts):
- Bucket capacity: 100 tokens.
- Refill rate: 20 tokens/second.
- Cost: 1 token per binary message.
- On each binary message, calculate elapsed time since last refill, add `elapsed * 20` tokens (capped at 100), then consume 1 token.
- If bucket is empty (0 tokens), the message is silently dropped (no error sent to client).

This limits binary messages to a burst of 100 + sustained 20/second. Text messages have a 1 MB size cap but are NOT rate-limited (text frames are only small JSON commands: join/leave/subscribe, and the reconnection burst is too heavy to cap without breaking sync).

### ws_handler.cpp:cleanup_peer() — Disconnect cleanup

Called from the close handler when an authenticated peer disconnects:
1. `state.peer_sockets.erase(peer_id)` — Remove from global socket map (the license seat is NOT released here: `.close` releases it per socket, #153).
2. Copy the peer's room set (since `leave_room` modifies it during iteration).
3. Call `leave_room()` for each room — removes peer from room, notifies remaining peers with `peer_left`, deletes empty rooms.
4. `state.peer_rooms.erase(peer_id)` — Remove reverse index.

---

## http_handlers.cpp / http_handlers.h — HTTP Endpoints

### Constants

| Constant | Value | Description |
|----------|-------|-------------|
| `MAX_PEERS_PER_ROOM` | 50 | Max signaling peers per room |
| `MAX_ADDRS_PER_PEER` | 5 | Max addresses per peer registration |
| `STALE_THRESHOLD_SECS` | 180 | Entries older than 3 min are stale |
| `TIMESTAMP_SKEW_SECS` | 60 | Max clock skew for signed requests |
| `MAX_BOOTSTRAP_PEERS` | 10 | Max peers returned by bootstrap |

### CORS

All HTTP responses include:
```
Access-Control-Allow-Origin: *
Content-Type: application/json
```

A global OPTIONS handler at `/*` responds with:
```
Access-Control-Allow-Origin: *
Access-Control-Allow-Methods: GET, POST, OPTIONS
Access-Control-Allow-Headers: Content-Type
```

### POST /register — Peer registration (signaling)

**Request body:**
```json
{
  "room_code": "<string, max 64 chars>",
  "peer_id": "<string>",
  "addresses": ["addr1", "addr2"],
  "timestamp": <unix_seconds>,
  "public_key": "<base64 protobuf Ed25519 public key>",
  "signature": "<base64 Ed25519 signature>"
}
```

**Signed message format:** `"hollow-register:" + room_code + ":" + peer_id + ":" + addresses_joined + ":" + timestamp`

Where `addresses_joined` is comma-separated (e.g., `"addr1,addr2"`).

**Process:**
1. Validate `room_code` (non-empty, max 64), `addresses` (non-empty), `peer_id`, `public_key`, `signature`.
2. Check timestamp skew (<= 60s).
3. Truncate addresses to 5 entries.
4. Verify Ed25519 signature.
5. Clean stale entries (>= 180s old) from the room.
6. Upsert: if peer already registered, update addresses and timestamp. If new:
   - If room is full (>= 50 peers), evict the oldest entry.
   - Add new entry.
7. Return `{"ok":true,"peers_in_room":<count>}`.

**Error responses:** 400 for validation, 403 for timestamp skew or bad signature.

Uses `res->onData()` streaming pattern for POST body (uWebSockets doesn't buffer POST bodies by default).

### POST /unregister — Peer unregistration (signaling)

**Request body:**
```json
{
  "room_code": "<string>",
  "peer_id": "<string>",
  "timestamp": <unix_seconds>,
  "public_key": "<base64 key>",
  "signature": "<base64 signature>"
}
```

**Signed message format:** `"hollow-unregister:" + room_code + ":" + peer_id + ":" + timestamp`

**Process:**
1. Validate fields, check timestamp, verify signature (same as register).
2. Find the room in `signaling_rooms`.
3. Remove the entry with matching `peer_id`.
4. If the room is now empty, delete it.
5. Return `{"ok":true}`.

### GET /bootstrap/:room_code — Peer discovery

**URL parameter:** `room_code` (max 64 chars).

**Process:**
1. Look up room in `signaling_rooms`.
2. If not found, return `{"peers":[]}`.
3. Iterate entries, skip stale ones (>= 180s old).
4. Return up to `MAX_BOOTSTRAP_PEERS` (10) entries:
   ```json
   {"peers":[{"peer_id":"...","addresses":["..."]}]}
   ```

No authentication required — room codes are unguessable (derived from server/channel IDs).

### GET /health — Health check

Returns: `{"status":"ok","service":"hollow-signaling"}`

No authentication, no state access. Used for uptime monitoring.

### GET /turn-credentials — REMOVED 2026-08

**This route is gone.** It handed valid time-limited TURN credentials to any
unauthenticated caller, so the TURN service was farmable by anyone for free
relay bandwidth against the per-IP daily budget (issue #46). Credentials are
issued ONLY over the authenticated non-guest WebSocket
(`"get_turn_credentials"`), which has been the client path since 0.7.1
(2026-07-03). Do not add an HTTP variant back: there is no caller identity at
the HTTP layer to bind a credential to. `setup_http_handlers` still takes a
`const Config&` (now unused) so the signature stays stable.

The generation itself (unchanged, now WS-only):
1. If `config.turn_secret` is empty, return 503 `{"error":"TURN not configured"}`.
2. Calculate expiry: `now + 3600` (1 hour TTL).
3. Build username: `"<expiry>:hollow"` (coturn time-limited format).
4. Compute password: `HMAC-SHA1(turn_secret, username)` base64-encoded. HMAC-SHA1
   is REQUIRED here by the coturn/TURN REST API spec — semgrep flags it as a
   weak hash, but it cannot be changed unilaterally without breaking TURN auth.
5. Return:
   ```json
   {
     "username": "1714876800:hollow",
     "password": "<base64 HMAC>",
     "ttl": 3600,
     "uris": [
       "turn:relay.anonlisten.com:3478",
       "turn:relay.anonlisten.com:3478?transport=tcp",
       "turns:relay.anonlisten.com:5349"
     ]
   }
   ```

The three TURN URIs cover: UDP (fastest), TCP fallback, and TLS-wrapped (for restrictive networks). The Dart client MUST split these into separate `IceServer` entries due to flutter_webrtc's native `CreateIceServers` limitations.

**The host comes from `--domain`, via `turn_uris()` in `src/turn_uris.h` (0.11.1).** It was a hardcoded `relay.anonlisten.com` string literal until then, so every self-hosted relay handed its own clients the official host's TURN server, which rejects them: TURN had never once worked off relay.anonlisten.com. `turn_host()` strips a trailing `:port` (the WSS port is not the TURN port) while keeping IPv6 brackets, and leaves a bare IPv6 literal alone. Unit tested in `test/test_turn_uris.cpp`.

### GET /server-stats — Server statistics

Returns real-time server resource utilization. Cached for 5 seconds.

**Data sources (Linux-specific):**
- `/proc/meminfo` — `MemTotal` and `MemAvailable` (in KB).
- `/proc/net/dev` — Network interface `ens16` (OVH VPS interface name) rx/tx byte counters.

**Bandwidth calculation:**
- Compares current byte counters with previous sample.
- Calculates Mbps: `(delta_bytes * 8) / (elapsed_seconds * 1,000,000)`.
- Skips calculation if elapsed < 0.5s (uses previous values).

**Response:**
```json
{
  "mem_total_kb": 8167352,
  "mem_used_kb": 1234567,
  "rx_mbps": 12.34,
  "tx_mbps": 5.67,
  "bandwidth_cap_mbps": 1000,
  "online_users": 42
}
```

A members-only relay (keys.json `enabled`) adds `"license": {"seats_full": N}`, the logins refused because every device seat of their key was taken (a count, never which key; #153).

`bandwidth_cap_mbps` comes from the fair-share shaper's settings (`HOLLOW_CAKE_MBIT` in `/etc/hollow-relay/cake.env`, `deploy/hollow-cake.service`, 950 on the official box) and is omitted when the shaper is off or unset; the app then falls back to 1000. `online_users` is the number of PEOPLE online (`RelayState::people_online`, see RelayState above): distinct identities with a device on screen, never guests, hidden sessions or the media forwarder.

### GET /relay-status — Relay status for client bootstrap

**Response:**
```json
{
  "license_required": true,
  "version": "0.14.0",
  "turn": true,
  "forwarder": true
}
```

The Dart client checks this endpoint on startup. If `license_required` is true and the user hasn't cached a key, the app shows the license key input dialog.

`version` is `HOLLOW_RELAY_VERSION` in `src/version.h`; it read `"0.1.0"` from the day the endpoint was written until 0.11.1, and reads `"0.14.0"` since 0.14 (so 0.14 owners stop seeing the old-relay note, which keys on it). `turn` is `!turn_secret.empty()` and `forwarder` is `!forwarder_peer_id.empty()`, so both report what this relay is CONFIGURED with, not whether coturn or the forwarder process is actually alive. That is the honest signal the app has: a self-hoster who runs without coturn is told to leave `TURN_SECRET` empty so the two agree. `setup_http_handlers` takes `const Config&` for exactly this (the parameter existed unused before).

---

## Build System (CMakeLists.txt)

uSockets' TLS layer builds ONLY through `src/usockets_ssl.c` (the shared TLS read repair, 2026-10-31): it #includes the pristine `uSockets/src/crypto/openssl.c` and wraps write, shutdown and adopt so a write inside a full-buffer read never wipes the reader's pending input or leaves `ssl_socket` on a freed socket. `main.cpp` references the link mark `hollow_tls_read_repair` (an unrepaired build fails to link), the relay logs `TLS layer: hollow-tls-read-repair 2` at start, and `deploy/check-host.sh` fails without it. `test/run_tests.sh` pins the sha256 of uSockets' `openssl.c` and `context.c`: a submodule bump fails until someone re-checks the repair. A manual deploy copies `src/*.c` and `CMakeLists.txt` too.

**C++20**, C11 for uSockets.

**Dependencies (linked):**
- `uSockets` — Built as a static library from vendored source with `LIBUS_USE_OPENSSL`.
- `ssl` + `crypto` — OpenSSL for TLS and HMAC.
- `sodium` — libsodium for Ed25519 verification and base64. Shared by default; `-DHOLLOW_STATIC_SODIUM=ON` links `libsodium.a` (`find_library`, fails the configure without it). Only the signed release build turns it on (`scripts/build_relay_binaries.sh`, both machines, after a fresh `apt-get update` refusing a builder image whose `libsodium-dev` is older than the archive's candidate or than `SODIUM_FLOOR` = 1.0.18-1ubuntu0.22.04.1, the CVE-2025-69277 fix, or whose candidate only dpkg's status file offers; `dpkg -S` ties the linked `libsodium.a` to that package; a stale image = build with `--clean`, which now skips the layer cache), so one 22.04-built relay runs where only another soname exists (26.10: `libsodium.so.26`, #153). Trap: a libsodium fix then reaches self-hosters only through a relay release, never through apt. Measured (Nov 22): static adds 214 KB to the x86_64 relay (1.93 -> 2.14 MB stripped) and 131 KB on aarch64; PIE, BIND_NOW, RELRO, NX stack, stack protector and the dynamic symbol table (no sodium export) unchanged; the x86_64 binary loses its IBT/SHSTK property note because two of libsodium's asm objects (`salsa20_xmm6-asm`, `sandy2x`) carry none, which also left `libsodium.so.23` unmarked, so the process was never CET-eligible before either. Source builds (setup, Docker, the VPS deploy, test boxes) keep the system's shared one. Notices for what the release relay links in (libsodium ISC + its BSD-2-clause/CC0/public-domain parts, uWebSockets/uSockets Apache-2.0 with the Kuhn UTF-8 check credit, any_invocable MIT from `MoveOnlyFunction.h` (compiled on g++ 11), nlohmann JSON MIT) live in `deploy/THIRD_PARTY_NOTICES.txt`; the forwarder's (every crate of `cargo tree -e normal,build` for both Linux targets, plus SQLCipher, AWS-LC and ring license files) are written at build time from `rust/hollow_core/about_forwarder.{toml,hbs}` into `setup/deploy/THIRD_PARTY_NOTICES_FORWARDER.txt` (about 550 KB; a clone never has it). Both ride the setup copy (`setup/deploy/`; the tarball root may hold only the programs and VERSION, or older setups refuse it; 1 MiB a file), are checked by the build (`--check-notices`, `--check-covers`), and the setup installs both beside the programs in `/usr/local/lib/hollow-relay/` from the verified download (`native.sh` `RELEASE_NOTICES`), so a first install that keeps an older clone's copy still has them.
- `z` — zlib (uWebSockets dependency, even though compression is disabled for the WS endpoint).
- `pthread` — Threading.

**uSockets eventing:** Compiles `epoll_kqueue.c`, `gcd.c`, and `libuv.c` — the correct backend is selected at compile time based on the platform. On Linux (production), epoll is used.

**Source files compiled:**
- `main.cpp`, `crypto.cpp`, `license.cpp`, `http_handlers.cpp`, `ws_handler.cpp`

**Include paths:**
- `uWebSockets/src` — uWebSockets headers
- `uSockets/src` — uSockets headers
- `src` — Project headers (including vendored `json.hpp`)

---

## BENCHMARK.md — Performance Data

### Test environment

OVH VPS: 4 vCPU, 8 GB RAM, Ubuntu. Relay is single-threaded epoll.

### Test methodology

Custom Rust stress test tool (`bench/stress_test/`):
- Each connection: open TLS WebSocket, authenticate with unique Ed25519 keypair, hold idle.
  Since 0.15 every bench tool (`stress_test`, `room_bench`, `scale_probe`) logs in v3 with a
  new session and joins with `pv:2`; `scale_probe --presence v1` still joins as 0.13 did and
  `run_scale_probe.sh` then starts its relay with `OLD_CLIENTS=admit`.
- Ramp: batches of 500, 100 concurrent TLS handshakes.
- Measurement: relay process RSS via `ps -o rss=` at 5-second intervals.
- Client uses `rustls` with shared `ClientConfig` (~28 KB/conn client-side vs ~700 KB with OpenSSL).

### Key results

- **13.4 KB per connection** (stabilized from 15k to 44.6k, perfectly linear).
- **44,600 simultaneous connections** — bottleneck was client-side port exhaustion, NOT relay capacity.
- **0 connection failures, 0 drops.**
- **Single-threaded** — all 44.6k connections on one epoll thread.

### Capacity estimates

| VPS RAM | Max Connections |
|---------|-----------------|
| 8 GB | ~572,000 |
| 12 GB | ~878,000 |
| 16 GB | ~1,183,000 |

Based on 13.4 KB/conn with ~200 MB reserved for OS + relay baseline.

### Memory progression

RSS grows linearly: 45 MB at 1k connections -> 614 MB at 44.6k. No memory cliffs, fragmentation, or degradation.

### System tuning for high connection counts

```bash
net.ipv4.tcp_max_syn_backlog = 8192
net.core.somaxconn = 65535
net.ipv4.ip_local_port_range = "1024 65535"
ulimit -n 500000
```

---

## Message flow: complete path of a chat message

1. Sender's Rust `node/` encrypts the message with MLS and sends a binary frame: `[0x03][server_id\0][MLS ciphertext]`.
2. Rust `ws_client.rs` sends this over the WSS connection to `relay.anonlisten.com:443/ws`.
3. Relay's `.message` handler receives it as `BINARY` opcode.
4. First byte is `0x03` -> `handle_binary_msg()`.
6. The NUL-delimited room code (server ID) is read from offset 1.
7. The room is looked up in `ws_rooms`, and the SENDER must be a member of it.
8. The frame is rebuilt as `0x05` with the authenticated sender injected, then forwarded via `send_to_peer()` to every other peer in the room.
9. `send_to_peer()` checks each recipient's `getBufferedAmount()` < 2 MB soft limit.
10. Each recipient's Rust `ws_client.rs` receives the binary frame, strips the type byte and room hash, decrypts with MLS.

---

## Self-hosting: the guided setup, Docker, by hand

`relay-uws/SELF_HOSTING.md` is THE user guide (rewritten 2026-10-23 around the installer: what a relay is + island rule, choose setup, address, prepare, the setup screen by screen, adopt, path A Docker / path B systemd by hand, optional parts, connect, check, day to day, troubleshooting, reference, operator changelog). Memory `project_relay_installer_plan`.

**The installer** (`relay-uws/install.sh` + `deploy/lib/{common,ui,preflight,questions,address,ssh_keys,native,docker,manage,host,adopt,release_feed}.sh`): whiptail (plain fallback `--plain`, answer files `--answers`, `--dry-run`), Ubuntu 22.04+ / Debian 12+ on x86_64/aarch64 only (`os_supported`; box-tested on Ubuntu 22.04, 24.04, 25.10, 26.04, 26.10 and Debian 12, 13 via `run_systemd_tests.sh all`), derivatives judged by their BASE (`hollow_os_base` in `lib/host.sh`: ID_LIKE (space or tab separated) must name ubuntu/debian AND `UBUNTU_CODENAME`/`DEBIAN_CODENAME` must map to a RELEASED version (no testing codenames); a set `UBUNTU_CODENAME` decides alone, an unknown one is refused, Debian decides only when it is empty; #148). Trap: anything built from `$ID`/`VERSION_CODENAME` breaks on Mint (`linuxmint`/`wilma`), so Docker's repo uses the base id+codename and harden-host adds the base security archive (`52hollow-base-security`), since a derivative's own unattended-upgrades origin (`Linuxmint:wilma-security`) matches no update; harden-host warns and check-host (`check_base_security`) FAILs when that pattern is missing or no apt source serves the archive (`hollow_base_security_served`, read from `apt-cache policy`); uninstall removes the drop-in (`base_security_remove`) and says so. Flow: preflight (`preflight_run`: OS, RAM >= 450 MB, public IPv4, NAT/CGNAT, 443/80, clock) -> mode (native recommended / docker) -> binaries (prebuilt from the signed `relay.json` feed, or source; docker always source) -> address (DuckDNS / IP / domain; DNS checked before certbot) -> TURN, push (native only, docker always), forwarder, members-only, grace -> SSH question -> plan screen -> apply -> confirmed-key SSH switch -> 80x24 summary screens. No Let's Encrypt email (LE keeps none; an old `email=` is ignored). **New Ubuntu traps (#153):** 25.10+ ship uutils coreutils (`coreutils-from-uutils`; 25.10/26.04 keep GNU `cp`/`mv`/`rm`/`df` (25.10 also `chmod`/`chown`), 26.10 "stonking" is uutils for all of them) and sudo-rs. uutils `df` takes no `-m`, so `disk_free_mb` reads `df -P -k` (GNU, uutils and busybox alike); every coreutils form the setup uses is pinned in `test/installer/coreutils_tests.sh` (answers, not just exit codes; uutils 0.2.2's `cp -a --parents` on a link changes the copied target's mode, harmless only because 25.10 keeps GNU `cp`). 26.10 offers only `libsodium26` (`libsodium.so.26`) and `libssl4` beside `libssl3t64`, so the 22.04-built ready-made relay of 0.14.2 and older (`libsodium.so.23`) cannot start there; from 0.14.3 the release relay links libsodium statically (`HOLLOW_STATIC_SODIUM`, `PREBUILT_NEEDS` names no libsodium, so `--check-needed` refuses a release relay that links it shared) and the whole signed pair runs on 26.10 (box `FRESH_ONLY=official`). For the older relays: the setup never installs a substitute, picks library packages by exact soname (`LIB_PACKAGES`), judges the official `PREBUILT_NEEDS` (and the forwarder's own `FORWARDER_NEEDS`) before the download and the download itself with `ldd` after it. Where only the relay's libraries are missing and a forwarder is wanted (26.10: the signed forwarder needs only `libcrypto.so.3`, which `libssl3t64` still serves), it installs the signed forwarder and builds ONLY the relay (`programs_mixed`, minutes): only from a git clone whose relay TREES are exactly the release commit's (`mixed_possible`: `git rev-parse HEAD:<p>` == `$FEED_COMMIT:<p>` for `RELAY_SOURCE_PARTS` = relay-uws/CMakeLists.txt, src, uWebSockets, uSockets; a submodule's checkout must be its gitlink commit; `git status` of those paths empty incl. untracked and ignored files; the feed names the "Release" commit and the tag is the later "Publish" commit, so trees are compared, never commits; git read-only via `repo_git`: no index write as root, no fsmonitor, safe.directory for the clone and its submodules; no git, no clone, no or an absent feed commit = no mixed, MIXED_WHY says which), `BUILT_FROM` = `mixed` + what the relay was built from, VERSION stays the release's exact marker (`hollow_feed_installed` refuses any extra line), `ensure_programs` counts mixed as the ready-made choice (else every settings change re-downloads and rebuilds), and the menu's update from the installed copy (no relay sources) stops with nothing installed and says to run the update from the clone at the new tag; a later release whose relay runs installs whole (`BUILT_FROM` back to `prebuilt`). Otherwise it builds everything from source (an update stops, nothing installed); the relay builds from source against OpenSSL 4 and libsodium 1.0.20. The pre-download judgement of this setup's `PREBUILT_NEEDS` from the apt lists only WARNS (`PREBUILT_LIBS_DOUBT`, ask_binaries + status + Go back to signed screens): a later release may link to other libraries, so only `prebuilt_libs_ready` on the download decides. check-host "Programs" fails a relay or forwarder that cannot load a library; a settings run (`ensure_programs`, programs present) gets back only that exact soname's package (`programs_libs_heal`) or stops with the check-host advice, never fetching programs outside an update (no EXPECT_VERSION, no rollback snapshot there). "Go back to signed releases" (`SIGNED_ONLY`) installs the release or nothing, never a surprise rebuild; a copy without relay sources says so once (`prebuilt_to_source`). check-host's SSH section fails closed: no `sshd -T` output, or a PermitRootLogin value it does not know, fails, and every `sshd -T` reader lowers OpenSSH 10.5's CamelCase keywords via `hollow_sshd_t` (HOL-SEC-226). More 26.10 traps: OpenSSH 10.5 prints `sshd -T` keywords as sshd_config spells them (`PasswordAuthentication yes`), so every reader goes through `hollow_sshd_t` (lib/host.sh, lower-cases the keyword) or the same awk in check-host (a lower-case grep read passwords as OFF); cargo leaves `target/release/<bin>` as a second hard link of `deps/<bin>-<hash>`, which `plain_file` (one name, owner) rightly refuses, so `take_build_output` has the BUILD account copy each output into `$BUILD_DIR/out` and root stages only that copy (before the fix every forwarder source build stopped at the very end; `$BUILD_DIR/target` stays, so a rebuild reuses cargo's work); uutils `sleep`/`false` are one multicall program that goes by its name (tests copy `gnusleep`); Ubuntu 26.04+'s `sudo-common` ships `/etc/sudoers` 0644, which sudo-rs reads and `visudo-rs -c` refuses whole, so tests check sudoers files one at a time (`visudo -cf`); the whole setup runs under `set -euo pipefail`, so a `[ test ] && cmd` at the end of a brace group in a pipe ends the run silently. On 26.04 an apt upgrade the build's packages pull in (libc6, systemd) makes PID1 re-execute, and a transient unit asked for meanwhile fails ("Message recipient disconnected from message bus"), so `source_build_into` first waits with `builder_ready` until a trivial unit as the build account runs. `follow_remove` stops a look the timer started (`hollow-address-follow.service`) and idles `hollow-addr` before `userdel`, which refuses an account with a running probe (seen on 25.10: the account outlived an uninstall). Box-test traps (not product): colima and Docker Desktop cannot reach a container's address from the host, so the "from outside the box" SSH check runs from a sibling container; Python on OpenSSL 4 (26.10) refuses a test server certificate without an authority key id, and curl on OpenSSL 4 no longer trusts a self-signed leaf as its own anchor (the Docker take-over boxes sign theirs with a box CA, `box_leaf`); Ubuntu 22.04's `ssh.socket` is `Accept=yes` (the 24.04-style socket test is for 22.10+) and its systemd package runs systemd-resolved; a socket-started sshd (24.04) has no `/run/sshd` yet, so `sshd -T` fails until the first login. Native layout = the official box's: accounts `hollow-relay`/`hollow-turn`/`hollow-push`/`hollow-fwd`/`hollow-ddns`(/`hollow-build`), programs in `/usr/local/bin`, settings `/etc/hollow-*`, state `/var/lib/hollow-relay` + `/var/lib/hollow-forwarder`, its own copy in `/usr/local/lib/hollow-relay/installer` (units + certbot hooks call scripts there), linked as `/usr/local/sbin/hollow-relay-setup`; answers (no secrets) in `/etc/hollow-relay/install.conf`, whose presence makes a re-run the status menu (`manage_main`: update/downgrade/rebuild, change a setting, keys, SSH off, add another computer's SSH key, check, uninstall). Docker mode runs a root-owned copy in `/opt/hollow-relay-docker`, project `hollow-relay`. Certbot: distro for names, snap or a venv of hash-pinned wheels from `deploy/certbot-requirements.txt` (`/opt/hollow-certbot`
+ the sandboxed `hollow-certbot-renew.timer`; regenerate the file with uv, its header says how; an
older unpinned venv is made again, `check-host.sh` "Certificate renewal" checks the unit, HOL-SEC-199) for IP certs. That unit writes only its `ReadWritePaths`, so SELF_HOSTING.md's storage box step adds the drop-in `hollow-certbot-renew.service.d/hollow-blobd.conf` where the unit exists; an update never touches it, and `adopt_native_stage`'s drop-in sweep must keep leaving this unit out. SSH: only key logins that begin AFTER the prompt count, each confirmed by the person (journal lines from root's sshd only), 10-minute undo timer, drop-in `/etc/ssh/sshd_config.d/10-hollow-relay.conf`. Suites: `relay-uws/test/installer/` (Linux bash only; macOS bash 3.2 fails on empty arrays).

**Adopt** (`deploy/lib/adopt.sh`): a relay this setup did not install (a `hollow-relay` unit not written by install.sh, or a compose project from `*/relay-uws`) is shown, then taken over (keeps address, cert + renewal, keys, reports + key, TURN secret, push token, forwarder identity; backup + rollback in `/root/hollow-relay-adopt-*`; Docker stays Docker; always hardens) or left alone (hardening offered, `--no-firewall` option). An interrupted take over is detected first (`adopt_interrupted`). The old services still run during a take over, so the backup is copied and restored through checked descriptors (`fd_plain`, `plain_copy`, `land_file`: one open, judged through `/proc/self/fd`, never a name read twice; HOL-SEC-196), and the stage carries the old report counts and forwarder identity only from the backup's own copy of a file root or the old service's account owned (HOL-SEC-197); uninstall names the backup (it holds the old relay's secrets) and deletes it zeroed on a yes (`remove_backup` in answer files, HOL-SEC-198). Since 0.14 a relay on release programs also offers "Rebuild from this copy" (kept as the choice), a clone older than the running relay asks before it rebuilds, "Go back to signed releases" undoes a source build, the change menu can leave the Let's Encrypt staging service, a token file may name `DUCKDNS_TOKEN=`, CAKE fair share is set up on self-hosted relays (a setup copy without the CAKE unit never goes live) and `--deny` runs without a terminal.

**Docker by hand** (`relay-uws/docker-compose.yml`, ONE `.env`): services `certbot-init` (one-shot, host net, `deploy/certbot/issue.sh`; everything waits on `service_completed_successfully`, so a failed issuance stops `docker compose up`), `certbot-renew` (`renew-loop.sh`, 12 h), `duckdns` (updater, exits 0 without a DuckDNS name), `relay` (journald logging, curl healthcheck, keys dir mounted read-only), `push` (shares the relay's netns, always runs, UnifiedPush only), `coturn` (`profiles: [turn]`, `user: 65999:65999, `CERT_DIR=/certs/turn``), `forwarder` (`profiles: [forwarder]`, host net, UDP 40000-40199, `fwd-data` volume). Forwarder id: `docker compose run --rm --no-deps forwarder --print-peer-id` (reads the stored id, never mints; start the stack once first) into `FORWARDER_PEER_ID`. No boot unit needed: `restart: unless-stopped` survives a reboot (proven); `deploy/hollow-relay-docker-compose.service` is obsolete.

Cert modes from `RELAY_HOST` (`cert_mode()` in `deploy/certbot/lib.sh`): `.duckdns.org` + token = DNS-01 via the DuckDNS TXT API (no port 80; on the host the token comes from `/etc/hollow-duckdns/duckdns.env`, so renewals work without the installer's environment), IP literal = `--standalone --ip-address --preferred-profile shortlived` (6-day, certbot 5.3+), else standalone http-01. `--cert-name relay` pins the lineage; a port in `RELAY_HOST` is refused; `OWN_CERT_DIR` bypasses certbot. `issue.sh` deletes the lineage on a staging<->live switch or an address change, and re-points the renewal method when the address MODE changed (`certbot reconfigure`, `--force-renewal` on certbot < 2.3).

Traps kept from the September bring-up:
- coturn's `--log-file=/dev/null` without `--simple-log` creates a real `/dev/null_<date>.log`; both flags are mandatory.
- The relay container runs as uid/gid 999, so certbot's copies are chowned 999:999; coturn (uid 65999, own account so the TURN port lock holds no host account) gets its own copy in `turn/` (0700, key 0600, 65999). Docker coturn reloads a renewed pair WITHOUT a restart: `coturn-start.sh` stays its parent when `CERT_WATCH_SECS` is set (compose sets 30; the native unit never does, so there it still `exec`s), sums the pair each look and sends SIGUSR2 once a changed pair reads the same twice (coturn 4.18 `reload_ssl_certs`; a bad pair keeps the old context), so calls stay up; `docker kill -s USR2 hollow-relay-coturn-1` forces it. An installer update/rebuild with new sources force-recreates `certbot-renew` + `duckdns` (else they keep a bind mount of the deleted `deploy/certbot` and every renewal fails until a reboot) (`install_pair()` writes `.new` then renames, so the reload check never sees half a file).
- Keys mount a DIRECTORY (`./keys:/keys:ro`), never the file: a single-file bind mount pins the inode, and an editor's write-and-rename silently stops the 30 s hot reload.
- No fd store under compose (systemd owns the compose client, not the relay), so every relay container restart empties the buffers, rings, push tokens and kill list; core dumps are barred by `ulimits: core: 0`, not `LimitCORE=`.
- The relay binary is TLS-only (`uWS::SSLApp`); there is no plain mode.

`deploy/harden-host.sh` = the production host setup (ufw logging off, volatile journald + rsyslog drop of `hollow-*`/turnserver, no swap, no core dumps, NTP, fail2ban, unattended-upgrades; key-only SSH only when the invoking user has `authorized_keys`, or `--no-ssh` when the installer runs its own flow; `--http/--turn/--forwarder` make the firewall exact, `--no-firewall`, `--print`). `deploy/check-host.sh` audits accounts, secrets, key modes, sandbox scores, disk and SSH, and changes nothing. Its Public address lines come from `address-follow.sh check`, which also judges the relay name's AAAA record (`check_v6`, #153): no record (NXDOMAIN or NODATA) = ok (IPv4 only is fine); a lookup with no verdict (SERVFAIL, timeout, probe not run: `resolve` sets `DNS_FAILED`, `address-probe.py` tells resolvectl's "not found"/"does not have any RR" from failures) = skip, never "IPv4 only"; every address held here (a `dadfailed` one is not, `own_addrs`), equal to the follower's `turn_public_ipv6`, or where `pin_proves` (NPTv6, a cloud's 1:1 mapping) = ok plus the outside test (`curl -6 -m 10 https://NAME/health` from another network); one beside a global address of ANOTHER /64 here (stale prefix) = FAIL naming both; anything else (ULA only, same /64) = skip with the outside test. Looked up exactly like the follower (this machine's DNS asked as DNS, never a third-party resolver, HOL-SEC-214); `DNS_STATE` keeps its meaning, so the follower and the A check are unchanged. Clients with the #153 fix race v6/v4 (`node/happy_eyeballs.rs`).

**The address follower (HOL-SEC-214, Nov 20 2026, `deploy/address-follow.sh` + `deploy/address-probe.py`, `hollow-address-follow.service` + `.timer`, 5 min, OnBootSec 3 min):** before it, `PUBLIC_IP` (turn.env -> `--external-ip` + `--allowed-peer-ip`), the lock's `TURN_PEERS` and `forwarder.toml` `public_ip` were written once at install, so a home relay on DuckDNS or its own dynamic domain kept handing out (and allowing as a TURN peer) an address it no longer had. Installed by `follow_apply` (native AND docker, after `conf_save`; apt_install python3) only when `address-follow.sh wanted <address> <turn> <forwarder> <public_ip> <fixed>`: duckdns|domain, TURN or forwarder on, not a typed LAN address; else `follow_remove` (units + `hollow-addr` gone; uninstall and adopt rollback too). **Keys:** the follower writes ONLY install.conf `turn_public_ip`/`turn_public_ipv6` (empty = the setup's answer applies); `public_ip` stays the setup's answer (DuckDNS `DUCKDNS_IP`, the setup's DNS checks); `turn_public_ip()`/`turn_public_ipv6()` in manage.sh feed every renderer (render_turn_env, render_forwarder_toml, turn_lock_peers, docker_env); `ask_public_ip`/`adopt_public_ip` clear them. (A first version wrote the LAN address into `public_ip` on a drop, so the next DuckDNS update waited for DNS to show a LAN address: reviewer finding 1.) **DNS:** `address-probe.py dns` = `resolvectl query --cache=no --synthesize=no --zone=no --protocol=dns` (only `--synthesize=no` keeps /etc/hosts out, `--cache=no` alone does not; `--search=no` with `-t` fails "Invalid flags parameter" on systemd 255) when `/run/systemd/resolve/io.systemd.Resolve` exists, else its own UDP (TCP on TC) query to resolv.conf's nameservers (127.0.0.53/54 skipped, then resolved's upstream list); NO DoH, no getent (Vitalik Nov 20: no third-party DNS; `/etc/hosts` `127.0.1.1 fqdn` and Pi-hole overrides were the trap). The setup's `dns_a` uses the same probe. Any non-public address in an answer = DNS_STATE private = counts for nothing; check-host prints `skip`, never FAIL. **Take:** candidate (first 4) on an interface, else (TURN on ONLY: a forwarder-only relay takes nothing but an interface address, since the pin alone passes a 443 passthrough; second review finding 5, option C, option A = forwarder-signed UDP probe for 0.15 in HOL-SEC-214.md) `pin_proves` (curl `--pinnedpubkey` of the SPKI 127.0.0.1:443 serves, `-k`, `--noproxy '*'`, `timeout 8`) AND with TURN on `turn_proves` (root runs `address-probe.py turn-cred <turn.env or .env>` = REST user `<exp>:hollow-address-follow` + base64 HMAC-SHA1; hollow-addr runs `address-probe.py turn <cand> 3478` with them in its env: Allocate, 401 realm+nonce, signed Allocate, ONLY a 0x0103/0x0113 response whose MI verifies with `hmac.compare_digest`, then Refresh lifetime 0; source port bound in 49152-65535 because the TURN port lock lets coturn answer this host's own addresses only on relay ports). **Drop (v4 -> LAN address):** `stale_look`, a RAM window (w4_start/looks/set/cur in /run/hollow-address/state): every look >= 1800 s and >= 6 looks: current on no interface, pin to it fails (rc 2 = local relay silent = reset), same sorted public set without it, LAN on an interface and != current, `duckdns_agrees` (DuckDNS + not fixed: `/run/hollow-duckdns/seen` from the updater's `verbose=true` answer, <= 900 s old, public, != current, in the set); for a domain (no DuckDNS cross-check) a failed pin counts only when `loop4=yes` (a pin to its own current address worked since boot: a steady-state look pins until one works, a pin-proven take sets it), else NO drop ever, check-host FAILs naming both (second review: behind a router without NAT loopback the pin always fails, so the drop rested on DNS alone); anything else resets. v6: held -> keep; proven AAAA -> take; pin silent for the same window -> drop. A drop never re-takes on DNS alone. `duckdns_point_now` waits for the address DuckDNS SAW (verbose) when nothing is pinned, so an update after an ISP change completes, but when `ask_public_ip` measured the address in THIS run (`PUBLIC_IP_MEASURED=1`) a different seen address dies naming both (two ways out of the network = an unproven TURN address). `dns_points_at` returns 2 at once when every answer is non-public (split-horizon router/Pi-hole): `address_check` and `duckdns_point_now` say the public record can't be checked from here (`dns_lan_note`) and go on; the certificate step judges. check-host prints ONE skip line on such a network ("the follower can't follow a new public address on this network") and no follows-ok line. **Writes:** setup.lock (`flock -n` fd 8) only around `apply_files`, install.conf sha re-checked under it; install.conf FIRST then lock union (+ reload; a failed write or reload = coturn's settings untouched this look) -> turn.env/.env (+ `docker compose up -d --no-deps --no-build coturn forwarder`, DOCKER_CONFIG in the runtime dir) -> forwarder.toml -> lock exact ONLY when the look's every write/restart/reload worked and `/run/hollow-address/pending` is empty. `rewrite` with `OWES=<coturn|forwarder|compose|lock>` adds that word to `pending` BEFORE the rename (no note = no rename); each look retries every owed word (`restart_owed`: `restart` if the unit is failed, else `try-restart`) and deletes it only on success; check-host FAILs each owed word; `follow_remove` deletes /run/hollow-address. (Second review finding 1: the old code shrank the lock after a failed or killed restart and never retried, so coturn kept `--allowed-peer-ip=<old>` with the lock no longer covering it.) `rewrite` temp via `trap drop_tmp EXIT`, `sweep_temps` of `*.follow.??????` under the lock. Every look also converges files to install.conf (hand edits go back). Traps: coturn's alternate port is listening+1 (3479) and TLS 5350, so a second test TURN server on 3479 breaks the real one; a test that restarts coturn often hits systemd's start limit; rate limit 600 s masks drop mutants unless the test stamps `last_change`. Tests: `test/installer/address_follow_box_test.sh` (fake_dns.py on 127.0.0.1 as the box's resolver; s_server far ends + coturn/echo/wrong-secret TURN behind nft DNAT sets), `adopt_box_test.sh` docker (`follow_docker_check`: the real unit against a real Docker stack) and rollback/docker-rollback (`follower_gone`).

**check-host "Service accounts" and sudo (#153, Nov 20 2026):** a service account fails if `sudo -l -U` (run under `LC_ALL=C`: a translated sudo never prints "may run", which once passed the check on any non-English locale) lists any rule, EXCEPT exactly `(root) NOPASSWD: <tool>` for Linux Mint's five stock all-users tools (`MINT_SUDO_TOOLS`: mint-refresh-cache, mintUpdate/dpkg_lock_check.sh, mintUpdate/synaptic-workaround.py from mintupdate 5.8.8.1/6.1.5.1; mintdrivers-remove-live-media, mintdrivers-load-broadcom-modules from mintdrivers), and only when the unit has `NoNewPrivileges=yes` (sudo cannot raise such a process at all). Both sudo views must agree: the short list line for line, and every `sudo -ll` entry exactly RunAsUsers root + Options !authenticate + only those commands; any Command-specific defaults, any unknown field, no long view, a wildcard, ALL, arguments or another run-as fail. A FAIL names the offending rules and their files (`Sudoers entry: <file>` from sudo >= 1.9.15; sudo 1.9.9 on Mint 21 names none, so `sudoers_files_for` scans /etc/sudoers + sudoers.d for user specs naming ALL, the account, its uid or its groups). Review round (Nov 20): sudo's answer must hold "may run the following commands" or "is not allowed to run sudo", anything else (requiretty's refusal, no output) FAILS as unreadable; a non-blank line after the -ll header outside an entry (LDAP/SSSD role) is not Mint's; the account's matching Defaults fail on setenv, !env_reset, !secure_path, env_keep/env_check/env_file/restricted_env_file, runchroot, runcwd or a non-stock secure_path (sudo-rs lists no defaults, so then every Defaults line of the sudoers files counts); each allowed tool and its directory must not be writable by the account (`account_writes`, nearest existing path, `sudo -u test -w`); the ok line counts distinct tools; on sudo < 1.9.15 the file scan skips lines that are exactly one Mint tool. Tests: `test/installer/host_check_tests.sh` (real sudo output fixtures from Mint 21 and 22 containers), `test/installer/sudo_matrix_tests.sh` (the reviewer's 30-scenario matrix through REAL sudo/sudo-rs, run by `systemd_box_test.sh`), `systemd_box_test.sh` "Linux Mint's own sudo rules".

---

## Error conditions and failure modes

| Condition | Behavior |
|-----------|----------|
| Auth not sent within 10s | `auth_timeout`, connection closed 1008 |
| Invalid auth JSON | `auth_failed`, connection closed 1008 |
| Bad Ed25519 signature | `auth_failed`, connection closed 1008 |
| v1 frame (no `v`) | `auth_failed`, connection closed 1008 |
| License key required but missing | `license_key_required`, connection closed 1008 |
| License key invalid | `invalid_license_key`, connection closed 1008 |
| License key already held by 5 other peers | `license_key_in_use`, connection closed 1008; the client keeps retrying with backoff and keeps its key |
| Address at its open cap (`CONN_LIMIT_IPV4` 512, `CONN_LIMIT_IPV6` 128 per /64) | `ip_limit`, connection closed 1008 (pre-auth) |
| Address out of new-connection tokens (`CONN_RATE_*`) | `rate_limit`, connection closed 1008 (pre-auth) |
| Too many logins in progress, this socket stalled in the heaviest share | `login_busy`, closed 1008 |
| Relay at `CONNECTED_LIMIT`, this socket in the heaviest share | `relay_full`, closed 1008 |
| Address on the operator denylist | `network_denied`, closed 1008 (at the challenge) |
| Identity or a device its fold counts on the denylist | `account_denied`, closed 1008 (after the signature) |
| Guest joins > 3 rooms | `{"type":"error","error":"Guest room limit reached"}` |
| Guest sends 0x04 (SendDirect) | Silently dropped |
| Guest sends >10 binary 0x03 frames/min | Silently dropped |
| Guest idle >30 min (no binary activity) | `guest_idle`, connection closed 1008 |
| Peer joins > 10,000 rooms | `{"type":"error","error":"Too many rooms"}` |
| Invalid room code | `{"type":"error","error":"Invalid room code"}` |
| Message to non-existent room | Silently dropped |
| Message from non-member | Silently dropped |
| Direct to offline target | Buffered (offline_buffer) + FCM push fired |
| Backpressure > 64 MB (hard) | uWebSockets force-closes dead connection |
| No data for 45 s | uWebSockets idle timeout, connection closed; a session goes into grace |
| keys.json removed keys | Affected peers kicked within 30s |
| TLS cert/key missing on startup | Fatal exit |
| Port already in use | Fatal exit |
| libsodium init failure | Fatal exit |

---

## Push notifications & offline message buffer (FCM Tier 2)

The relay is normally a dumb pipe, but to make FCM push notifications deliver real message content it holds offline DMs briefly in RAM.

**State (`RelayState`, state.h):**
- `push_tokens`: `peer_id -> {token, platform}`. Registered via `register_push_token` WS message (`handle_register_push_token`). RAM only, re-registered each app launch.
- `dm_pace` (`wake_pace::Pace`, `wake_pace.h`, Dec 16 2026, "slow down, never stop"): each offline device's DM wake pace and the senders waiting on it. A device's gap is `DEBOUNCE` (10 s) for its first `FAST_WAKES` (30) wakes of a `WINDOW` (1 h, starting at the window's first wake), then `SLOW_GAP` (120 s): past thirty an hour a wake still goes every two minutes, never silence (until Dec 16 the 31st wake of the hour and every later one was SKIPPED). Every deposit asks (`try_push_notify` -> `ask(device, sender, socket_share)`), also one for a device whose app logged in less than `ONLINE_SETTLED` ago and has not joined that room yet (binary and JSON directs alike, x2-wakes Dec 18: that wait is held, so it goes only if the app dies before its join read the copy, and ends once the app settles; before, such a DM was buffered with no wake and an app dying in that moment left it silent until the sender wrote again): outside the gap it wakes at once, inside it the sender WAITS, once per (device, sender), in arrival order. At the gap's end (`send_held_wakes`, 1 s timer, `due_all`) every waiting sender gets a wake of its own, at most `PER_GAP` (3) a gap, the rest at the next. **Whose turn** (`turns.h`, shared with `chan_pace.h`): a wait counts from when it was asked for or from when its address share was last served on that device, whichever is later, so each share goes at most once before anyone already waiting; a friend waits ceil((N + 1) / 3) gaps at most while senders from N other addresses wait (one slow gap, 2 min, against one or two; until the Dec 17 fix three addresses with ten old waits each could hold him back ten gaps); a wake names one sender and the phone's fetch reads only that conversation, so one held wake per device (the old shape, naming the first sender) left every other conversation without a wake. Its turn re-judges it (`judge_dm_wake`): without a token, or online for `ONLINE_SETTLED` (60 s), every wait goes (`Drop`); online for less, nothing is sent and everything waits on (`Hold`); a muted (`~dm`) or denied sender is skipped without spending the gap's three (`judge_held`). `go_offline` starts the pace over (each offline stretch starts fresh, as the hourly budget always did) and, when the login died inside `ONLINE_SETTLED`, keeps the waits whose DM is still unread (`Pace::restart`, `unread_dm_senders`) or whose sender's copies a fetch's join took off the queue (`Pace::taken`, by sender since a session that ends stamps its DMs anew). A push fetch ends the waits it proved it read (`unread.h`: the copies' stamps, a ping behind them answered, then a close in order; `Pace::fetching` holds them back meanwhile, `fetched` ends or frees them), and the pace stays; a DM that meets only a fetch's socket is written to it, kept and asked for like any deposit (`wake_unless_read`, `fetch_slot`), marked `reading` before `due`, and wakes the phone unless that fetch proves it read it (what a grace ring cannot keep for a fetch is buffered instead; in an `inbox:` room a fetch owns nothing, so `slot_empty` deposits the direct as for an absent device); `sweep_offline_buffer` drops idle paces whose window ran out. BOUNDED and FAIR: a stranger can deposit for any device with a token, so each waiting sender is charged to the depositor's address share in a `FairShare` ledger (16 MiB, heaviest share's oldest out, the new entry spared; an entry is charged what the heap really gives it, `ENTRY_OVERHEAD`, checked by `heap_count.h` in the test), and a device's list holds at most 32, shedding its heaviest share first, never by age: only more than 31 other addresses can shed a friend's single wait. RAM only, not in the snapshot (sent at the stop, best effort). A 410 from the sidecar erases the token if it is still the stored one, with both paces (`g_gone`, filled by the push workers, read by the 1 s tick: `drop_gone_tokens`); so do unregistering, shedding and a denial (`forget_pace`). Relay tests `test_wake_pace` (incl. the 31st wake held to two minutes, two senders in one gap, the per-gap cap, a stranger flood), live `push: a wake inside the debounce is held to its end, once`, `push: every waiting conversation gets its own wake; a held channel post is never dropped`.
- `offline_buffer`: `peer_id -> deque<BufferedMsg{room, frame, sender, at, is_image, is_channel}>`. **FAIR-SHARE eviction since 2026-08** (issue #46): when a per-peer cap is hit, `drop_oldest_kind` drops the oldest frame belonging to whichever sender currently occupies the MOST slots of that kind — not the globally oldest. With one sender this is byte-for-byte the old behaviour; under contention a flooder can only evict ITSELF. Without it the per-peer caps bounded RAM but not WHO filled it, so one authenticated peer could buffer 100 frames at any peer_id it knew and evict every genuine message waiting there. **Deliberately NOT a flat per-sender cap and NOT rate limited** — the per-peer caps are legitimately reachable by one sender (500 opted-in), and a per-minute limit would silently drop reconnection bursts and large-server `0x09` fan-out. Both are the message-loss class `feedback_relay_rules` forbids. Each `frame` is a ready-to-send `0x06` direct frame (ciphertext only). **Independent per-peer caps**: baseline `MAX_BUFFERED_MSGS_PER_PEER = 100` (text) and `MAX_BUFFERED_IMAGES_PER_PEER = 1`; **opted-in peers** (message-availability cache, `set_offline_buffer {enabled, retention_secs}` JSON, registry `offline_optin: peer -> retention_secs` clamped 1h..7d, re-sent by ws_client on every reconnect) get `MAX_OPTIN_MSGS_PER_PEER = 500` and `MAX_OPTIN_IMAGES_PER_PEER = 8` with THEIR retention at sweep (images always ≤24h — inlined bytes never ride extended retention). Baseline `OFFLINE_BUFFER_TTL_SECS = 86400` (24h). All buffered bytes count into `buffer_total_bytes` against `MAX_BUFFER_TOTAL_BYTES = 512MB` (oldest-front global eviction, `evict_over_budget`).

**Flow (ws_handler.cpp):**
1. `handle_binary_direct_msg` (0x04 text / **0x08 image**) / `handle_direct` (text): target offline (`peer_sockets` miss) → `buffer_offline_msg(.., is_image)` stores the `0x06` frame → `try_push_notify()` → `post_wakes()` queues `{device, token, platform, sender}` (the device is never posted) for the push workers. `buffer_offline_msg` evicts oldest of each kind independently (`count_kind`/`drop_oldest_kind`) so an image burst never pushes out buffered text. **Push delivery uses `PUSH_WORKERS` (4) persistent worker threads + a bounded fair queue (`PUSH_QUEUE_MAX`), NOT a detached thread per push**: `PushQueue` (`push_queue.h`) starts workers as jobs need them, and each does the blocking POST to localhost:3001 (`HOLLOW_PUSH_PORT` moves it, read once at start; not a port = the relay refuses to start); its shared state is never freed (see Graceful shutdown). The POST carries `X-Push-Token` when `HOLLOW_PUSH_TOKEN` is set (sidecar side: `PUSH_TOKEN`, constant-time compare, 401 on mismatch) — the sidecar holds the Firebase Admin credential, so loopback binding limits reachability but not authorization, and any local process could otherwise push to arbitrary device tokens (issue #46). Unset on either side = open, so the two can be deployed independently. Per-push thread spawning previously caused churn during DM/file-sync bursts (each POST is a blocking connect/send/recv with 2s timeouts). Every job carries the address share that asked for it: shares take turns, and a full queue drops the oldest job of the share holding the most, so a burst or an endpoint that never answers (it holds a worker for the 2 s) costs the others a turn, never their job (until Dec 17 one worker, first in first out, the oldest job of anyone dropped). Push is best-effort; the DM still delivers via the offline buffer.
2. The peer's FCM fetch node (or full node) later joins the DM room → `handle_join` calls `replay_buffered_msgs()` → sends ALL buffered frames for that room (text + image, both as 0x06), drops delivered entries.
3. `sweep_offline_buffer()` (5-min timer in main.cpp) evicts entries older than 24h.

**Inlined-image delivery (0x08):** An image DM is two wire messages: the text DM (carries only `file_id`) and a separate FileHeader (metadata + AES key) + streamed bytes. The stream is NEVER sent to an offline peer. So for offline images the **sender inlines the AES-encrypted bytes (base64) into the FileHeader's `inline_bytes` field** and sends the Olm-encrypted FileHeader via a **`0x08` SendDirectImage** frame (ws_client.rs `SendDirectImage`, crypto_handler.rs `send_encrypted_image_to_peer` — targets `dm_room_code(local,peer)` DIRECTLY since an offline peer is in no room). The relay buffers it under the image cap. The fetch node (`fetch.rs`) parses `MessageEnvelope::FileHeader`, decrypts the inline bytes, writes `files/{fid}.{ext}`, and **inserts the `messages` row itself** (`[file:{fid}]`, INSERT OR IGNORE) + `insert_file_metadata` + `mark_file_complete` — because the companion text DM is dropped to offline peers. A live node that comes back and reads the header itself does the same and tells the app of the DM (`MessageReceived`, only for the copy that made the row; see `push_notifications`, the nudge path). Guests blocked from 0x08.

**Caption (offline captioned image):** sent EXACTLY ONCE via `crypto_handler::send_encrypted_text_to_peer` (a `0x04` SendDirect straight to the DM room, buffered under the TEXT cap, independent of the image cap), AFTER the FileHeader. It is NOT sent via the normal `send_encrypted_message` for an offline image — that helper calls `olm.encrypt()` (advancing+persisting the ratchet) BEFORE checking reachability and then discards the ciphertext if offline, burning a ratchet slot the receiver never sees → a permanent decrypt gap. `file_handler.rs` gates this with `offline_image = !reachable && is_image`. The caption shares the FileHeader's `mid`; `fetch.rs` merges the two entries (real caption text wins over the `[file:...]` sentinel; `promote_file_sentinel_to_caption` updates text+sig+pk when the FileHeader's row won the insert race).

**Signature:** the message-row sig canonically rides on the DirectMessage envelope (the FileHeader handler ignores sig on the online path). For offline images the offline FileHeader carries `sig`/`pk` (captionless: the ONLY sig carrier, signed over `[file:<id>]`); otherwise the row renders "Unsigned".

**Notification render:** NO BigPicture photo preview (removed — decode+downscale on the notif thread was too slow). The image still syncs to the DB; the banner shows a lightweight line — `📷 Image` (captionless) or `📷 <caption>` (caption present, gated on `image_path != null`). iOS: works once APNs is configured (same path).

**Fetch-mode peers** (`is_fetch`, set from `fetch:true` in Auth): excluded from `peer_sockets`, `PeerJoined`, member lists — invisible, so waking via push doesn't show the user online. Buffer replay works for them via `handle_join`.

### Message-availability cache (opt-in offline delivery, 2026-07-04)

Generalizes the push buffer into user-facing offline delivery. **Availability, never authority**: the relay retains the SAME E2EE Ed25519-signed ciphertext it routes; receivers verify + dedup-by-mid + CRDT-merge exactly as if a peer served it; peer sync stays the correctness floor. RAM-only by design (restart = clean slate; nothing seizable persists).

- **DM tier**: `set_offline_buffer {enabled, retention_secs}` (see offline_buffer bullet above). Dart default ON at 3d (`offlineInboxProvider`/`offlineInboxRetentionProvider`, re-applied from `_bootstrap`; ws_client re-registers on reconnect). Delete-on-replay unchanged.
- **Channel rings**: `topic_buffers: room+'\0'+topic -> TopicBuffer{frames(0x08 form + sender), bytes, retention, last_registered}`. Registered additively via `set_topic_buffer {room, channels[], retention_secs}` (member must be in room); idle-expire 7d. **`clear:true` is non-destructive since 2026-08** (issue #46): it sets `accepting=false` and drops `retention_secs` to `OFFLINE_RETENTION_MIN_SECS`, so retained frames age out on the normal sweep instead of being erased on demand, and a drained non-accepting ring is reaped immediately. It used to erase every buffer for the room outright — and since the relay authorizes `clear` by room membership alone (it cannot tell an owner from a member, by design), any single member could destroy the shared catch-up state everyone else depended on. Convention said "Owner/Admin toggle site only"; nothing enforced it. Re-registering re-arms `accepting`. Inbound `0x07` frames tee into registered rings (caps 200 msgs / 1MB per channel). `topic_catchup {room, channel, max_age_secs}` replays to the requester, skipping their own frames (MLS can't decrypt own ciphertext) and frames older than `max_age_secs` (client watermark + 30min lookback via `catchup_watermark_age_secs` — stops SecretReuse noise from cross-session re-replay). With `end: true` (only a member's `~join` read sends it) the replay is followed by `{type: topic_catchup_done, room, channel}`, an empty or missing ring included, so a member just back judges parked asks only after the verdicts behind them (HOL-SEC-121, session 33); a request without `end` never sees that frame, so 0.11 clients are unaffected. Deletion = retention expiry, NEVER delivery ("everyone got it" is unknowable without learning membership).
- **Client wiring** (swarm.rs): CRDT setting `relay_catchup_secs` (Owner/Admin `ServerSettingChanged`; ABSENT = default ON 259200s, explicit "0" = off). Per-channel `relay_catchup_done` gate (cleared on Disconnected); catch-up fires on RoomMembers sweep AND on `SubscribeChannels` (channel open). `register_relay_catchup` re-registers on toggle, connect, channel open, channel create.
- **MLS late-delivery windows** (mls_manager.rs `hollow_join_config`): `out_of_order_tolerance=512`, `maximum_forward_distance=2000`, past epochs 3 (kept by `crypto/mls_past.rs` since 0.13, OpenMLS itself runs `max_past_epochs=0`), applied at create/join AND upgraded onto loaded groups via `set_configuration` — OpenMLS defaults (5, 1000, 0) made replayed ring frames permanently undecryptable after newer traffic or an epoch bump.
- **Iron rule**: anything that must reach OFFLINE channel members rides `0x07` topic frames — 0x03 room broadcasts and targeted direct sends are invisible to the rings (channel FileHeaders + file companion messages were both moved to `send_mls_broadcast_topic`).
- **NOT covered**: file BYTES (metadata-only headers; bytes via request-on-open). **OPEN BUG**: channel files still don't render post-catch-up in the real client (harness guard green — see memory `project_relay_availability_cache`).
- **Pending server joins (rung 1, 2026-08-29) reuse this EXACT machinery with ZERO relay changes.** The client treats a server room's join queue as just another topic, `~join` (`JOIN_TOPIC` in `node/types.rs`), registered via the same `set_topic_buffer` call that registers text channels, teed into on `SendToRoomTopic` the same way, and read back via the same `topic_catchup`. This works because the relay validates topic strings for LENGTH only: it has no notion of "channel" versus anything else, so a client-invented topic name is indistinguishable from a real channel id to the C++ side. A parked join request, and a member's resolution of one, are just frames on a ring like any other.

### Channel push (0x09, 2026-06-10)

Server-channel messages reach offline members' phones via SENDER-targeted **0x09 frames** — the relay still never learns membership (the sender picks targets from its CRDT). Frame: `[0x09][room\0][target\0][channel\0][flags:1][payload]`, flags bit0 = mention, payload = the SAME MLS-group/public wire bytes the room broadcast carried (empty = push trigger only, from senders before 0.15.2 with no MLS group; newer ones send a frame with an empty body, so the woken phone knows a post is there). `handle_binary_channel_direct`: sender must be in the room; buffers whenever the target is **NOT IN THE SERVER ROOM** (2026-07-04 fix — the old FULLY-offline full-return silently dropped copies during the auth→join race and the ~70s ghost-socket window after a hard quit) → `buffer_offline_msg(.., is_channel=true)` (third independent cap `MAX_BUFFERED_CHANNEL_MSGS_PER_PEER = 30`, replayed as 0x06 like everything else); push (`try_channel_push_notify`) when fully offline, when a push fetch holds its slot, or when the app logged in less than `ONLINE_SETTLED` ago (held until it joins that server room or settles; it goes if the app dies first, x2-wakes Dec 18).

`try_channel_push_notify` filters BEFORE contacting the sidecar (iOS alert pushes can't be suppressed after delivery):
1. **Prefs registry** `push_prefs: peer -> server -> ServerPushPref{level, channels{cid->level}}` — set via the `set_push_prefs` text message (RAM only, replaced wholesale, re-sent by the app on every reconnect; defensive caps 256 servers / 1024 channels; parsing and the level lookup live in `push_pref.h`). Reserved keys (no room code starts with `~`): `~dm` muted DM senders, `~sib` siblings' marks (relay-written, `sib_mute.h`), `~default` (0.14.1) the level of every server the phone never set (one level, channels dropped; `~dm`/`~default` are read past the 256 cap). Lookup (`push_pref::level_for`): sibling mark -> the server's channel override -> its level -> `~default` -> "all" (old clients and unregistered peers keep working). A key that is neither a room code nor a reserved entry is skipped alone, which is also why a relay older than `~default` ignores it harmlessly. Guests and fetch sockets rejected; 0x09 also guest-blocked.
2. **Pacing** (`channel_pace`, `chan_pace::Pace`, `chan_pace.h`, Dec 16 2026, "slow down, never stop"): per (device, server) a post that is no mention pushes once per `FIRST_GAP` (120 s) for the first `FIRST_PUSHES` (3) pushes, then once per `LATER_GAP` (600 s); a mention once per `MENTION_GAP` (10 s) and spends none of the three; any two pushes to one device are `ANY_GAP` (5 s) apart. A post inside a gap is HELD, never dropped (until Dec 16 it was dropped, and after three pushes a server went silent until the app rejoined): the latest post stands in for the ones before it (a held mention gives way only to another mention), and the 1 s timer pushes it when the gap ends: the one whose turn it is. **Turns** (`turns.h`): a held push counts from when its own gap let it go or from when a share that wrote behind it was last served on that device (the writer served longest ago counts, up to 32 writers, so a stranger posting in a real server cannot drag its push back), a mention 30 s earlier (`MENTION_HEAD`: bounded, since the sender sets the bit). So while servers written from N other addresses hold pushes on the phone, a ready post goes within 30 s + 5 s x (N + 1) and a ready mention within 5 s x (N + 1), whatever they send (`test_no_share_holds_another_back`; the first version served the share holding the fewest, and one address keeping one entry waiting silenced everyone else for good). The second server of one friend waits for his address's next turn; a channel wake's fetch reads the whole server room, so one push a server covers every post waiting there. Its turn re-judges it (`judge_channel_push`: no token, or online for 60 s, drops every hold; online for less, everything waits; settings that now refuse it, or a sender denied since, skip it). The full non-fetch app joining THAT server room (`handle_join`) or resuming a session with it (`channel_pace.reset`) starts the server over, as before; a push fetch that proved it read every post behind a hold ends it, never the pace (the same `unread.h`, see `dm_pace`); a disconnect clears the holds only after 60 s online, never the paces; `sweep_offline_buffer` drops a server nothing was pushed for in a day. BOUNDED and FAIR: a stranger can make entries for any device with a token (0x09 from a room it made), so each (device, server) is charged to the lightest of its writers' address shares in a `FairShare` ledger (64 MiB of real heap, about 45,000 entries) and a device's set holds 256 servers, shedding its heaviest share's least recently written first, at a few microseconds a post, one whose held push other shares wrote behind too only when that share has no other (until Dec 16: the entry pushed longest ago, which a flood of fake servers could aim at a real one). RAM only, not in the snapshot (held pushes go at the stop, best effort). Relay test `test_chan_pace`, live `push: a login that dies before it read anything ends no wait`, `push: every waiting conversation gets its own wake; a held channel post is never dropped`.

Sidecar payload gains `{server, channel, mention}` → FCM `data:{type:'channel_wake', sender, server, channel, mention:'1'/'0'}` (FCM data values must be strings); iOS `apns-collapse-id = iosCollapseId(server + ':' + channel)` for a bare token only (keyed tokens: none) so one banner per channel gets replaced by newer pushes. See `push_notifications.md` (Channel push section) + memory `project_channel_push_notifications.md`.

E2EE preserved — buffer holds ciphertext only (image bytes are AES-encrypted inside the Olm-encrypted FileHeader). Durable delivery still owned by full-node DM-sync; the buffer is latency glue so push previews are accurate. Client side: `rust/hollow_core/src/node/fetch.rs` + `lib/src/core/services/push_notification_service.dart`. See memory `project_push_notification_implementation.md`, `feedback_fcm_image_invisible_bubble.md`.

### Push sidecar payload (`push-sidecar/index.js`, VPS localhost:3001)

Node.js sidecar (Firebase Admin SDK) POST `/push` with `{token, platform, sender}`. The message is built by `push-sidecar/fcm.js` `buildMessage`. **Since 0.12.2 (B6, AR-26 closed) a keyed token `{v:2, fcm, p256dh, auth}` gets ONE data field `sealed`** (the wake block plus `ts`, the sidecar's clock in seconds, which the phone checks against a 24 h window and a once-per-reader record; padded to 512 bytes, RFC 8291 aes128gcm via web-push) and NO `apns-collapse-id` (the phone groups and replaces banners itself); a bare 0.12.1 token gets the old `data: {type:'wake', sender}` byte for byte (`test/fcm_message.test.js`), a JSON token that is not a valid key set gets 400 `bad_token`. The relay stores the token opaquely (up to `MAX_PUSH_TOKEN_BYTES`, no relay change). Then per platform:
- **Android:** `android.priority = 'high'`.
- **iOS:** a **VISIBLE ALERT** push — `apns-priority:10`, `apns-push-type:alert`, `aps.alert={title:'Hollow', body:'New message'}`, `sound:'default'`, `mutable-content:1` (no `content-available` since Dec 11: it launched a dead app behind the screen for every push, wiki `push_notifications`). NOT a pure silent (`content-available`-only) push: iOS throttles/drops silent background pushes by design (≈2–3/hr, "opportunities not guarantees"), so they were unreliable for a messenger. A priority-10 alert is delivered immediately and not throttled. The body is a GENERIC "New message" — zero metadata to Apple. `mutable-content:1` triggers the Notification Service Extension (below); `content-available:1` also wakes the Dart bg handler. (APNs rule: priority must be 5 for pure background, 10 for alert — can't combine priority-10 with a pure `content-available` push.)

### iOS rich notifications — Notification Service Extension (Tier A)

The NSE rewrites the generic banner into the sender's real **name + avatar**. It runs in a SEPARATE process/sandbox and CANNOT read the app's private encrypted DB, so:

- **App Group** `group.com.anonlisten.hollow` shared between Runner + the extension (entitlements on both; capability enabled on both App IDs in the Apple portal).
- **Push-hints cache** (`lib/src/core/services/push_hints_cache.dart`): the main app (unlocked, has the DB key) writes a small `{peerId: {name, avatar}}` map to `<AppGroupRoot>/push_hints/hints.json` plus per-friend `<peerId>.img` avatar PNGs. `PushHintsCache.scheduleWrite(friendIds)` is debounced (1.5s) and iOS-gated; hooked into `friendsProvider.loadAll()` (covers startup + every friend mutation) and `event_provider` `ProfileUpdated`. The App Group container path is resolved via the `hollow/app_group` MethodChannel in `AppDelegate.swift` (`getApplicationDocumentsDirectory()` is the PRIVATE sandbox, NOT the group container).
- **Extension** (`ios/NotificationService/NotificationService.swift`): reads `userInfo["sender"]` → reads `hints.json` → sets `title` = name, `body` = "Sent you a message", attaches the avatar (copied to a tmp `.png` for `UNNotificationAttachment`). `serviceExtensionTimeWillExpire` delivers the best attempt; any miss (no App Group, missing/corrupt cache, unknown sender) falls through to the original generic banner — never drops a push.
- **CRITICAL — writer/reader path must match exactly:** both use `push_hints/hints.json` with NO `hollow/` prefix; a mismatch silently degrades to the generic banner (the NSE fails gracefully so it looks like "no hint"). See `feedback_app_group_path_match.md`.
- **Message TEXT/IMAGE preview in the banner = Tier B, deferred** — it needs decryption, which means migrating the iOS data dir into the App Group + a Rust C-ABI linked into the NSE. Tier A ships name+avatar only; body stays generic.

iOS build/config: UIScene lifecycle (Dec 11) with plugins registered in didFinishLaunching + firebase pinned below the iOS-SDK-v12 break (`firebase_core ^3.15.2`, `firebase_messaging ^15.2.10`); wiki `rules_mobile_push`. See memory `project_push_notification_implementation.md`, `feedback_ios_xcode26_toolchain.md`.

---

## Join lock chains (`join_lock.h`, 2026-09-28)

`lock_get {locks:[{server, owner}]}` answers one `lock_chain {server, owner, links}` per entry (empty when none; guests refused). `lock_put {server, owner, links}` offers a chain or next links; the answer is `lock_chain` with the chain held afterwards and `put: true` when the submitted newest lock is now the relay's (guests and fetch sockets refused). Rules in `join_lock::relay_put`, verification via libsodium (`verify_ed25519`, `derive_peer_id`, `genesis_server_id`). Records keyed by server id (40-hex) or server|owner; at most 256 links, 100,000 records, least recently used evicted. Rides the restart snapshot (codec v4, `Lock{key, links_json}`). Test: `test/test_join_lock.cpp` (a signed vector pinned with the Rust test). Deployed 2026-09-29; older clients never send these.

**Device-bound (0.14, track R, DEVICE_PROOF_DESIGN section 12; `security_write_gates` §61).** Every link carries a device proof (`dev`: the device key, the identity it names, a `hollow-lock-dev1` signature by that device). The master key alone proves nothing: an owner base, or ANY new link (since 0.15 also on a chain held from 0.13 without proofs, whose held links are still read; HOL-SEC-210), is taken only from a device the relay's ROSTER AUTHORITY counts (the removal walk over the held roster, `Roster::authority()`, cached in the roster book until that roster changes and charged to the breaker; not the inbox fold, so after a mutual removal the device closest to the phrase still moves the lock). A broken proof is a forgery. A link whose proof names a device the relay no longer counts is DEAD: only a counted device of the owner, or of the dead link's own identity, holding the change key before it may extend an older lock past it (a stolen device's sibling recovers; an ex-mod's older change key moves nothing); a link without a proof is never dead. Resets jump at most `RESET_STEP` (2^20) past the newest lock, and a lock past `FROZEN_FROM` gives way to a counted owner device's new start. A put is priced at two signature checks per link plus the checks of the held chain it is judged against. `join_lock.rs` and `join_lock.h` stay twins with pinned vectors on both sides. Clients seal change keys per counted device (8 per identity, closest to the phrase first) once the fold accepts device grants, move the lock on ANY member device removal (a mod remover moves first, ahead of its own removal), and back off an owner whose offers the relay never keeps (a 0.13 relay drops the proof) up to ten minutes. 0.13 clients lose the door of a server once a 0.14 device moves its lock (AR-38).

**Hidden members' door asks (0.14).** A member the relay hides asks for its door only after the relay's chain read lands, or 15 s (a grant that beat the read was dropped; answerers hand one device a door only every 20 s), re-reads the chain every 20 s and asks again when it shows a lock past the door it holds (a settler that moved the lock on a kick before settling left such members hidden for good). Away (backgrounded) devices answer no door ask and serve no hidden join ask: they decide from a frozen view (`door_room.h` ReachPicks: only on-screen clients answer).

## Roster check (`roster_check.h`, 0.14, design ROSTER-CHECK)

`{"type":"roster_check","room","master","device","n"}` asks for the statements the relay's roster book holds for one identity, so a member can judge a co-member's device by a second source before it hands that device a KeyPackage or takes its Welcome. The answer is `roster_checked {room, master, device, n, roster}`: statements, never a verdict; every refusal answers the same `roster: null`, so it tells nothing about why, and only shape-checked fields are echoed. It is a counted stream frame (`send_stream`). The relay answers only a FULL socket (never fetch or guest) holding its slot in a room named like a server (legacy 32-hex or 40-hex; where the relay holds the room's join lock, only a holder of the newest door, never one in grace), about a device presence lists to the asker there AND its own fold places (a consent alone places nothing). So the query names nothing a stranger could not already hear. `auth_ok` and `resumed` carry `roster_check: true`. Priced at the lookup and fold plus 1 W per KiB of the largest answer; the dump is cached per record version. `test/test_roster_check.cpp` replays `roster_check_vectors.json`, which the client's harness relay reads too. Residual: the relay cannot tell a pair's DM room from a legacy server room, so a pending friend request's target can read the requester's current roster there. Client side: `node/roster_check.rs` (`rust_swarm_event_loop` "Relay-facing books").

## Security properties

- **Zero-knowledge routing:** The relay never decrypts message content. All payloads are opaque bytes.
- **Authenticated connections:** Every WebSocket connection requires a valid Ed25519 signature over a timestamped challenge. No anonymous connections.
- **No metadata logging (source-enforced, 2026-06-23):** NO log statement in the relay prints a peer_id, room, push target/sender, channel, server, or push token. The entire `[push]` family (buffer/replay/send-push/token-register/prefs/channel-push/direct-not-in-room) and `[license] Key revoked for peer <id>` were stripped — the relay must not record who-talks-to-whom (a truncated `12D3KooW…` prefix still fingerprints). Only aggregate counts (`Swept N`, `Loaded N key(s)`), config-file paths in parse errors, and `[main]` startup/shutdown banners remain. peer_ids in `state.*` maps / protocol `send_json` responses / signature strings are routing logic, NOT logging. See `feedback_relay_no_metadata_logging.md`.
- **Sender identity injection:** For binary types 0x02/0x03/0x04, the relay replaces/injects the sender's peer_id — peers cannot spoof their identity to the relay.
- **Auth anti-replay:** the per-socket one-use nonce (v2/v3); the 60-second skew window binds only the legacy signed HTTP requests (v1 frames are refused since 0.12). The client stamps relay-judged statements (login, ring control, nickname claims) with the relay's time (`node/relay_clock.rs`); anything a peer judges stays on the device clock.
- **No per-message rate limit or byte quota (AR-01):** flood protection is the operator's connection limits (per address, login window, connected book), the send budget and the circuit breaker, enforced by default since 0.14.
- **Room isolation:** Peers can only send to rooms they've joined. Non-members are silently rejected.
- **License revocation:** Active connections can be terminated within 30 seconds by removing their key from `keys.json`.

## Send budget and circuit breaker (0.13, enforced in 0.14)

Two separate limits, neither of them a per-message rate limit (AR-01). Write gates: `security_write_gates` §52.

- **Send budget** (`send_budget.h`): bounds the bytes the relay holds for slow readers, so a few addresses sending large broadcasts can no longer exhaust the box's memory (uWS used to buffer whole frames past `maxBackpressure`). At most 64 MB per socket, a global budget of a quarter of RAM (floor 512 MiB, `HOLLOW_SEND_BUDGET_BYTES` overrides), charged per address share. Under pressure the least progressed reader of the heaviest share is closed. Memory safety, not a volume quota. `/server-stats` shows `send_budget_bytes`.
- **Circuit breaker** (`breaker.h`, `msg_plan.h`): charges every frame in work units W (frames + the writes they cause + 6 per signature check + 4 per door proof + members/32) against per-session buckets (`breaker::Limits`: start 400k, cap 800k, refill 1,000 W/s; joins start 2,500, cap 5,000, 2 a second; at most 50,000 distinct stranger targets per 10 minutes; fresh starts get 400k, 100k or 24k by how often their address block starts fresh sessions; a 1.2M pool per address block). A frame the bucket cannot pay for closes the socket 1013 with a reconnect hint (`close_once`, grace, resume); the frame is uncounted and resent, never dropped. The device ladder (1 m, 5 m, 30 m, 2 h, 24 h, one level forgotten per 6 h without a trip) steps only when a session overspends the whole honest budget within 10 minutes (cap plus 10 minutes of refill, 1.4M W); any other trip is a pause. A hidden sender reaches at most three provers per broadcast and writes no ring but `~join` (0.14, `security_write_gates` §55c), and is charged for those. The relay builds a hidden sender's picks once per frame and charges the room walk on top of the deliveries; the judged price of lock moves and leaves is pinned by plan-level tests (`test_breaker`), and guest refusals run before the send budget.
- **Enforced by default since 0.14** (`BREAKER_MODE=enforce`, `conn_limits.h`; 0.13 shipped shadow). `BREAKER_MODE=shadow` is the operator's escape hatch: every trip is booked exactly as enforcement would and nothing closes; the setup shows "count only" only then. A live-test build compiles `HOLLOW_BREAKER_ENFORCE=0` to make shadow its default. `auth_ok`/`resumed` carry the credit and `enforced`; clients mirror the buckets (`relay_pace.rs`, `breaker_vectors.json`, change both) and wait only when `enforced`.
- **Client pacing** (`node/relay_pace.rs`): the client mirrors the buckets and prices each frame at no less than the relay charges, a room by the node's device bound (`room_bounds.rs`: each member as the most devices the resolver, the server's authority view or its MLS leaves place under it, at least one, and ours; on a first join, a server with a join under way or no catch-up done at least 1,536, HOL-SEC-284; on connect, on the 30 s tick, and for a server we found before its first frame, HOL-SEC-282), else as the biggest of its kind (a server 1,536 devices). A server that leaves the node's states is unbound at once (`RoomUnbound`). Trap: an unbound room costs 1,729 W a post, so a burst into it holds every later frame for minutes; a joined server stays unbound until the tick on purpose (no bound known at join covers its room). Trap: the resolver never holds co-member rosters, so never count a member by the resolver alone. Residuals: a leafless device of a member we hold no roster for is uncounted, a returning device prices by its old member list until catch-up, and a member can hand the door to strangers (`security_write_gates` §52).
- `/server-stats` carries a coarse `breaker` block (anonymous trip totals) while `PUBLIC_STATS` is on; `PUBLIC_STATS=off` drops it. An operator cannot lower the compiled-in numbers.
- Tests: `test_breaker`, `test_send_budget`, `test_door_room`, `test_fair_share`; live suites `breaker_shadow`, `breaker_enforce`, `oom` (plain and SANITIZE).
