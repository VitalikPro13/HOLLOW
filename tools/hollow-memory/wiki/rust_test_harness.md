# Multi-Node Test Harness (headless integration testing)

Source: `rust/hollow_core/src/node/test_harness.rs` (`#[cfg(test)]`)
Design + ladder: `reports/shipped/testing-and-tooling/MULTINODE_TEST_HARNESS_HANDOFF.md`, `reports/reference/HARNESS_COVERAGE_MAP.md`

## What it is and why it matters

The harness spins up **N real `spawn_node` event loops in ONE process**, each with its own in-memory
keypairs and its own temp SQLCipher DBs, all wired through an in-process `MockRelay`. No sockets, no
TLS, no network. This lets Claude drive a true multi-device scenario (send DMs, join servers, go
offline/online, revoke devices) and **assert on each node's REAL state + NetworkEvents** — the
automated version of the manual Pixel↔VM↔AL live test.

**This is now the PRIMARY testing method for the distributed-logic core.** Green harness → Vitalik
real-tests the platform/media tail → push. Every multi-device state/event bug (the `mine`-inversion,
the master-vs-device routing misses, the Olm glare deadlock) is the kind of bug this catches
instantly and that was previously found only by Vitalik manually copying logs across three devices.

## Coverage line (the rings)

- **Ring 1 (distributed-logic core)** — DMs, sync, friends, profiles, presence, CRDT servers/channels,
  roles, MLS membership, revocation, Olm. **Harness owns this.**
- **Ring 2 (transport-dependent)** — WebRTC media, file/shard P2P, vault, recovery, real relay.
  **Harness owns the CONTROL/SIGNALING plane only**, not the media/data plane.
- **Ring 3 (platform & presentation)** — Flutter UI, FFI, native push/keychain/installer, real relay
  C++. **Out of harness scope** — Vitalik's manual / Tier-2 pass.

When green, the claim is exactly: "the distributed-logic core + control plane behave correctly across
N devices" — NOT "the whole app works." Full map in `reports/reference/HARNESS_COVERAGE_MAP.md`.

## The production seam (behavior-neutral)

- `run_event_loop` takes `db_path`/`db_passphrase` as **parameters** (no longer derives them from the
  process-global `data_dir()`) — THE key unlock so N nodes in one process don't collide on the single
  default `%APPDATA%/Hollow/messages.db`. Production `spawn_node` derives + passes the same values →
  byte-for-byte identical production behavior.
- `#[cfg(test)] spawn_node_mock(...)` — twin of `spawn_node` that SKIPS `spawn_ws_client` +
  `spawn_signaling_task`, returns `(master_id, JoinHandle, ws_cmd_rx, ws_event_tx)` so the broker
  wires the node in. Signaling is a dead channel pair (non-fatal HTTP fallback, never needed for
  DM/room delivery).

## MockRelay — in-process broker

Mirrors the production relay's load-bearing behavior (the relay is a dumb pipe; all crypto/sync/
ordering lives in the nodes):
- `register(peer, cmd_rx, event_tx)` → drives the node's outbound commands, emits `WsEvent::Connected`.
- `set_online(peer, false)` → drops from rooms + broadcasts `PeerLeft` to others **AND sends
  `WsEvent::SessionLost` to the offline node itself** (mirrors the real WS client on socket drop — the
  event loop relies on `Disconnected` to clear `synced_peers`/`key_request_in_flight`;
  omitting it leaves peers marked already-synced so the `is_new` reconnect guard
  silently suppresses the proactive DmSyncRequest/key-exchange). `set_online(peer, true)` re-emits
  `Connected` → node re-runs its join flow.
- Routes `JoinRoom` (→ `RoomMembers` + `PeerJoined` + replay offline buffer), `LeaveRoom`,
  `SendToRoom`/`SendToRoomTopic` (→ `Message`, no self-echo), `SendDirect`/`SendDirectImage`
  (→ `DirectMessage` if target online+in-room, else BUFFER for replay-on-join — the load-bearing
  peer-fallback path), `SendBinaryDirect`, `DiscoverPeers`, `CheckPeers`.
- Presence accessors: `online_devices()`, `room_devices(room)` — the authoritative presence source
  (like the real relay's `RoomMembers`).
- **Resumable sessions (2026-10-06, RESUMABLE_SESSIONS_PLAN.md 9).** Every registered device holds a
  `MockSession` (relay half: counters, ring with gap tombstones, rooms held in grace) and its `Conn`
  a `ClientWire` (ws_client half: inflight queue of frames written into a dead socket, unwritten
  queue while suspended, last join per room). Delivery splits: `write()` for stream frames (live
  socket now, else the ring), `tell()` for presence and kill signals (live sockets only, never
  ringed), `local()` for ws_client's own events. `set_online(false/true)` stays the drop WITHOUT a
  session (`SessionLost`, then `Connected`), so every older test keeps its meaning. Session levers:
  `suspend(dev)` (presence leaves, node hears `Suspended`), `resume(dev)` (`Resumed{gap}`, kill
  signals, `members` per room, ring replay, `peer_joined` to others, then the client resends what
  the relay did not count and its unwritten queue; no session = `resume_failed`: `SessionLost` +
  `Connected` + ws_client's join replay first), `zombie(dev)` / `relay_times_out` /
  `zombie_noticed` / `zombie_for(dev, window)` (frames swallowed both ways; presence leaves at
  `set_relay_idle`, the client notices at the window's end and resumes), `expire_session` (ring's
  DM-class directs into the offline buffer), `restart_relay(snapshot)` (sessions survive in grace
  with `reprove`, or everything RAM is gone), `set_ring_cap` (force a gap). Inspectors:
  `swallowed`, `socket_of`, `ring_len`, `client_state`, `inflight_joins`, and the command log
  (`log_mark`, `commands_since`, `joins_since`, which skips resent frames and `barrier:` rooms).
  `hold_joins`/`release_joins` model a relay slow to answer a join. Tests:
  `zombie_window_loses_no_*`, `suspend_keeps_every_peer_and_resume_joins_nothing`,
  `a_gapped_resume_*`, `a_failed_resume_*`, `relay_restart_*`, `presence_leaves_at_the_relay_deadline_*`,
  `the_once_per_session_gates_*`, `relay_connected_waits_for_the_inbox_join_answer`.
- **The inbound rate limit (2026-10-07).** `set_offline_cap(n)` holds at most `n` directs per
  away device, oldest out (the relay's `MAX_BUFFERED_MSGS_PER_PEER`, 100; unset keeps
  everything, as before). `frame_budget::pause_refill(sender, bool)` stops a sender's buckets
  refilling in every node, so a node takes exactly one bucket however slowly the machine runs
  it (a debug node consuming slower than 20 frames a second otherwise never drops at all);
  release it before anything that must find a full bucket. `TestNode::rate_dropped_from(dev)`
  counts what the limiter dropped (`None` when the loop did not answer). A broadcast past the
  bucket WAITS (`frame_hold`), so a channel burst drops nothing below about 1,100 frames:
  `frame_hold::hold_at_most(n)` lets one person have only `n` waiting until its guard drops (0 =
  the bucket drops as it did). `flush_frames` says every frame was TAKEN, not that a waiting one was
  handled. The burst tests live in `node/bulk_drop_tests.rs`, a child of the harness. One that
  counts asks, or needs posts to come live and not by a page, first waits with `bulk_rounds_over`:
  the last leaf in the MLS group is NOT the end of a join. A channel taken from the top still
  asks its holders (`DebugSnapshotReply::channel_fills`; an answer lost to a suspend is asked for
  again on the return, and its page overtakes the waiting posts), and the join's second server
  sync goes out seconds later (`digest_busy`). Rows a page brings emit no `ChannelMessageReceived`:
  look for them in the store. Helpers:
  `send_dms`/`expect_dms`/`drain_and_settle` empty the 256-slot event channels while a
  burst runs (a full one stalls the node), `settle_round_trip` settles one ask and its answer
  both ways. Tests `a_friend_back_past_grace_*`, `kept_dm_copies_*`, `a_burst_past_the_bucket_*`,
  `a_resumed_ring_past_the_bucket_*`, `a_flood_past_the_bucket_*`.
- **A phone the app left (plan decision 6, 2026-10-07).** `MockRelay::set_background(&node, away)`
  plays `relay_set_background`: it sets that node's own flag (`ws_client::backgrounded()` reads a
  per-node task-local in tests, `with_test_away`, wrapped around each loop by `spawn_node_mock`,
  since the nodes share one process) and the relay's `inactive` / `active`: hidden, the device is
  in no member list, discovery or `check_peers` answer and announced to nobody, its own view gets
  no unasked presence, frames still reach it; shown, the others see it join and it gets a fresh
  `members` ONLY for the rooms whose presence changed meanwhile (`withheld`, the relay's
  `send_withheld_members`; until Dec 23 the mock listed every room, which hid a seat never said). Helper `join_holding_key_package_from_all` holds a joiner's one KeyPackage
  back from the owner's devices (a sender whose view is a moment old). Tests `a_backgrounded_phone_*`,
  `a_phone_back_before_its_session_waits_for_the_replay`.
- **Topic rings (pending joins rung 1, 2026-08-29), mirroring the real relay's `topic_buffers`:**
  `SendToRoomTopic` tees a copy into a `(room, topic)` ring ONLY when it was REGISTERED first
  (`SetTopicBuffer`); an unregistered ring silently drops every publish, exactly like production, so
  "the members registered it while they were here" is a real precondition to test and a real thing to
  wait for. `topic_frames(room, topic)` returns every frame currently in the ring, oldest first, as
  `(sender_device, payload)`, unconsumed. `topic_registered(room, topic)` checks registration alone.
  `inject_topic(room, topic, from, data)` writes a frame straight in as if `from` had published it,
  BYPASSING registration and the sender check: it models a HOSTILE publisher, so the tests that use it
  are exactly the ones proving the RECEIVER refuses the frame on its own merits (a tampered carried
  device list, a forged resolution from a non-member), never because the transport happened not to
  carry it. `set_broadcast_deaf(peer_id, bool)` makes a device deaf to `0x03` room broadcasts while it
  keeps receiving presence + direct frames, the silent-loss lever for proving a plaintext CrdtOp twin
  reaches a member with no readable MLS leaf.

## Inspectors — read state the way the UI does (two layers)

The GAP between the two layers is where multi-device bugs hide, so both exist on purpose:
- **UI layer** (master-collapsed, reads through the SAME resolver/CRDT accessors the Dart providers
  use → a green inspector == a green UI for that state): `TestNode::dm_thread`, `dm_unread`, `servers`
  (mirrors `get_joined_servers`: hides tombstoned shells AND non-empty-membership shells we're no
  longer a member of — the left/kicked legacy-shell filter, 2026-07-02), `member_panel` (master-keyed
  role+online via `ServerState::get_role`, the resolver chokepoint), `channel_messages`,
  `online_identities`/`is_online` (presence read from the relay, collapsed via `resolver::resolve`).
- **Raw layer** (device-keyed underlying truth → assert the invariant beneath the UI when it diverges):
  `raw_crdt_member_keys` (should be MASTER ids; a leaked device id = a `canonicalize_members` bug),
  `MockRelay::online_devices`/`room_devices`.
- **Live crypto (async, via `DebugSnapshot`):** `TestNode::mls_members(sid)` (raw device leaves),
  `mls_epoch(sid)`, `olm_status(device)` (2026-10-05: `mls_epoch_state(group)` = (epoch, digest), since forks share epoch numbers; `quiet_agreed_group(nodes, group, secs)` waits for one epoch AND digest unchanged across two batch ticks; `MockRelay::hold_broadcasts(from, to)` / `release_broadcasts` DELAY 0x03 room broadcasts between two devices, which is how two devices act before either hears the other) ("none"/"unconfirmed"/"confirmed"/"absent"), `debug_snapshot()`.
  These round-trip a `#[cfg(test)] NodeCommand::DebugSnapshot { reply: oneshot }` that the event loop
  answers from its LIVE in-memory `mls`/`olm` (owned by the loop, otherwise unreadable). The variant +
  its dispatch arm are `cfg(test)`-gated so they don't exist in release (the command match has no
  wildcard; production build verified clean). Olm enumeration uses a `cfg(test) OlmManager::
  session_peer_ids()`. Reply struct: `types::DebugSnapshotReply`.

## Helpers + serialization

- `spawn_node_with_friends(relay, master_tag, device_tag, friend_masters)` — in-mem keypairs via
  `NativeKeypair::from_secret_bytes(seed_bytes(tag))`, per-node `tempfile::tempdir()` DB, fresh Olm
  account, **pre-seeds accepted friendships BEFORE connect** so the first `Connected` auto-joins the
  DM rooms (same master_tag across nodes = siblings; distinct device_tag = distinct transport id).
- `wait_event(node, timeout, pred)`, `drain_events(node)`, `sleep_ms(ms)`.
- `test_guard()` — takes `resolver::test_lock()` (the ONE process-wide lock shared with every unit
  test that mutates the global resolver map: resolver::tests, crypto_handler election/device-list
  tests, the server_state accessors-hook test) + `resolver::clear_for_test()`. Harness tests run
  SERIALLY from a clean resolver; the shared lock exists because a unit test's links were being wiped
  mid-assert by a parallel test's `clear_all` (a real intermittent failure, 2026-07-02). ANY new test
  touching the global resolver must hold `resolver::test_lock()`. The guard is held across the whole
  async test (intentional; `#[allow(clippy::await_holding_lock)]`).
- **Power cuts (0.16):** `let _watching = storage::power_cut::watch();` BEFORE the first node, then
  `power_cut(&relay, node, tag)` takes the node off the relay and boots it on only the bytes its
  database files held at their last sync (a wrapper around SQLite's own file layer notes them).
  `restart_node` keeps everything a killed process wrote. Call `node.store().wal_checkpoint()` first
  so the cut takes only what came after it. A deleted journal counts as gone from the next sync of
  any file on; without that a journal deleted long ago comes back and SQLite rolls the database back to it.
  It takes what was synced and nothing else: no write torn half-way, none landed out of order.
- **Counting commits (0.16):** `store_pool::meter::for_path(&node.db_path).commits` counts the write
  transactions a node's event loop committed; `commits_on_this_thread()` does it for
  a plain unit test. A write transaction that changed no row counts too. For a busy database,
  `power_cut::hold_the_write_lock(path, pass, ms)`; every connection waits 4 s for the lock.
  `power_cut::syncs_on_loops()`, `stall_syncs` and `fail_syncs` count, hold and fail the syncs themselves; a
  failed one leaves its pages unwritten though the system calls them written, as Linux does.
- Tests set `HOLLOW_DATA_DIR` to a throwaway tempdir so no stray global-data-dir path touches the
  developer's real `~/.hollow` DB.

## Build ladder (all DONE 2026-06-19)

rung1 inspectors ✅ → rung2 servers+channels+MLS ✅ → rung3 device revocation ✅ → ring-2 control plane
(1:1 call signals, voice channels, file transfer, recovery pool) ✅. Ring 1 fully self-verifiable; the
coverable ring-2 control plane is covered. Coverage line in `reports/reference/HARNESS_COVERAGE_MAP.md`.

**KEY DISCOVERY (file transfer):** the WS-relay binary-streaming fallback works fully in-process —
`stream_to_peer` falls back to `ws_stream_send` (→ `SendBinaryDirect`, which the MockRelay routes
in-room) when there's no WebRTC peer. So file/shard BYTES actually transfer + decrypt + land on disk in
the harness — the data plane over the RELAY path is coverable; only the WebRTC-data-channel-specific
path is out of scope. Inspectors: `TestNode::file_meta(file_id)` (StoredFile row), `missing_file_ids()`.

**Server-join + MLS handshake (rung 2) sequence** (2-node, owner O + joiner J; room code == server_id;
default channel == `{server_id[..8]}-general`, non-public): J `JoinServer` → JoinRoom → relay
`RoomMembers` → J sends `ServerJoinRequest` direct to O → O adds `MemberAdded{J_master}` CRDT op, sends
`ServerStateSnapshot` + `SyncResponse` + `KeyRequest` direct → J adopts snapshot, completes join
(`ServerJoined`), sends `MlsKeyPackage` direct to O → O queues it, **the 2s `mls_batch_timer` fires** →
O `add_members_batch` → `MlsWelcome` direct to J (+ `MlsCommit` to existing leaves) → J `join_from_welcome`
forms its group. **Both leaves at the same epoch.** Then `SendChannelMessage` (non-public) → MLS-encrypt
→ `SendToRoomTopic` (mock treats as room broadcast) → receiver `mls.decrypt` → `ChannelMessageReceived`.
Owner is always the MLS coordinator in 2-node. **Sleep ≥~4-5s after JoinServer** so the batch timer
ticks AFTER the KeyPackage is queued (Welcome only goes out post-queue).

## Testing BACKFILL specifically (2026-08-03)

"Peer goes offline, sender acts, peer returns" does **not** test sync backfill — at least three paths independently rescue that peer, so the scenario passes with a broken backfill. This was caught the hard way while testing the link-preview backfill fix: the first test passed before the fix existed.

The rescuers: the sender's `pending_messages` queue (offline-but-has-session devices get queued, and attach handlers rewrite queued envelopes in place); the MockRelay's per-device offline buffer (`relay.buffered_count(dev)`, replayed on reconnect); and topic catch-up replay from `topic_buffers`.

The MockRelay keeps directs as the relay does (`handle_binary_direct_msg`): into a room someone holds, only from a sender in it (a target not in it is buffered for its next join of THAT room); into a room nobody holds, only for a target with no socket at all. A send pinned to a room the sender left, or to an empty room for a connected target, is lost in the harness as on the relay (`mock_relay_drops_the_directs_the_relay_drops`). Frames a test holds (`hold_direct`) are judged as they arrive, so `release_held` delivers them though the sender has left since (the relay took them in). A node just restarted is in no room until its `Connected` join flow runs: wait for `sees_peer` before a send the test needs live, or the relay drops it and only catch-up sync brings it.

Use a peer for whom backfill is the ONLY vehicle:
- `backfilled_member_gets_link_preview_through_channel_sync` — a member who JOINS AFTER the content exists. Nothing was ever addressed, queued or broadcast to them.
- `freshly_linked_device_backfills_dm_link_previews_from_its_sibling` — a device that did not exist at send time (`spawn_node_full` with a pre-seeded source-only device list). Seed it into `resolver::seed_self` only AFTER the activity, or the sender queues for it.

Both also assert the synced row VERIFIES against the digest of the card it now holds — the row a peer stores is the row it re-serves, so a row that cannot reproduce its own signed digest silently stops replicating. See [[feedback-backfill-test-isolation]].

## Pending server joins (rung 1, 2026-08-29)

A join into an all-offline server PARKS instead of failing (see `rust_sync_handler.md` /
`rust_swarm_event_loop.md`). Nine new tests, eight in `node/test_harness.rs` plus a wire-pin unit test
in `node/crypto_handler.rs`:

`parked_join_completes_with_zero_overlap`, `parked_join_rejection_reaches_an_offline_joiner`,
`late_member_does_not_reserve_a_parked_join`, `parked_join_redeposit_is_interval_bounded`,
`parked_join_with_a_bad_carried_device_list_is_dropped`, `discarded_parked_join_ignores_a_late_answer`,
`parked_twitch_gated_join_waits_for_co_presence_and_leaks_no_proof`,
`parked_nsfw_join_asks_for_consent_once_then_completes` (all `node/test_harness.rs`), and
`crypto_handler::tests::server_join_wire_is_backward_compatible` (the wire pin: asserts every new
`#[serde(default)]` field on `ServerJoinRequest`/`ServerJoinRejected` plus the new `ServerJoinResolved`
variant round-trips, and that a pre-rung-1 payload with none of the new fields still deserializes).
`parked_join_completes_with_zero_overlap` is honesty-proved: stub out the deposit and "A must admit B
from the ring" fails.

`join_fails_when_every_member_is_offline_then_succeeds_on_retry` was DELETED, since it asserted the
exact behaviour rung 1 replaces (a 15s failure), so it could not coexist with the new one.

**Two load-only races cost a round each, both "queued is not landed":** a node emits its event
(`ServerJoinParked`, or applies `MemberAdded`) the INSTANT the frame is queued on `ws_cmd_tx`; the mock
relay drains that queue on its own task. A test that (a) took the node offline right after the event
lost the still-queued deposit (`handle_command` drops everything from an offline node, exactly like a
dead socket), or (b) read the ring ONCE right after a node-state `wait_until`, failed 2/2 under the
16-way parallel run and passed alone. **Rule now baked into the harness:** after a NODE-state wait, an
assertion on RELAY state is itself a `wait_until`, see `expect_ring_request` / `expect_ring_resolution`
/ `expect_ring_parked_request` above; the mock inspector is a mutex read, so polling it is free.

**2026-09-05 additions.** Helpers: `restart_node(relay, node, master_tag, device_tag)` (takes the node off the relay, aborts its loop via `TestNode::into_storage`, respawns on the SAME DB through `spawn_node_on_db`, which now LOADS the existing Olm account + sessions like production; MLS state is restored by `run_event_loop`), `expect_quiet_group` / `agreed_epoch` (an epoch unchanged across two reads 2500 ms apart), `MockRelay::set_recording` / `recorded_frames` (count what a device puts on the wire), the pre-existing `RawSocket` used as a leaf-less or non-member presence. Tests: `three_member_live_join_lands_at_minimal_epoch` (epoch 2, one KeyPackage per joiner, a leaf repair costs exactly two), `parked_join_key_package_survives_a_restart_before_the_welcome`, `parked_join_completes_with_zero_overlap` (extended: buffered Welcome asserted, ready with nobody online, a pre-return message decrypted by the joiner alone), `empty_server_join_parks_within_the_short_window`, `join_with_a_silent_member_present_keeps_the_long_window`, the four fan-out sweep tests (`member_added_and_pledge_ops_reach_a_deaf_member`, `vc_state_signal_reaches_a_deaf_member`, `channel_typing_and_profile_update_reach_a_member_without_a_leaf`, `channel_file_header_reaches_a_member_without_a_leaf`) and `restricted_channel_history_and_files_never_reach_a_non_qualifier`. Lesson: a deaf node still forms a leaf through the targeted Welcome and syncs state on co-presence, so the leaf-less member that discriminates is a raw socket admitted from the ring by a legacy request; assert on delivered frames. Known intermittent: `call_signal_routes_to_friend_device_and_drops_unknown` (a pre-existing two-round Olm glare, about 1 in 10).
`expect_relay_drained` is the companion barrier for a NEGATIVE assertion ("nothing was published"),
which only means something once nothing from the handler under test is still in flight: it joins a
throwaway `barrier:{device}:{tag}` room and waits for the relay to confirm membership, since a node's
outbound commands ride one unbounded channel drained by one relay task, in order.

**Sleep budget raised 566s to 572s** for exactly one new sleep that has no pollable signal (an ABSENCE
proof: "the deposit never happens", which cannot be waited FOR). `reject_cancels_own_queued_request_no_refriend`
/ `readd_while_online_requires_fresh_consent` are PRE-EXISTING fixed-sleep flakes, proven failing at
HEAD before this work, unrelated to it.

Fleet cross-check (real app, real relay, zero overlap between the two peers until the very end):
`scripts/fleet_pending_join.ps1`, see `fleet_probe.md`.

## Join lock helpers (2026-09-28)

MockRelay keeps lock chains (`locks`, rule `relay_lock_put` = the relay's `relay_put`): `lock_chain`, `forget_locks` (relay restart), `put_lock` (a rogue client), `plant_lock` (a hostile relay). `create_server_and_wait` waits for the owner's first lock. `relay_tip`, `sealed_to_members(&relay, ..)` and `sealed_to_joiner(&relay, ..)` seal to the relay's newest door; `join_lock::test_door_secret(s)` (cfg(test)) hands a test any door this process made, which is how a removed member with a kept door is played. Tests `join_lock_*`.

## ID-1 roster and link helpers (2026-10-01)

`spawn_node_seeded(relay, master_tag, device_tag, friends, Option<Roster>)` merges a roster
into the node's own before start (`spawn_node_full`'s device tags become a legacy roster and
call it). `tag_kp`, `recovery_kp(master_tag)` (any key the master binds stands in for the
phrase), `protected_roster(master_tag, device_tags, at_ms)` (a recovery keeping those devices),
`legacy_roster`, `EIGHT_DAYS_MS` with `backdate_pending(store, master, device, at)` to pass seven
days on an observer's clock (`pending_seen` reads it; both use the roster's CURRENT base, as
the clock is per base since HOL-SEC-082). A "stolen backup" is a node seeded with the owner's stored roster
(`roster_book::load(&owner.store(), ..)`) under a new device tag. The resolver is shared, so
wait on it (in memory) for the shared view and check each node's own roster with
`known_devices`/`revoked_devices` (they fold its DB). Two devices of one master spawned
apart each start with a one-device roster; a third node that meets one before they count
each other folds that partial roster and unlinks the other device for EVERY node. Before
a third party meets them, `expect_siblings_counted(&[&b, &c], &master, &[&b_dev, &c_dev], 20)`. MockRelay models link codes (claim,
one-shot resolve, release, `taken`/`not_found`); a hostile relay is a `raw_socket` whose key is
`register_key`ed, reading frames from the wiretap and answering with `inject_direct`.
`spawn_presenter_in_data_root` puts a presenter's identity and DB in `HOLLOW_DATA_DIR`, where an
export reads them. Tests `authz_*` of ID-1 and `link_*`; the mutation script for these rules is
the untracked `tmp_id1_mutate.py` (repo root).


## The mock relay's inbox (ID-1R, 2026-10-02)

`WsCommand::JoinInbox { room_code, roster }` runs `RelayInner::show_roster`, the Rust twin of
`relay-uws/src/roster_book.h`: every roster shown for a master is folded into the one held in
`inbox_rosters` (with the relay's first sight of each pending join), the socket owns the inbox
only while its device is a member, a shown roster decides on its own, and a change drops every
owner it stops counting (`drop_inbox_owners`, `PeerLeft` to the owners left). The 0.11
master-signed list path is relay-only (the mock models 0.12). `relay.inbox_owners(master)`
reads who owns it; `relay.age_inbox_wait(master, device, ms)` moves the relay's first sight
back. To prove a device's OWN report reaches the relay, make the device it removes deaf to it
(`swallow_direct` + `set_broadcast_deaf`), or the removed device reports its removal itself.
To prove a node learned a removal ONLY from a co-member (the sync roster trade), also close the
relay's copy: `relay.silence_roster_check(node, master)` before the removal. The node's own
`roster_check` answer carries the relay's fold into its BOOK (`ingest_relay`, by design), and
whether that check runs before or after the removal is timing:
`w3c2_a_co_member_learns_a_removal_through_the_sync_roster_trade` failed 3 runs in 4 on the
Windows PC (Dec 10), never on Linux, until it was closed. Set every swallow before the removal
too: the mock checks a swallow when a frame is SENT, so a frame buffered for an offline node
before the swallow still reaches it on return.
Tests: `mailbox_requires_a_roster_that_counts_the_device`,
`authz_the_master_key_alone_never_owns_a_protected_inbox`,
`authz_a_removed_device_loses_the_inbox_at_once`; mutation script `tmp_id1r_mutate.py`.
## Hostile shapes from the phase B re-check (session 27, 2026-10-02)

- **The bare master id.** A node spawned with `device_tag == master_tag` logs in AS its master
  id; seeded with a protected owner's roster (`spawn_node_seeded(.., O_MASTER, O_MASTER, ..,
  Some(stolen))`) it is a master-key holder its roster does not count. Its honest code alone
  pulled the owner's sibling state before HOL-SEC-083.
- **A cold node is two things now.** The resolver keeps links AND the set of masters whose
  roster it holds, both process-global. A test that fakes "this member never met X" calls
  `resolver::forget_for_test(id)` (link + roster mark), never bare `forget`: a legacy joiner
  whose roster mark survived looks like a bare master id and is dropped.
- **A frame that decrypts as stale.** A flipped ciphertext byte decrypts as `Replay` (its key
  generation was used up); bump the PLAINTEXT epoch of a recorded member frame instead
  (MLSMessage: version, wire format, group id with a QUIC-style length, then the epoch u64).
  `set_recording` + `recorded_frames` + `frame_auth::unchecked_body` capture it.
- **A pull, not a push.** The DM online branch keeps recent DMs and re-sends them on the
  next `PeerJoined`, so a test that wants "only the peer's sync can bring it back" restarts the
  sender (`restart_node`) after the peer loses its copy (raw SQL delete in its DB).
- **What a node carried.** `TestNode::carried_to(device)` lists every Olm-lane message aimed at
  a device, delivered or not: the absence check for "we never told the stranger".
- The mutation script for these rules is the untracked `tmp_s27_mutate.py` (repo root).

## 0.14 relay levers (t14-deny-client, t14-relay, t14-rostercheck)

- **Operator denylist.** `MockRelay::deny_room(room)` tells every member `RoomDenied` and drops the room with no `peer_left`; joins and lock reads and writes of it are refused until `lift_room(room)` (members learn on their next try). `watch_scopes()` then `scoped(dev, scope)` count every frame a device sent scoped to a server, Olm frames included: the absence proof for "nothing leaves for a refused server". `confirmed_refusal(s)(dev, room)` read whether the node answered `RefuseRoom`. Tests `t14_deny_*`.
- **Presence batches.** `set_presence_lag(ms)` holds every presence frame up to `ms`, as the relay's 100 ms batch window can; `lose_peer_joined(dev, room, n)` loses the next `n` joins to a device, as dropped writes; `forget_silently(room, dev)` is a ghost eviction nobody hears; `set_quiet_rejoins` models a re-join that announces nothing. Tests `t14relay_a..h` (a lagged join and a lock move still talk both ways, a short answer that differs purges the dropped peer).
- **Roster check.** `WsCommand::RosterCheck` is answered by the relay's rule from `roster_check_vectors.json` (the C++ test replays the same file) over the mock's rooms and roster book; `roster_check_off` (a relay without it) and `roster_check_silent` (one that never answers) are the two levers, and `roster_checks` logs who asked about whom.
- **Fixed-sleep budget.** `harness_fixed_sleep_budget_does_not_grow` sums every fixed sleep in this file against `BUDGET_MS` (1,242,500 ms after t14-rostercheck); each track that adds absence waits raises it with a dated line saying why. Prefer polling a condition (`digest_busy`) to a fixed wait.
- **The Windows debug stack.** New loop or request arms must keep the swarm inside the 2048 KiB tokio worker stack in a DEBUG build (`rust_swarm_event_loop` "The Windows debug worker stack"); a harness test aborting with `0xc00000fd` on the PC alone is that, not a logic failure. Release builds never show it.

## Flakes closed in track b14-flakes (2026-10-31)

- **A restart waits for the old node's last connection.** `restart_node_with` used to sleep
  300 ms after aborting the loop; under load its store actors still held `messages.db`, and on
  Windows `md_break_and_repair`'s `remove_file` (errors ignored) then failed, so the stranger
  key opened the OLD database: `Failed to set performance PRAGMAs: file is not a database`
  (`md_recovery_a_sibling_converges_again_once_a_repaired_device_rekeys`). Tests now count
  open connections per path (`storage::messages::open_connections::count`, cfg(test):
  `MessageStore`, `ContentStore` and `migrate_auto_vacuum_once`, the only raw opens of
  `messages.db` under node/) and the restart waits until it reads 0, as a process exit would
  leave it. A new raw open of a node's database joins the count.
- **`expect_siblings_ready` also waits for the roster count** (`expect_siblings_counted`):
  two devices of one master are ready only once each holds a roster counting both, so a third
  node folding a partial roster cannot unlink one for every node. It reads each node's links
  from `DebugSnapshotReply.device_links` (the node's own pooled connection), never `store()`
  inside the poll. Six legacy-roster tests whose
  devices B and C are spawned apart (`dm_buffers_for_offline_real_sibling_device`,
  `device_revocation_cuts_off_and_ghost_fanout_holds`, `late_link_preview_...`,
  `leave_tears_down_...`, `moderation_action_converges_...`,
  `sibling_recovers_own_channel_messages_...`) call it right after C spawns. Tests that seed
  both devices with one roster (`spawn_node_full(.., Some(&[D1, D2]))`, one `spawn_node_seeded`
  roster) or leave a device out on purpose (stolen backups, floods, new devices) need none.
- **Name the frame the step made.** `authz_a_guest_shows_an_author_only_by_its_own_card`
  released M's swallowed directs before injecting the forged answer, so M's own late answer
  to the guest (with O's real card) could land first. The forged page rides `send_as`, which
  never passes the swallow, and the wait matches its empty page.
- **A device's `ServerJoined` is not the owner's admission.** `g13_hidden_sibling_drops_server_after_leave`
  (1 in 3 full PC runs) had B leave before the owner held its MLS leaf or a confirmed Olm
  session. Nothing was re-admitted: the leave never landed. The owner never got the op
  (`Encrypted message for <O> but peer unreachable`), so M's one span stayed open, and the
  hidden sibling, still finishing the announce-driven join, dropped the leave (`Ignoring
  CrdtOpBroadcast for unknown server`) and then joined. The test now waits for both devices'
  MLS leaves at the owner first. That product bug is OPEN (0.14 track):
  `leave_racing_a_sibling_announce_join_stays_left` reproduces it and is `#[ignore]`d until
  the fix; run it with `--ignored`, it must fail today.
- **Wait for the precondition the test names.** `g13_mesh_op_of_a_013_author_is_handed_on_to_nobody`
  once injected the mesh op before M had heard any sync frame from O, so M did not yet know O
  read digests and rightly handed the op on (PC full run). Since 0.14 nothing is handed on and
  the wait is gone; it checks M's carried log for the two injected ops only: a per-sender probe
  also counted M's own late op from admitting X.
- **No wall-clock budget a loaded machine cannot keep.**
  `a_session_save_behind_a_nonce_flood_settles_fast` judges the save's wait against the same
  actor's time for one backlog of notes in that run (4x plus 50 ms), under a 1.5 s ceiling
  (about 44 ms on the mini; a note 2 ms slower costs one backlog 2 s); the snapshot churn tests
  (`api/storage.rs`) commit through `SNAPSHOT_BETWEEN_STEPS` between every two steps instead of
  hoping a 2 ms writer thread wins the gap, and their overrides are per thread, since
  `cargo test` runs the two side by side.

## Flakes closed in track t15-deps-flakes (2026-11-16)

- **A committer's tree runs ahead of its wire.** A node merges its own commit, so
  `expect_mls_leaf` on the COMMITTER passes, before the commit frame leaves (it waits for the
  save, `AfterMlsSave`). Counting `mls_commits_from` right then read 0 for everyone
  (`g13w2f_the_last_upgrade_turns_standing_on_without_a_fork`: "admin 0, lowest id 0", 1 in
  30 on the PC, flaky on CI). Read the wiretap after `quiet_agreed_group` over the members,
  never after the committer's own leaf; the same order now holds in
  `g13w2f_a_rejoiner_goes_to_the_back_of_the_line`, `g13w2f_a_squatted_old_leaf_...` and
  `w2b_the_first_declaring_leaf_never_makes_a_stranger_the_only_leader`.
- **One node's lagging roster is per-observer blindness, never `forget`.** The md-mls scene
  (`md_mls_commit_before_the_roster`) used a global `forget` so o1 could not place the new
  device. The resolver is shared, so that hit every node: a roster ingest still landing
  linked it again for o1 (the held add merged instead of lapsing, "the held add outlived
  its bound", 1 in 30 on the mini), and the longer it stayed forgotten the likelier the
  friend disowned the leaf too and committed it out
  (`md_review_mls_a_restart_inside_a_held_add_still_heals_once_placed`, "the restarted
  device never read the new device"). The scene now calls
  `resolver::blind_for_test(o1, o2)` and the tests place the device with
  `unblind_for_test`; `resolver::disowns` honours the blindness (cfg(test) only; `blind`
  is a constant false in builds).
- **A bound on product timers comes from their constants.**
  `g13w2f_review_a_mixed_server_seats_a_joiner_past_two_old_admins_within_two_walk_steps`
  (was `_within_20s`; since 0.15
  `g13w2f_review_a_mixed_server_seats_a_joiner_at_the_first_admin_whose_leaf_predates_the_tally`) asserted a fixed 20 s for two silent walk targets, which costs two
  `WALK_STEP`s judged on 2 s batch ticks plus a commit tick, about 18 s at worst; a full PC
  suite took 20.046 s. The bound is now `2 * WALK_STEP + 13 s`, still far under the
  60 s bootstrap re-ask it exists to rule out.
- **`Instant` on Windows counts from boot.** `checked_sub(1 h)` fails on a PC up for less
  than an hour, so `.unwrap_or(now)` turned "due long ago" into "due now": test agers
  (`age_held_commits`, `join_hold::age`) silently aged nothing, and `lock_keeper::nudge`
  waited out its stagger after a removal. Even `earlier_by` (as far back as the clock
  allows) is later than asked on a box up for less than the wait, so "due now" marks are
  `types::Since::LongAgo` (t18: lock_keeper nudge and removed tip, file and asset asks,
  overlay re-asks, share Have rebroadcast and coexistence pause). `earlier_by` stays for
  test agers; `types::booted_moments_ago` makes a test thread's clock start moments ago.

## Mixed-version MLS nodes (a15-leader, 0.15)

`standing::knobs` (harness `G13w3Knobs`, cleared on drop) switch single devices: `OldLeaf` mints
0.12.2-shaped leaves, `NoRatchet` skips the ratchet, `Rule014` makes the device lead as 0.14.x did
(the declares guard in `Rule::admits`, `Duty::AnswerLegacy` fitness, the plain `may_repair_our_leaf`
gate, and KeyPackage requests that state no copy). Clearing `Rule014` mid-test models the update.
It covers the leader rules only, not every 0.14 difference (the deleted 0.14.1 heal order is not
modelled). Tests `a15_leader_mixed_*`.
## Flakes closed in track a16 rejoin-spare-ask (2026-11-26)

- **The owner's admission is not the joiner's `ServerJoined`** (the mirror of the b14 rule).
  `t15_a_member_readmits_no_leaver_on_a_spare_ask` (3 in 38 on the loaded VM, every retry
  of some full PC suites) waited only for the owner's fold to count J's rejoin, then sent J's second leave. J
  can still hold the owner's answer then ("Holding an answer to our join ... until the relay
  shows its lock"): J has no state, so `handle_leave_server` only drops the room
  (`drop_left_server`, the "Left room" right after the admission), hands no leave, and the
  join completes after it. A test whose joiner acts on the server waits for the joiner's own
  `expect_joined` first.

## Flakes closed in track e15-ar41 (2026-12-06)

- **A cut server's owner checkpoints on its own (part C, HOL-SEC-230).** Once a member
  witnessed it, the owner's tick writes the first checkpoint after any cadence op
  (admission, retire). `ar41_a_*` (built on a copy of the w3c1 setup without its
  `early_off`) failed 9 in 10 on the VM and 3 in 5 on the mini: the checkpoint folded the
  `DeviceRetired` the test then read from `op_log` ("the retire's window"; on a member, the
  first mint gone from the window list). On a lineage founded before the cut, the first
  checkpoint's clock (rule 3) also admits every post dated before it, so a post-gate
  assertion after an unplanned checkpoint proves nothing there; a server founded under the
  cut admits nothing by rule 3 since HOL-SEC-279 (`ar41b_checkpointed` turns part C on
  after a retire to test exactly that). A test that reads retires, windows or the post gate on a cut server calls
  `early_off(owner, true)` before the founding (as `w3c1_cut_server_by` does), and turns
  part C on only where the checkpoint is the subject.

## Waits that a duplicate or an earlier frame can satisfy (session 22, 2026-10-01)

Three load-only flakes in one session had one shape: the wait matched SOME event or frame,
not the one the step made. Receive events always emit (duplicates included, a public op
rides two transports), start-up re-announces profiles and rosters, and a kick sends other
members its removal op. So:
- Wait on the RESULT in the store (`wait_until` on the row: the profile's status, the
  member set), never "any `ProfileUpdated`" plus a sleep (12 tests still do; fix one when it
  flakes, as `animated_profile_media_hash_replicates_and_bytes_pull_on_demand` was). Same for
  sync: a join-time catch-up can backfill before the test asks, so poll the rows
  (`authz_backfill_refuses_a_post_by_someone_never_a_member`), never "a sync with new rows".
- A replay check names the replayed value (the card A event), not "any update".
- To re-inject what the relay held, hand over EVERY held frame to that peer in order, after a
  barrier: a round trip through the sender's loop (`live_server_state`) and its recorded frame
  count holding still (`authz_a_kick_from_before_a_rejoin_is_ignored`). Picking "the last
  encrypted frame" picks whatever landed last.

## Current tests (13)

Albums (Part C, 2026-09-17), sharing helper `send_album_files(node, dir, peer_id, server_id, channel_id, mid_prefix, kinds, caption)` (one `SendFile` per `kinds` entry, `png`/`gif`/other, caption on item 0, fixed `HARNESS_ALBUM` id) and `assert_album_row_verifies` (v3 signature over the stored row):
- `album_files_over_dm_persist_and_verify_album_id`: a still, a slow animated GIF and a still over a DM: every receiver row and live event carries the album, the caption stays on item 0, rows verify, and `order_us` stays in SEND order despite the GIF encoding slowest (guards stamping before the conversion hop).
- `album_files_over_channel_reach_live_and_backfilled_members`: a live member stores the album; a member joining afterwards backfills it through channel sync with the v3 signature intact.

Step 9C/9D added 6 more (2026-06-19), each negative-tested where it guards a fix:
- `sibling_recovers_own_channel_messages_from_present_member` (9C/C3) — a fresh-joining sibling recovers its
  OWN identity's channel history from a present member (verify-only: no code needed); also asserts `order_us`
  survives send→A→backfill→sibling with strictly increasing order (9C/C4).
- `moderation_action_converges_on_actor_sibling_without_restart` (9C/C2) — B role-changes then kicks V; B's
  sibling C reflects both WITHOUT restart (sibling moderation fan-out); also asserts a nickname change (with V
  online relaying).
- `sibling_nickname_fans_directly_with_no_relayer` (9D GAP-A) — M's two devices ALONE in a server; a nickname
  change reaches the sibling ONLY via the direct `fan_to_own_siblings` (no other member to re-gossip).
- `linked_sibling_resolves_both_devices_at_startup` (9C/C5) — a freshly-linked sibling resolves BOTH its own
  device + the imported source device → master at startup (so "Your devices" shows two).
- `offline_member_reconciles_server_deletion_on_reconnect` (9D tombstone) — member offline when owner deletes;
  on reconnect the deleted server is GONE (tombstone+grow-only-sync path; the MockRelay doesn't queue the
  removed one-shot). Faithfully negative-tested (owner hard-delete → member keeps server → fails).
- `server_create_auto_onboards_online_sibling` (9D create) — creator makes a server → its online sibling
  auto-onboards (sees it + decrypts a channel message via its new MLS leaf, formed by the sibling-re-add path).

Plus a deterministic `crypto::mls_manager::tests::keystone_regen_rejoins_owned_group_via_sibling_no_fork`
(unit, not harness) proving the keystone-regen sibling-re-add: friend decrypts the regenerated keystone's
message at the same epoch, no fork (must model remove-then-add — old+new leaf share credential).

The original 7:
- `server_join_forms_mls_and_channel_message_decrypts` — owner creates a server, friend joins, MLS group
  forms across both device leaves at the same epoch, owner's MLS-encrypted channel message decrypts on
  the joiner. Asserts every layer: member panel (UI, master-keyed, online) + raw CRDT master-keys + raw
  MLS device-leaves + live epoch + Olm status + decrypted channel row.
- `device_revocation_cuts_off_and_ghost_fanout_holds` — B revokes sibling C: C emits `SelfRevoked`, B
  emits `DeviceListUpdated`, B drops its Olm session to C, and a friend's later DM reaches live B but NOT
  the revoked-and-dropped C (ghost fan-out guard). Helper `seed_device_list_into_db` persists a real
  master-signed v1 device list (the precondition `revoke_own_device` reads).
- `call_signal_routes_to_friend_device_and_drops_unknown` — a 1:1 call invite maps via the whitelist to
  `CallInvite`, routes master→device to the friend's online device, and an unknown signal type is
  silently dropped.
- `dm_file_transfer_completes_and_decrypts` — full DM file send: FileHeader (Olm) + bytes (relay
  fallback) transfer, decrypt, and land on disk with the original contents; files row complete.
- `voice_channel_join_leave_and_signal_routing` — two server members, one joins a Voice channel (the
  other sees it in participants), a broadcast `audio_state` signal routes, unknown VC signal dropped,
  leave removes the participant. Plaintext fallback (no formed MLS needed).
- `recovery_pool_membership_forms` — initiator opens a pool, joiner joins + broadcasts RecoveryHello,
  initiator registers it as a member.
- `peer_fallback_recovers_own_sends_correct_direction` — A (single-device friend) + B/C (share master
  M). C sends DMs to A while B offline; B reconnects + C offline; B fires `DmSyncRequest{both_directions}`;
  A re-serves B's OWN stranded sends. Asserts (through the inspectors) B recovers all on the CORRECT
  sides (own sends `is_mine=true`, friend's `is_mine=false`), correct order, all signed. Guards the
  2026-06-18 `mine`-inversion regression: reverting `is_mine = !msg.mine` → test fails on wrong sides +
  sig-verify.

## Run

`cargo test --lib test_harness -- --nocapture` (the harness tests). Full suite: `cargo test --lib`.

## CI integration

The harness is CI-gated. `.github/workflows/ci.yml` (job "Test & Coverage") runs
`cargo llvm-cov nextest --lib --profile ci` on every push and PR — `--lib` EXECUTES the
`#[cfg(test)]` harness tests, so a failing harness test fails the job. The
`--ignore-filename-regex "(...|/node/|...)"` only excludes `node/` from the coverage PERCENTAGE, not
from running. Branch protection requires "Test & Coverage" → the harness gates merges to `main`. No
separate job needed.

**Load on the runner (2026-10-06).** The `ci` profile in `rust/hollow_core/.config/nextest.toml`
runs 16 test processes on a 4-core runner with coverage on. That was fine at 888 tests (206 s,
harness avg 7.4 s); after 0.12 it was 1,497 tests, 849 s, harness avg 19.7 s, and four to nine
harness tests failed all three tries with a dozen more flaky. nextest runs tests in name order, so
the harness (from about test 877 on) competes with ITSELF: the fix is the `harness` test group
(`max-threads = 4`, ci profile only), unit tests keep all 16 slots. Replayed locally: 16-wide =
854 s, 4 failed + 11 flaky; capped at 6 = 926 s, all green, harness avg 10 s, 4 harness retries;
4 was chosen for margin. **Reproduce CI locally** before touching that number: a coverage build,
the `ci` profile, 4 cores, an empty data dir. On the 16-core box `start /affinity F` around
`cargo llvm-cov nextest --lib --profile ci --no-report`, with `HOLLOW_DATA_DIR` set to a fresh
empty folder and OpenSSL's `bin` on PATH, matched CI to 5 s (854 vs 849 s) and failed the same
tests. **Caveat:** the harness tests are timing-sensitive (sleeps for the MLS batch timer,
Olm confirmation, etc.); a slower instrumented CI runner is a latent flakiness risk. **Deflake rule
(2026-07-15, from the `device_revocation_cuts_off_and_ghost_fanout_holds` two-strike flake): don't just
bump flat sleeps — convert them to poll-until-deadline loops (N × 500ms with a 20-30s ceiling, early-exit
on success) on the actual precondition** (e.g. all Olm directions "confirmed" via `olm_status`, tombstone
persisted via the `revoked_devices()` inspector) — flat sleeps proceed even when the precondition hasn't
settled, producing downstream "invalid MAC"-style failures that look like logic bugs. Runtime stays fast
(polls exit early); ceilings only pay out under instrumentation/parallel load.
