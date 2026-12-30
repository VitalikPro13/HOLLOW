# Swarm Event Loop — Central Dispatcher

The event loop in `swarm.rs` (~6,200 lines) is the heart of the Rust backend. It owns all networking state, dispatches every inbound and outbound message, manages encryption sessions, coordinates timers, and bridges the Rust layer to the Dart UI via `StreamSink<NetworkEvent>`. Every other `node/` module is a stateless handler that borrows from the loop's state.

Source: `rust/hollow_core/src/node/swarm.rs`

## Entry Point: spawn_node()

`swarm.rs:spawn_node(native_keypair, device_keypair, …)` is the only public function (re-exported via `mod.rs`). It receives the MASTER + DEVICE identities, crypto managers, and channel endpoints from the FFI layer, spawns background tasks, and returns the MASTER peer ID + a `JoinHandle`.

**Multi-device key routing (Phase 6, locked):** the **device** keypair drives the WS relay auth + the signaling register ONLY (distinct relay socket per physical device); the **master** keypair (`native_keypair`) drives everything else — the event loop's `local_peer_str`, MLS/server membership, message-content signing, and the DB passphrase. Rooms are master-derived (`inbox:{master}`, `dm_room_code`→master, `server_id`), so a device authenticates as itself yet sits in its identity's rooms. On a pre-multi-device install device==master (migration keystone) so it's behavior-neutral. See `rust_storage_db.md` "Multi-Device Foundation" + `node/resolver.rs` header.

**Initialization sequence:**
1. Clone the MASTER keypair for the event loop; derive `master_peer_id` + `device_peer_id`.
2. Spawn the signaling background task via `signaling::spawn_signaling_task(device_keypair, device_peer_id, …)` (DEVICE-keyed register).
3. Create the WS relay client via `ws_client::spawn_ws_client(…, device_peer_id, device_proto, …)` — DEVICE-keyed auth; connects to `wss://relay.anonlisten.com/ws`.
4. Derive `db_path` (from the global `data_dir()`) + `db_passphrase` (hex of the master keypair's first 32 protobuf bytes) and spawn the main event loop via `tokio::spawn(run_event_loop(…, master_peer_id, device_peer_id, initial_invisible, db_path, db_passphrase))`. **`run_event_loop` takes `db_path`/`db_passphrase` as PARAMETERS** (it no longer derives them from the global `data_dir()` internally) — so the headless multi-node test harness can inject per-node temp DBs and run several nodes in one process without colliding on the one process-global default DB. Production passes the same derived values → behavior-neutral.
5. Return `(master_peer_id, handle)` — the app's "my peer id" is the master.

**Test seam (`#[cfg(test)] spawn_node_mock`):** a cfg(test) twin of `spawn_node` that SKIPS the real `spawn_ws_client` + `spawn_signaling_task` and instead returns the injected WS channel ends `(master_peer_id, JoinHandle, ws_cmd_rx, ws_event_tx)`, so the in-process `MockRelay` (`node/test_harness.rs`) can route between several nodes with no network/TLS/auth. Used by the multi-node integration harness (Step 9B-i). Production `spawn_node` is untouched. See `reports/shipped/testing-and-tooling/MULTINODE_TEST_HARNESS_HANDOFF.md`.

Parameters received:
- `NativeKeypair` — Ed25519 identity for signing.
- `event_tx: mpsc::Sender<NetworkEvent>` — outbound to Dart via StreamSink.
- `cmd_rx / cmd_tx: mpsc::Receiver/Sender<NodeCommand>` — inbound from Dart FFI.
- `OlmManager` — vodozemac Olm encryption for DMs.
- `CryptoStore` — Olm session persistence.
- `license_key: Option<String>` — relay auth key.
- `initial_invisible: bool` — start in invisible mode.

## State Variables

The loop owns ~40 mutable state variables. They are NOT consolidated into a struct (deferred due to borrow checker constraints with crypto helpers that need field-level borrows). Each is passed individually to handler functions.

### Peer Tracking
- `ws_room_peers: HashMap<String, HashSet<String>>` — which peers are in which WS rooms. Key=room_code, Value=set of peer_id strings. Updated on PeerJoined/PeerLeft/RoomMembers/Disconnected.
- `synced_peers: HashSet<String>` — peers we have already triggered sync for this session. Prevents duplicate sync when both WS and signaling fire.
- `webrtc_peers: HashSet<String>` — peers with active WebRTC data channels. Updated via `NodeCommand::WebRtcPeerConnected/Disconnected`.
- `active_room: Option<String>` — the current DM room code.

### Encryption State
- `olm: OlmManager` — mutable Olm encryption manager for DM sessions.
- `mls: Option<MlsManager>` — MLS group encryption for servers. Created or restored from DB during init.
- `decrypt_fail_cooldown: HashMap<String, Instant>` — last session-kill time per peer. 5-second cooldown prevents rapid session thrashing when many in-flight chunks fail decrypt.
- `key_request_in_flight: HashMap<String, Instant>` — peers with an in-flight KeyRequest, timestamped. A bare `HashSet` (no timeout) previously stranded the flag forever when a handshake frame dropped (the relay never ACKs), so a session could never re-key without both peers restarting. Now mirrors `mls_bootstrap_requested`'s timestamped-retry idiom: guard with `key_request_is_fresh()` (`OLM_KEY_REQUEST_TIMEOUT` = 10s), not `.contains()`. A stale/absent entry allows a resend.
- `pending_messages: HashMap<String, Vec<String>>` — messages buffered while key exchange is in progress. Beside it, the loop's task-local route book (`olm_lane::RouteBook`, scoped by `with_carry_book`) keeps (a) the room a parked carry pinned (`pin_parked`, spent with the frame by `take_pin`), so a drained carry still goes to its pinned room (preferred over a room that shows the device, as `OlmLane::deliver` does) even when no room shows the device (a peer the relay hides from us); and (b) frames `send_encrypted_message` found no room for: they are routed BEFORE encrypting (no message key spent) and, unless `live_only`, held unencrypted (`hold_unrouted`) and handed back first by `message_ops::take_queued` at the device's next drain (PeerJoined/RoomMembers/new session, and since x2-hs286 also when an unconfirmed session is confirmed by a decrypted reply: a return drains only a CONFIRMED session's queue, so a queue that met an unconfirmed one used to wait for the next return). A pin is used only while we are still in its room (`ws_room_peers` holds it; the relay refuses a sender outside a room), and it keeps whether its frame leaves quiet (`OlmFrame::direct_as`: a live-only `Reach` carry, the HOL-SEC-286 ask, goes as a quiet direct the relay never parks or wakes a phone for, drained or not). Only a frame to a device we hold a session with is held, never one to a bare master id (G1) and never an answer to the device's own ask (`MessageEnvelope::answers_an_ask`: sync pages, shard answers, file headers, op sync replies; the asker asks again, and a page can be 24 MiB); a frame to an id with no session fails at encrypt as before. Bounded: 4096 entries of each kind and 16 MiB of held frames. `pending_messages` itself is bounded wherever it grows (`olm_lane::bound_queue` after every park, DM retry copy, queued envelope and pump requeue): 256 frames a device, 8192 frames and 32 MiB in all. Every full book or queue gives up the oldest frame of the heaviest device of the IDENTITY holding the most (`resolver::resolve`; devices are free, so a share is an identity's). Before x2-hs286 such a frame was encrypted, logged "peer unreachable" and dropped (a KeyBundle that beat the room's presence lost the SessionAck and, for a sibling, the whole queue).
- `pending_mls_key_packages: HashMap<String, Vec<(String, Vec<u8>)>>` — KeyPackages queued for batch MLS addition.
- `mls_bootstrap_requested: HashSet<String>` — server_ids for which we already sent a KeyPackage to the owner.
- `mls_decrypt_failures: HashMap<String, u32>` — consecutive MLS decrypt failure counter per server. Triggers recovery after 3.

### CRDT / Server State
- `server_states: HashMap<String, ServerState>` — all server CRDT states, keyed by server_id. Loaded from SQLCipher on init, each auto-joins its WS relay room.
- `pending_server_joins: HashMap<String, PendingJoin>`: joins in flight or parked, keyed by server_id. `PendingJoin` carries the Twitch proof, NSFW consent, the request nonce (`requested_at`), a `parked` flag, `last_deposited_at`, and our own signed `device_list` (see `rust_types.md` § PendingJoin). **Boot restore (pending joins rung 1):** at startup, every persisted row in state `"pending"` is loaded via `store.load_pending_joins()`, rebuilt with a freshly-built `device_list`, and inserted here with `parked: true` and NO 15s timer (a parked entry has already parked, so it waits indefinitely). Rows in state `"rejected"` deliberately get no RAM entry: they are a tile, not a join in flight. The room join itself happens later, in the `WsEvent::Connected` handler, same as every other room.
- `join_resolutions: HashMap<String, i64>` (pending joins rung 1): `"{server_id}|{master}"` maps to the newest `requested_at` this node has resolved or seen resolved. Written by the `ServerJoinRequest` arm on every verdict and by the `ServerJoinResolved` arm (max-wins), so a stale copy replayed out of the `~join` ring can never re-serve or undo a newer answer.
- `join_request_seen: HashMap<String, Instant>` (pending joins rung 1): `"{server_id}|{peer_str}"` maps to the last time we served a LIVE (non-parked) request from that device, gating the coordinator election to one responder unless the joiner's 4s retry fires (`JOIN_SERVE_RETRY_WINDOW` = 12s). A parked copy never touches this map.
- `awaiting_mls_after_parked_join: HashSet<String>` (pending joins rung 1): server_ids where the CRDT admission landed (a parked join completed) but the MLS leaf has not formed yet. Drives the "waiting for a member to finish setup" badge: inserted at CRDT completion (`PendingJoinUpdated{admitted}`), removed and `PendingJoinUpdated{ready}` emitted when `MlsWelcome` lands for that server. RAM only, so a restart between admitted and ready just drops the badge.
- `relay_catchup_done: HashSet<(String, String)>`: `(room, channel_or_topic)` pairs this CONNECTION has already requested `TopicCatchup` for; cleared on `WsEvent::SessionLost`. The join ring (`JOIN_TOPIC`) rides the same set, keyed `(server_id, "~join")`.
- `pending_sync_requests: HashMap<String, Vec<(String, String, i64)>>` — failed sync requests per peer, retried after session re-establishment.

### Sync Coordination
- `sync_coordinator: SyncCoordinator` — multi-peer fan-out sync. Collects connected peers for 500ms, then assigns channels evenly across them.
- `channel_sync_sent: HashMap<String, Instant>` — dedup for channel sync requests, prevents the same channel from being sync-requested multiple times within 5 seconds.

### File Transfer State
- `pending_file_streams: HashMap<String, PendingFileStream>` — files awaiting binary stream data. Key=file_id.
- `early_file_streams: HashMap<String, (PathBuf, u64, String)>` — WebRTC bytes that arrived before the FileHeader.
- `pending_shard_assembly: HashMap<String, PendingShardAssembly>` — chunked vault shard reassembly. Key="content_id:shard_index:sender_peer".
- `pending_shard_streams: HashMap<String, PendingShardStream>` — vault shards awaiting stream data.
- `pending_vault_downloads: HashMap<String, (String, usize, usize)>` ��� vault downloads waiting for remote shards.
- `pending_webrtc_sends: HashMap<String, (...)>` — pending WebRTC sends for retry on failure.
- `pending_ws_transfers: HashMap<String, WsTransferState>` — WS stream transfer reassembly state.

### Voice / Gossip State
- `voice_channel_participants: HashMap<String, HashSet<String>>` — key="server_id:channel_id", value=set of peer_ids in the voice channel.
- `voice_channel_gossip_mode: HashMap<String, bool>` — true=gossip, false=mesh per voice channel.
- `gossip_overlays: HashMap<String, GossipOverlay>` — gossip relay tree state per server room.

### Other
- `recovery_pool_state: Option<RecoveryPoolState>` — evidence recovery pool state.
- `is_invisible: bool` — invisible mode flag.
- `profile_broadcast_done: bool` — whether first profile broadcast has been sent.
- `pending_friend_requests: HashMap<String, i64>` — queued friend requests for offline peers.

### Rate Limiting
- `frame_budget: FrameBudget` (`node/frame_budget.rs`, 2026-10-07) — the per-sender-device token bucket (100 burst, 20/sec refill) plus what it implies on the send side. Our OWN devices are exempt (session 24): a new sibling's first sync bursts far past the bucket (friend lists, read markers, DM sync, signals) and every dropped frame was state the new device never got; harness `a_siblings_burst_is_never_rate_limited` (160 sibling copies, 67 lost without the exemption). A removed device no longer resolves to us, so it is limited like anyone. **Two buckets per sender (0.13, g13w3-ringbucket):** `Route::Direct` (0x06 frames addressed to us: Olm-carried answers, rosters, profiles, Welcomes) and `Route::Broadcast` (0x05 room and 0x08 topic frames, a ring replay among them), so a joiner opening a channel whose ring holds more than 100 of one member's posts still takes that member's roster and Welcome; harness `g13w3_a_joiner_past_a_full_ring_still_gets_its_welcome` (150 ring posts: with one bucket the joiner never took its MLS seat). A sender's ceiling is therefore 200 burst, 40/s across both, still bounded per sender.
- **A burst waits, it is not dropped (0.16, `node/frame_hold.rs`).** A BROADCAST past its bucket (topic or room frame) waits and leaves at the bucket's own 20 a second, unopened until its turn: 225 posts at once (450 frames, a post and its hint) are whole after about 18 s and nobody asks for anything. One queue per sender device, first in first out over its rooms and topics, so an MLS commit never passes the posts sealed before it; while it holds anything, that device's next broadcast waits behind it. A DIRECT frame never waits (calls, key exchange, answers, Welcomes); past its bucket it is dropped. `KeptQueue::next` -> `Limiter::next_event` hands waiting frames to the same arm as the relay's events, never two in a row while the relay has one; `Limiter::waited()` says the event in hand came that way (its token is paid). Everything is judged at its turn, as if the relay had been slow: seal, staleness, membership, mute, access. One extra rule: a server's MLS voice or typing signal that waited is dropped, as its Olm copy came straight here and a join taken after its leave would list somebody gone (a hint is kept; a meeting's signals are too, since they ride its group alone and have no such copy). **A change that comes before its post (`node/early_changes.rs`):** a reaction, or the author's edit, card or deletion from another device, passes the waiting post and names a row we do not hold. While frames of that server and topic wait it is parked, from the MLS arm and the Olm arm alike, if every gate that needs no row lets it through at that moment; the 100 ms `sync_dispatch_timer` throws it away once one of them closes and hands it to its ordinary live handler once the frames that waited when it came are gone (51 s at most). The author's own changes go right behind the post (`land`), and a post deleted that way reaches Dart with `duplicate: true`, so it alerts nobody. Bounds by person (devices we cannot place count as one): 1,024 frames and 2 MiB, 16 MiB in all, 4 on phones, 128 bytes a frame on top; past the whole bound the heaviest person loses its newest. Whoever lost a topic frame keeps no more of those until none of its waits, so the posts it lost are ONE stretch; its room frames (MLS commits) go on while there is room, as no repair asks for them. The relay session counts a frame when it is read off the socket, so a resume repeats none; a restart loses what waits (at most 51 s of a burst) and the start's catch-up brings it from any holder.
- **A drop is asked for again.** The limiter remembers each sender it dropped from (one entry per sender however much it sent, at most 1024; past that one entry of the identity holding the most goes, by chance among equals) and the topics of the dropped topic frames, with when the oldest was sealed (`Lost`, read before the signature check: good enough to choose an ask, never to judge a frame). Once that sender's buckets are FULL again, nothing of it waits, and not within 30 s of its last repair, the 100 ms `sync_dispatch_timer` owes three things. (1) The servers and the DM (`sync_handler::repair_after_drops`, up to 20 s later in a big server): a `DmSyncRequest` with the gap digest if it sits in our DM room, the DM pages it was asked for forgotten with it (`forget_dm_pages_asked`: the answer to one may be what was dropped), a `SyncRequest` for every server we share with it, and the DM copies we hold for it go out paced. (2) The channels (`node/drop_repair.rs`): each is asked of the DROPPED SENDER if a room shows it (`ws_room_for_peer`; the way back kept to a hidden peer outlives its leaving), as every member dropped much the same posts, by a `Slot::Aside` catch-up that no other catch-up holds back. Posts and every change to them ride their channel's topic, so a dropped topic frame names its channel and costs one ask; a dropped direct frame (an Olm copy) may be any channel's, so every readable channel is asked: named first, then on screen, then by newest activity, 4 a second a server (8 at once), 8 a second in all, so the last of 500 channels goes after about 2 minutes. A dropped room frame carries nothing a channel keeps. (3) A debt ends with the page that answers its OWN ask (by nonce, the last page of a chain), never with rows other pages bring: old history of the same author is not what was lost. An ask stands 300 s and is never repeated while it does (a slow line would upload the same rows twice); one that ended with nothing goes again 20, 60 and 180 s later, then once to another holder; after that, after 6 h or at a restart the debt is given up, and the ordinary catch-ups look for the rows. A sender that left: another holder at once (its own other device first), and the sender on its return. Removed, revoked or blocked: let go. Turns go to IDENTITIES first come first served, one channel a turn: with M identities ahead another waits M/4 s. Members of a server with more than 8 devices online wait a random while first (`spread`: online / 4 s, at most 150 s), again before each repeat and after the sender's return, so a sender gets about 4 asks a second from the whole server. Each ask names only that sender's rows from the newest one held from a second before the oldest lost frame was sealed (`LostRows`; a replay's frames, over 30 min old, are looked for by the gap digest instead). **Answers** (`Paced::Answer`) wait apart from the rest of their lane: at most 1 MiB of them is handed to `ws_client` and not yet written (`WsCommand::AnswerWritten` follows each one through its queue and gives its share back when dropped), one a person each round, whoever was answered longest ago first, so our own posts, DMs and call signals wait behind 1 MiB at most; 64 MiB (16 on phones) may wait in all, the identity waiting for the most losing its newest. Harness `bulk_*`. `repair_after_gap` asks for its channels through `SyncCoordinator`, with `register_owed` and `put_back`, which owe the next round. A device we cannot place (its roster may be what was dropped; never a revoked device or a master id) that sits in a room of a server we hold gets a `ProfileRequest` addressed into that server's room, whose answer carries its roster; the next repair then reaches it as a member (harness `g13w3_a_repair_asks_an_unplaced_member_device_for_its_profile`; the field log said `0 server(s)` and the joiner never got a leaf). Such an ask parked for a device that never sets up Olm is dropped at the 5-minute tick once the device is silent (`forget_stale_profile_asks`). In a door-locked server room only door provers are visible, so a stranger gets nothing; in an unlocked (legacy) room any stranger the relay shows us there is asked too, one frame per 30 s cooldown after a flood. Field cause: a phone back past the relay's grace got the relay's `offline_buffer` replay, the friend's pending-queue drain of the same DMs and the friend's sync answer within a second; the bucket dropped 99 frames including the answer and nothing asked again.
- **Our catch-up bulk stays inside the receiver's bucket.** At a non-sibling's return (`PeerJoined`/`RoomMembers` with `is_new`, via `ensure_olm_session_and_drain`), the queued DM copies (`DirectMessage`, edit, delete, reactions, `LinkPreviewSet`: already handed to the relay, which is replaying them right now) are HELD for 6 s (past the receiver's 5 s full refill); everything else goes paced at once. Pacing: 20 frames at once, then 10/s per device. A re-key (`on_session_ready`, `KeyBundle`) sends the queue and the held copies paced on the new session. A device that is out of reach (or without a session) when its turn comes gets everything back at the front of `pending_messages`. DM edits and late cards rewrite the held and paced copies too. Nothing in the queue is trimmed: the sender cannot tell a resumed session (ring replayed everything) from a fresh one (offline_buffer kept at most 100/500, JSON directs none), and a sync answer that would supersede a copy can itself be dropped at the receiver, whose re-ask then starts from a newer anchor. Harness: `a_friend_back_past_grace_gets_every_dm_once`, `kept_dm_copies_reach_a_friend_back_past_grace_inside_its_bucket`, `a_burst_past_the_bucket_from_an_online_friend_is_asked_for_again`, `a_resumed_ring_past_the_bucket_is_asked_for_again`, `a_flood_past_the_bucket_costs_one_repair_after_it_stops`.
- **Our asks and answers ride the same lane (session 3).** One lane per device holds `frame_budget::Paced` items in program order: `Kept` (an Olm envelope: queued copies and our carried asks; back in `pending_messages` when the device is out of reach or has no session, except one whose parked carry pinned a room, which goes there while we hold a session), `Answer` (a channel sync answer: lost then, the device asks again on its return, and never parked, since a page can be megabytes) and `Plain` (a frame the lane rule lets the relay read, a KeyPackage or its ask: lost when we share no room; without an Olm session it still goes at its pace). Paced: the per-server `SyncRequest` and KeyPackage ask/KeyPackage at `PeerJoined`/`RoomMembers` (`pace_carried`, `pace_plain`, `pace_plain_to_identity_of`), the coordinator's per-channel `ChannelSyncRequest`s, the repair asks of `repair_after_gap`/`repair_after_drops`, and our `ChannelSyncBatch` answers. A paced ask sits behind what already waits and never releases held DM copies. Our own devices skip the lane. Left unpaced on purpose: `SyncResponse` (one per ask, so it comes at the asker's pace, and a member back from away waits on its nonce for at most 10 s, `join_hold`), DM sync answers (at most two per ask), sibling backfill (siblings never limit us), every live frame (calls, typing, presence, MLS commits and Welcomes, MLS broadcasts). The paced Olm items are logged with the carried ones (`FrameBudget::note_carried`, test-only), so `carried_to` still sees them. Harness `a_return_to_a_server_of_many_channels_stays_inside_the_bucket` (61 channels: O sends J about 125 frames at its return; unpaced, J dropped 34 with its bucket for O paused).
- `vc_signal_rate_tokens: HashMap<String, (u32, Instant)>` — tighter sub-limiter for VC signaling (30 burst, 10/sec).

## Main Loop Structure

`swarm.rs:run_event_loop()` runs a `loop { tokio::select! { ... } }` that multiplexes over these channels and timers:

```
loop {
    tokio::select! {
        Some(cmd) = cmd_rx.recv()          => { /* NodeCommand from Dart FFI */ }
        Some(sig) = sig_event_rx.recv()    => { /* SignalingEvent (bootstrap peers) */ }
        Some(ws)  = ws_event_rx.recv()     => { /* WsEvent from relay client */ }
        _ = mls_batch_timer.tick()         => { /* MLS batch KeyPackage processing */ }
        _ = rebootstrap_timer.tick()       => { /* presence audits (each audited room every 10th tick) + Olm sweep (30s) */ }
        _ = sync_dispatch_timer.tick()     => { /* Fan-out sync coordinator (100ms) */ }
        _ = stream_progress_timer.tick()   => { /* File transfer progress poll (500ms) */ }
        _ = rebalance_timer.tick()         => { /* Vault rebalance + retention (30 min) */ }
        _ = rebalance_debounce.tick()      => { /* Event-driven vault rebalance (10s) */ }
        _ = gossip_rotation_timer.tick()   => { /* Gossip neighbor rotation (5 min) */ }
        _ = gossip_eviction_timer.tick()   => { /* Gossip dedup eviction (60s) */ }
        _ = gossip_exchange_timer.tick()   => { /* Gossip peer exchange (2 min) */ }
        _ = grant_sweep_timer.tick()       => { /* Temp channel-grant expiry sweep (30s prod, 2s cfg(test)) */ }
    }
}
```

All timers consume their immediate first tick during initialization so they do not fire at time=0.

**`grant_sweep_timer` (issue #32):** the grant predicate is LAZY (an expired grant already reads as denied); the sweep enacts consequences. A watermark (`grant_sweep_last_ms`, starts 0 so offline-expired grants reconcile once on the first tick) selects only (server, channel)s with a grant expiring inside `(last, now]`; each fires one `reconcile_subgroups_for_server(Some(cid))` (MLS leaf eviction), `auto_leave_invisible_voice_channels`, and a `ServerUpdated` so the expired member's own UI re-evaluates `me_can_see`.

## NodeCommand Dispatch (Dart FFI to Rust)

`cmd_rx.recv()` receives `NodeCommand` variants from Dart. The loop matches each variant and delegates to the appropriate handler module. Pattern: `module::handle_*()`.

### Message Operations (message_ops)
- `SendMessage` -> `message_ops::handle_send_message()` — Olm-encrypted DM.
- `SendChannelMessage` -> `message_ops::handle_send_channel_message()` — MLS-encrypted channel message.
- `EditChannelMessage` -> `message_ops::handle_edit_channel_message()`
- `EditDmMessage` -> `message_ops::handle_edit_dm_message()`
- `DeleteChannelMessage` -> `message_ops::handle_delete_channel_message()`
- `DeleteDmMessage` -> `message_ops::handle_delete_dm_message()`
- `AddChannelReaction` / `AddDmReaction` -> `message_ops::handle_add_*_reaction()`
- `RemoveChannelReaction` / `RemoveDmReaction` -> `message_ops::handle_remove_*_reaction()`

### CRDT / Server Commands (sync_handler)
- `CreateServer` -> `sync_handler::handle_create_server()`
- `CreateChannel` / `RemoveChannel` / `RenameChannel` -> `sync_handler::handle_*_channel()`
- `RenameServer` / `DeleteServer` -> `sync_handler::handle_*_server()`
- `UpdateServerSetting` -> `sync_handler::handle_update_server_setting()`
- `JoinServer` -> `sync_handler::handle_join_server()`
- `ChangeRole` / `ChangeRolePermissions` -> `sync_handler::handle_change_role*()`
- `KickMember` / `BanMember` / `UnbanMember` -> `sync_handler::handle_*_member()`
- `LeaveServer` -> `sync_handler::handle_leave_server()`
- `CreateLabel` / `DeleteLabel` / `UpdateLabel` / `AssignLabel` / `UnassignLabel` -> `sync_handler::handle_label_op()` with appropriate `CrdtPayload` variant.
- `SetChannelVisibility` / `SetChannelPosting` -> `sync_handler::handle_set_channel_*()`
- `SetNickname` / `SetTwitchUsername` -> `sync_handler::handle_set_*()`
- `RequestChannelSync` -> `sync_handler::handle_request_channel_sync()`
- `UpdateChannelLayout` -> `sync_handler::handle_update_channel_layout()`
- `PinMessage` / `UnpinMessage` -> `sync_handler::handle_*_message()`
- `SetStoragePledge` -> `sync_handler::handle_set_storage_pledge()`
- `RetryPendingJoin` -> `sync_handler::handle_retry_pending_join()` (4s; re-asks every room peer, which bypasses their coordinator gate)
- `CheckPendingJoinTimeout` -> `sync_handler::handle_check_pending_join_timeout()`: the live window elapsed (`only_if_empty` = the 3 s window, parks only if the room holds no other device; else 15 s); PARKS the join (deposits into the `~join` ring, emits `ServerJoinParked`), never fails it. `ServerJoinFailed` has no emitter anywhere any more.
- `DiscardPendingJoin { server_id }` -> `sync_handler::handle_discard_pending_join()` (pending joins rung 1): user gave up on a pending/rejected tile, drops the row, leaves the room, emits `PendingJoinUpdated{discarded}`.
- `RequestPendingJoinAgain { server_id }` (pending joins rung 1), inline in `swarm.rs`: loads the row via `crdt_store.load_pending_join()`, then re-runs `sync_handler::handle_join_server()` with the row's stored NSFW consent / Twitch proof and a FRESH nonce ("Request again" on a rejected tile).

### Social (social)
- `UpdateProfile` -> `social::handle_update_profile()`
- `SendFriendRequest` -> `social::handle_send_friend_request()`
- `AcceptFriendRequest` / `RejectFriendRequest` / `RemoveFriend` -> `social::handle_*_friend_request()`
- `SendTypingIndicator` -> `social::handle_send_typing_indicator()` (skipped if invisible)
- `SetInvisible` -> `social::handle_set_invisible()`

### Vault (vault_ops)
- `VaultUploadFile` / `VaultDownloadFile` / `DeleteVaultContent` -> `vault_ops::handle_vault_*()`
- `RequestShardFromPeer` / `StoreShardOnPeer` -> `vault_ops::handle_*_shard_*()`

### File Transfer (file_handler)
- `SendFile` -> `file_handler::handle_send_file()`
- `RequestFile` -> `file_handler::handle_request_file()`

### WebRTC (voice_handler / file_handler)
- `WebRtcPeerConnected` / `WebRtcPeerDisconnected` -> `voice_handler::handle_webrtc_peer_*()`
- `WebRtcSendSignal` -> `voice_handler::handle_webrtc_send_signal()`
- `WebRtcTransferComplete` -> `file_handler::handle_webrtc_transfer_complete()`
- `WebRtcSendComplete` -> `file_handler::handle_webrtc_send_complete()`
- `WebRtcTransferFailed` -> `file_handler::handle_webrtc_transfer_failed()`
- `WebRtcPingReport` -> `voice_handler::handle_webrtc_ping_report()`
- `WebRtcBroadcastReceived` -> `gossip_relay::handle_webrtc_broadcast_received()`

### Voice Channels (voice_handler)
- `CallSendSignal` -> `voice_handler::handle_call_send_signal()`
- `VoiceChannelJoin` / `VoiceChannelLeave` -> `voice_handler::handle_voice_channel_*()`
- `VoiceChannelSendSignal` -> `voice_handler::handle_voice_channel_send_signal()`

### Other
- `JoinRoom` — sets active_room, joins WS relay room, registers with signaling.
- `NotifyShutdown` — unregisters from signaling for all rooms.

## WS Event Dispatch

`ws_event_rx.recv()` receives events from the WS relay client. The match arms:

### Relay sessions (RESUMABLE_SESSIONS_PLAN.md 9.8, wave 1)
A socket is not a session. ws_client reports `Connected` (a FRESH session), `Suspended` (socket
gone, session held), `Resumed { gap }` (back on a new socket) and `SessionLost` (refused or
forgotten). Orders: a drop with a session gives `Suspended`, then `Resumed` or `SessionLost` +
`Connected`; a drop without one gives `SessionLost`, then `Connected`.
- **`Suspended`**: keeps EVERYTHING (`ws_room_peers`, `synced_peers`, calls, voice participants,
  throttles, asset/file asks, `pending_ws_transfers`); sends keep going into ws_client's queue.
  Emits `NetworkEvent::RelaySuspended` (Dart: Reconnecting, nothing lost).
- **`Resumed { gap: false }`**: no joins, no reconnect work, `RelayConnected`. The relay's fresh
  `members` per room run through the normal `RoomMembers` arm (vanished peers purge, `is_new`
  stays false for peers already synced). ONE exception, both gaps: our voice seats are said again.
  Presence follows the socket (relay `enter_grace`): the room heard `peer_left` at the drop and
  dropped our seat, which gates every VC signal we send it; we kept everything, so nothing else
  tells it again (Dec 2, `i15_media_desktop`: the sharer refused the watcher's every signal as a
  non-participant). `Resumed` only MARKS each non-forwarder room where we hold a seat
  (`seats_owed_after_resume`); the next `RoomMembers` for that room consumes the mark and announces
  against that FRESH list (`voice_handler::announce_seats_to_room`: MLS, a restricted channel's
  subgroup, plus Olm only to listed leafless viewers), never the list kept through the drop (it
  names devices gone meanwhile, which would get a buffered frame and a push wake, and misses ones
  that came). See `RoomMembers` step 8. Harness `vc_seat_returns_after_a_resumed_session`,
  `vc_seat_reaches_a_peer_that_arrived_during_our_grace`,
  `vc_seat_resume_never_reaches_a_peer_gone_during_our_grace`.
- **`Resumed { gap: true }`**: `sync_handler::repair_after_gap` first (re-arms `relay_catchup_done`,
  `join_hold.went_away`, topic + join-ring catch-ups per server room, `SyncRequest` + channel sync
  to each member device the rooms show, `DmSyncRequest` with a gap digest to each DM-room
  friend device), never a join; then `RelayConnected`.
- **Once-per-session gates** (`relay_catchup_done`, `answer_resent`, `synced_peers`,
  `key_request_in_flight`, `mls_bootstrap_requested`, `mls_welcome_grace`,
  `mls_epoch_hint_cooldown`, `join_hold`, the asset/file `asked` sets, `peer_auto_dl`, nick hold)
  reset ONLY in `SessionLost`; the fresh-session work (`door_rooms.on_connected`,
  `lock_keeper.on_connected`, pending-join lock reads, nickname claim, TURN, forwarder) runs ONLY
  in `Connected`. Neither runs on `Suspended`/`Resumed`.
- **`RelayConnected` timing**: a fresh session says Connected only when the relay answered its
  inbox join (`RoomMembers` or `RoomCapHit` for `inbox:{master}`, `awaiting_inbox_answer`), a
  resume says it on `Resumed`.

### WsEvent::Connected
- A fresh session: everything below, then `RelayConnected` on the inbox join's answer.
- Joins personal inbox room (`inbox:{peer_id}`).
- Auto-joins rooms for all known servers from `server_states`. The joins stay (ws_client also
  replays its own and drops an identical repeat): keeping one is always safe.
- Auto-joins DM rooms for all accepted friends from DB.
- Runs shard integrity verification (removes DB records for corrupt/missing shards).

### WsEvent::SessionLost
- Emits `RelayDisconnected`.
- Clears `ws_room_peers` entirely.
- Clears `synced_peers` — ensures full re-sync on reconnect (without this, peers skip sync because they're already in the set).
- Clears `key_request_in_flight` — allows fresh key exchange after reconnect.
- Clears `mls_bootstrap_requested` — allows MLS bootstrap retry.
- Keeps `pending_messages`: each device's queue drains on its next return.
- Cleans up in-progress WS stream transfers.

### WsEvent::PeerJoined { room, peer_id }
Critical path — triggers most of the sync machinery:
1. Adds peer to `ws_room_peers[room]`.
2. Recovery pool: sends inventory to peer if recovery room.
3. Share: broadcasts Have bitmap to peer if share room.
4. Triggers event-driven vault rebalance for server rooms.
5. Updates gossip overlay (adds known peer, maybe connects as neighbor).
6. If `synced_peers.insert(peer_id)` returns true (first time this session):
   - Sends own profile (with invisible flag).
   - Initiates Olm key exchange if no session exists, only with a device `keyx_reach::may_start` relates to us (ours, a member's by a server we hold, a bound leaf of a group of ours, a friend's or one we asked; never revoked or blocked) or one we queued sends for; a stranger in the same room gets nothing (HOL-SEC-236). The RoomMembers twin applies the same gate. A relationship that begins later (a seat, an admission, a placement) is keyed by the loop head's `keyx_reach::Watch` -> `ask_related_online`, since arrival came first and asked nothing.
   - If Olm session exists: emits SessionEstablished, hands pending_messages to the frame budget (DM copies held 6 s, the rest paced; a sibling's at once), flushes pending_sync_requests.
   - For each shared server: sends CRDT SyncReq (always plaintext — MLS epoch may be stale after reconnect), registers for channel sync via coordinator, requests MLS KeyPackage if coordinator. These asks, and the coordinator's per-channel asks, are paced through the device's frame budget lane (see Rate Limiting).
   - Re-broadcasts voice channel joins to reconnecting peer.
   - Sends DmSyncRequest for DM history (only here, `is_new`; the friend's answer side asks back, see `DmSyncRequest` below).
   - Requests proxy profiles: for offline server members without cached profiles, sends `ProfileRequestFor` to this peer (max 10 per PeerJoined). Relayed profile includes avatar but no banner.
   - **Sibling server re-announce (2026-06-19):** if the joining peer is in our OWN inbox (`inbox:{master}` — only our own devices ever join it), RE-ANNOUNCE every non-deleted `server_states` entry to it via `SiblingServerAnnounce`/`SendDirect`. Closes the offline-reconnect gap (`SiblingServerAnnounce` is a one-shot live msg; a sibling offline at create/join never learned the server). Receiver is idempotent.
7. **OUTSIDE the `is_new` guard (runs every PeerJoined):** server-join request if `pending_server_joins.contains(room)`; the friend request/removal/accept drains (one-shot `.remove()`); and the **DM-room co-presence Olm re-key (2026-06-23):** if `!olm.has_session(peer_id) && room == dm_room_code(local_master, resolve(peer_id))`, send a fresh `KeyRequest` (bypassing the freshness gate) + set `key_request_in_flight`. THIS is the prompt heal for the friend-handshake Olm wedge — the friend-request inbox-leave can drop the accepter's KeyBundle (requester in no shared room yet) → one side never builds a session, the other defers forever (was only healed by the 30s sweep). Gated on `!has_session` (not `!has_confirmed_session`) so only the wedged/deferred side kicks. Siblings never join `dm_room_code(M,M)` → no sibling regression.

### WsEvent::PeerLeft { room, peer_id }
1. Removes peer from `ws_room_peers[room]`.
2. Share: drops peer from peer_have + frees in-flight chunks.
3. Recovery pool: tracks member departure.
4. Triggers event-driven vault rebalance.
5. Updates gossip overlay (removes peer, picks replacement neighbor).
6. If peer no longer reachable via ANY room: removes from `synced_peers`, emits PeerDisconnected.
7. **If the peer IS still listed in other rooms: re-joins those rooms** (`WsCommand::JoinRoom`) to refresh their membership snapshots — those entries may be STALE leftovers from the peer's earlier connection (the relay only sends PeerLeft for rooms a connection is currently in), and stale entries used to pin a quit peer "online" forever.

### WsEvent::RoomMembers { room, peers }
Fires when we join a room — provides the full member list. This is the relay's AUTHORITATIVE snapshot for the room. Similar to PeerJoined but for all members at once:
1. **Diffs the old room set against the new one** — peers that vanished are stale entries from a previous connection of theirs; for each, re-runs the global reachability check and emits `PeerDisconnected` (+ `synced_peers.remove`) if they're gone from every room. (Self-healing presence — generalizes what mobile resume rejoin did accidentally.)
2. Replaces `ws_room_peers[room]` with the new set.
3. Initializes/updates gossip overlay if server has 6+ members.
4. On first RoomMembers event: broadcasts profile to all peers.
5. For each peer: same sync logic as PeerJoined (CRDT sync, channel sync registration, Olm session establishment, DM sync). The DM sync ask here stays inside `is_new`, as in PeerJoined: a listing cannot tell a friend back in a fresh session from a session resume that changed nothing, and a resume without a gap must run no DM catch-up (`zombie_window_loses_no_dm_post_or_crdt_op_either_way`). A friend whose leave and return we missed (hidden, suspended, a silent drop) is caught by the ask BACK (see `DmSyncRequest` below), not by presence.
6. **Sibling server re-announce (reconnecting side):** mirror of the PeerJoined re-announce. RoomMembers fires on the device that JUST reconnected and lists peers already present, so PeerJoined never fires for them here — without this branch, servers created/joined while WE were offline would never sync back. If a listed peer is in our `inbox:{master}`, re-announce every non-deleted server to it via `SiblingServerAnnounce`.
6b. **The `~join` ring (pending joins rung 1).** Read once per connection, by BOTH roles that need it: a MEMBER collects parked requests + other members' resolutions it missed, and a JOINER (not in `server_states` at all, so it cannot ride the per-server block above) collects the resolution addressed to it. Gated on `relay_catchup_secs() > 0 || pending_server_joins.contains_key(room)` and deduped through `relay_catchup_done.insert((room, JOIN_TOPIC))`; requests `WsCommand::TopicCatchup { max_age_secs: 0 }` (no watermark; unlike channel frames, an OLD join request is exactly the one to want). Members never SUBSCRIBE to `~join`: live joins stay unicast, the ring is read-by-catch-up only. Immediately after, a STILL-PARKED join of our own re-deposits its copy (`sync_handler::deposit_parked_join` + `upsert_pending_join`) but only once `now - last_deposited_at >= REDEPOSIT_INTERVAL_MS` (12h): the ring is 200 frames shared by every joiner of that server, so a joiner that flaps every minute would own the whole thing.
7. **OUTSIDE the `is_new` guard (2026-06-23) — REQUIRED twin of the PeerJoined out-of-guard block:** the friend request/removal/accept drains AND the DM-room co-presence Olm re-key (see PeerJoined #7). Both MUST be out of `is_new` because RoomMembers fires for a peer ALREADY present when WE join/reconnect → `is_new=false` for an already-synced peer. Two bugs this fixed: (a) a **re-add while online** never delivered (the queued FriendRequest drain was inside `is_new`, peer already in `synced_peers`); (b) the friend-handshake Olm wedge where the wedged side learns of the peer's DM-room entry via RoomMembers, not PeerJoined.
8. **Our voice seats, against this fresh list (Dec 3).** If `Resumed` marked the room (above) and we are not hidden, the whole room hears our seats once (`announce_seats_to_room`). Every device NEW to the list (`arrived`, a fresh session of ours after `SessionLost` included, since that clears `ws_room_peers`) gets a per-device Olm carry through `reannounce_voice_seats` unless the room announce already carried to it. Both pass `may_hear_our_seat`: a server room = member AND `can_see_channel` (no state = nobody, J3/D4); a meeting = a device seated in its group (`conference::seated`), never a knocker. While hidden (`ws_client::backgrounded()`) nothing goes. When we show again the relay lists only rooms whose presence changed meanwhile, so a quiet room's mark has no `members` to wait for: the seat sweep tells its devices 3 s after we show. `SessionLost` clears the marks (the fresh session lists everyone as `arrived`). A listed device that may not hear a seat YET is told by the loop head's seat sweep once it may, and a seat heard before we can judge it waits there too (`voice_seats::Seats::sweep`, 500 ms with `unseat_unqualified`, and once right before our own voice join). Harness `vc_seat_returns_after_a_lost_session`, `vc_seat_waits_while_our_resumed_session_is_hidden`.

### WsEvent::Message / DirectMessage { room, from, data }
The main incoming message path:
1. Rate limiting: token bucket check on the relay-stamped `from` (100 burst, 20/sec per peer; our own devices exempt, `Limiter::take`), BEFORE the seal check and the parse, so a frame past the bucket costs a map lookup, not an Ed25519 verify (2026-10-08: the old verify-then-drop order cost ~10 ms per dropped frame under coverage, and a 300-frame burst outran the harness flush on CI). Past the bucket a broadcast waits its turn in `frame_hold` and a direct frame is dropped, remembered for one repair once the sender stops (see Rate Limiting above).
2. `frame_auth::open` against `from`'s key, then parses JSON as `HavenMessage`.
3. **Recovery interception:** if message is a Recovery* variant, handle inline and `continue`.
4. Otherwise (Hollow Share's frames no longer parse at step 2 since its removal, Nov 2026): passes to `handle_incoming_request()`.

### WsEvent::BinaryDirect { room, from, data }
Binary stream data. Passed to `ws_stream_transfer::ws_stream_receive()`. If complete, dispatches to `file_handler::handle_completed_stream()`.

### WsEvent::LicenseError / RoomBudgetUpdate / RoomCapHit
Forwarded directly to Dart as NetworkEvent variants.

### WsEvent::RoomDenied / RelayDenied (0.14 operator denylist, `node/relay_denial.rs`)
`RoomDenied { room }` is taken only for a room that is OURS to refuse (`relay_denial::ours_to_refuse`:
a held server, a pending join, a leave the leave book holds, a meeting): anything else
is logged and ignored, so a relay cannot use a refusal to cut an inbox, DM, own-device, forwarder,
link or share room. For a server we are a member of, `UnsentOps::refused` saves a mark below every op
made since (`node/unsent_ops.rs`, `MARGIN_MS` 60 s below the refusal, survives a restart);
`relay_refuses` then tells ws_client `RefuseRoom`, records the denial (`Denials::deny`), freezes the
server's MLS groups (`MlsManager::set_frozen`: no commit, no KeyPackage, queued changes kept, a
lift converges without a fork) and emits `NetworkEvent::ServerUnavailable`. While refused
the sealing stage drops every frame scoped to that server through this relay whatever room it would
ride (checked twice; a refused carried frame is released unencrypted, never left in the carry book),
its files and vault repairs are served to nobody, and nothing is deleted. Only the member list of a
room the client is probing lifts a refusal; on the lift our ops from the mark go to our own devices
and, paced, to the member devices the room lists, two members are asked what we missed, a deleted
server's tombstone goes to its members, and the mark ends only once a member device was handed the
ops. A server or meeting left, given up or deleted while refused is forgotten (a pending leave lands
on the lift). `RelayDenied { kind }` (our login or network) only reaches Dart as
`NetworkEvent::RelayDenied`; ws_client itself holds the 6 h jittered retry. Harness `t14_deny_*`.

### A server's home relay (0.14.2, HOL-SEC-211, `node/home_relay.rs`)
A server names the relay it lives on in the owner-only setting `home_relay` (canonical
`host[:port]`, port only when not 443; `home_relay::canonical` and Dart's
`normalizeRelayHost` share test vectors). `ServerState::home_relay()` counts it only when
the anchor owner's own op wrote it (register actor), else no home. The loop's relay
comes from `ws_client::relay_home()` (task-local `DialedRelay { auth, home }`; `auth` is
the host ring control signs, `home` the canonical form). `home_relay::sync` runs right
after `load_server_states` (which never joins an elsewhere room) and on every loop turn:
a server whose home is not ours gets the `Denials` mark `Elsewhere`, so the sealing stage
drops everything scoped to it exactly as for an operator refusal (room join, lock
get/put, frames, carries), ws_client leaves and refuses the room, its MLS groups freeze,
and `NetworkEvent::ServerElsewhere { relay, owned }` goes to Dart whenever the relay
changes (`relay: None` when it lives here again). `home_relay::settle` does the same for
a pending join the moment its answer folds, before completion sends anything. Unlike a
refusal, `Elsewhere` is never probed, never lifted by the relay, and `deny` never
overrides it. The owner names a missing home once: at creation, or on the batch tick
behind `sets_missing_join_key`. Nothing moves a home in 0.14.2 (MULTI_RELAY_CLIENT_PLAN
§13). Harness `i151_*` (two `MockRelay::serving` relays, `move_node`).

### WsEvent::RelayRosterCheck / RosterChecked (0.14, `node/roster_check.rs`)
Whether the relay answers `roster_check`, then its answers. The book is RAM only, one per node loop
(a restarted loop starts empty), every table bounded by our own asks: an answer stands `FRESH`
(60 s), one ask per master per `ASK_EVERY` (5 s), a decision waits up to `WAIT` (5 s), a held
master's roster is re-checked in the background at most every 10 min. The relay's statements are
verified and merged under the recovery key OUR rosters chose (the relay can withhold a removal, never
invent one or pick the key). No KeyPackage reaches a foreign device the merge does not count (the
Legacy re-bootstrap included; one for a device not judged yet is held, fair per server and package
owner, dropped only when the merge removes the device); every server Welcome waits for its sender to
be confirmed and is refused when the merge removes one of its leaves; a first-sight roster from a
server room is held until the relay's copy is merged in. A relay without the check keeps the old rule.

## Incoming Message Dispatch: handle_incoming_request()

This ~3,600-line function handles all `HavenMessage` variants after WS delivery. It performs two layers of dispatch:

### Layer 1: Plaintext HavenMessage variants
These are handled directly in `handle_incoming_request()`:

**Crypto handshake:**
- `KeyRequest` — **authenticates the frame first** (`verify_key_exchange` + device-list check; unsigned is REFUSED, `REQUIRE_SIGNED_KEY_EXCHANGE` = true), then generates a one-time key and responds with a DEVICE-SIGNED `KeyBundle`. Authentication matters here specifically because this handler TEARS DOWN a working session — unsigned, it was a remote session-reset primitive against any peer. See `rust_crypto.md` → "Authenticated key exchange".
- `KeyBundle` — **verifies the DEVICE signature, recipient binding, freshness, and device-list membership before touching the ratchet** (this is the fix for the reported relay MITM — unauthenticated, the relay could substitute its own Curve25519 keys). Then creates the outbound Olm session and drains pending_messages. **No glare deferral (s43):** the arm always builds its session from a verified bundle; `OlmManager::open_prekey` settles true glare (the LOWER DEVICE keeps its session, compared device id vs device id, never the local MASTER). `key_request_in_flight` and KeyRequest targets are device-keyed.
- `Encrypted` — decrypts via Olm (PreKey or Normal message type), then falls through to Layer 2. **Every inbound death site on this path is sender-tagged logged (2026-08-08 — the fwd-signal blackhole was only diagnosable from log ABSENCE):** WS entry frames failing UTF-8/HavenMessage parse (these payloads are always HavenMessage JSON; binary chunks ride 0x02/BinaryDirect), base64-decode failures, PreKey-missing-identity-key, the prekey-with-existing fallthrough, the both-paths-failed PreKey drop (log UNGATED; only the re-key keeps the 5 s cooldown — a burst used to go completely dark), and a decrypted payload failing MessageEnvelope parse (which is silently MISROUTED into the legacy raw-text-DM fallback — version skew's signature; logged when the payload looks like JSON). Same treatment on both fetch.rs lanes; the MLS parse-fail log carries group + sender leaf. The VPS forwarder's logs stay identity-free BY DESIGN (zero-metadata doctrine).

**CRDT sync (plaintext):**
- `SyncRequest` — computes delta from op_log, responds with `SyncResponse`.
- `SyncResponse` — persists ALL incoming ops via `insert_crdt_op` (op_log is skip_serializing, so without this sync-merged history is RAM-only and lost on restart), merges via `merge_ops(&incoming_ops)`, handles pending server joins. Join completion also runs when `applied == 0` if a join is pending (a `ServerStateSnapshot` may already carry everything). The pending-join skeleton does NOT seed the responder as Owner (name reg zeroed, member/role seeds stripped; real name/owner come from `ServerCreated` in the op log). On completion: `crdt_store.delete_pending_join(server_id)`; **if the completed join was `parked`** (pending joins rung 1), emits `NetworkEvent::PendingJoinUpdated { server_id, state: "admitted", reason: "" }` BEFORE `ServerJoined` (so the pending tile turns INTO a server rather than blinking out) and inserts into `awaiting_mls_after_parked_join`: the join is real and browsable but the traffic is unreadable until the MLS leaf forms on next co-presence (`MlsWelcome`, above, fires the matching `"ready"`). After join completes: post-join proxy-profile backfill (`ProfileRequestFor` to the responder for offline members without cached profiles, cap 10).
- `ServerStateSnapshot` — full authoritative server state sent by the join responder BEFORE the op log (op logs compact at 1000 ops / can have pre-persistence history loss, so op replay alone can't reconstruct a server). SECURITY: only honored while `pending_server_joins` contains the server — an established member never lets a peer overwrite its state. Verifies `state.server_id` matches, re-keys the HLC, persists, inserts into `server_states`.
- `CrdtOpBroadcast`: validates permissions per-payload type AGAINST `op.author` (never the transport sender, since ops can be relayed); self-leave `MemberRemoved { peer_id == op.author }` always allowed; applies op, forwards to other members, emits specific NetworkEvent per payload. **The ingest body was extracted VERBATIM (2026-08-29) into `async fn apply_remote_crdt_op(..)`** so a `ServerJoinResolved` ring frame's carried `MemberAdded` op can never become a SECOND, weaker ingest path: it calls the same function this arm calls, gates included (`op_allowed` on the op's author, `insert_crdt_op`, the payload's own event, one re-flood).

**Server join flow (attribution + parked rules rewritten 2026-08-29 for pending joins rung 1):**

**2026-09-05 additions.** (1) The parked branch, after every gate and the `MemberJoined` emit, decodes the carried `key_package`, requires `MlsManager::key_package_identity(kp) == peer_str` (else a `[HOLLOW-SECURITY]` drop) and queues `(peer_str, kp)` into `pending_mls_key_packages[server_id]` when we hold the group or are the owner (lazy `create_group`); no group and not owner = the leaf waits for co-presence (logged). (2) Batch tick: phase 0 sweeps `mls_welcome_grace` (armed on `CommitApplyOutcome::Evicted`, cleared by a Welcome and on `Disconnected`; after `MLS_WELCOME_GRACE` 6 s with no group it requests one bootstrap and stamps the throttle); phase 2 addresses the Welcome for an UNREACHABLE device into the server room by name (`send_message_to_peer_in_room`) so the relay buffers it FIFO behind the snapshot and SyncResponse. (3) SyncResponse arm, join completion: a parked row that carried a package sends nothing and arms throttle + grace; otherwise the bootstrap KeyPackage (minted once) goes to `server_bootstrap_target` via `send_raw_to_identity` and stamps the throttle only when it reached a device, else raw to the responder unstamped. After a server-group Welcome that clears `awaiting_mls_after_parked_join`, `request_channel_catchups` is re-issued. (4) `ChannelSyncRequest`, `ChannelSyncProbe` and the `FileRequest` channel arm gate on `crypto_handler::channel_readable_by` (membership-or-public AND `can_see_channel`), a refusal returns; wiki `security_write_gates` section 7. (5) The `MemberAdded` and auto-pledge `CrdtOpBroadcast` twins are sent UNCONDITIONALLY alongside the MLS copy (the old `else` never reached a leaf-less member); content and ephemeral signals elsewhere use `crypto_handler::leafless_member_devices`.
- `ServerJoinRequest`: **ATTRIBUTION FIRST, before anything reads the joiner's identity.** A PARKED request is read out of a TTL ring by a member that has never been online with the joiner, so `resolver::resolve(sender_device)` hands the device straight back: every gate downstream (ban, private, cap, the `MemberAdded` key) would then be computed against a device id, not the joiner's master. So the request now CARRIES the joiner's own `device_list: Option<SignedDeviceList>`. When present: it must pass `verify_device_list` (sig + pubkey/master_peer_id binding) AND the relay-authenticated sender device must be listed in `devices` and NOT in `revoked`; a PRESENT-but-BAD list is a DROP with no fallback to the resolver (`if list.is_some()` must never be the bypass, mirrors the `FriendReject` carried-list rule). A valid list is ingested through `ingest_device_list()` (the same path every other carried list uses) and `member_master = list.master_peer_id`. An absent list (a pre-parked-joins client) falls back to `resolver::resolve(&peer_str)`, byte-for-byte the old behaviour, which only ever worked once the two had actually met.
  - `is_sibling` (a same-identity requester, exempt from the strangers-only gates below) is checked first.
  - **`parked` copies are held to stricter rules than a live one** (it was written into a shared ring, possibly days ago, read by whoever happens to come back): already-a-member gets a no-op (either already resolved, or the joiner's own live re-request on co-presence is the right rebuild path); `join_resolutions[{sid}|{master}] >= requested_at` skips it (somebody already answered this exact ask or a newer one, and the answer rides the SAME ring so every catch-up sees it before the request); on a Twitch-gated server it returns SILENTLY (the parked copy carries no proof by design, so it is not actionable: no reject, no ring write, the joiner's live re-request on co-presence carries the proof and runs today's gate unchanged).
  - **`!parked` (live) copies** run the **COORDINATOR GATE**: gated on `crypto_handler::elect_server_coordinator` over the CRDT members minus the joiner, UNLESS this is a REPEAT ask inside `JOIN_SERVE_RETRY_WINDOW` (12s, tracked in `join_request_seen`, keyed by device; parked copies never touch this map), in which case every member serves (that is the joiner's 4s `RetryPendingJoin` escalating, and it rescues a join whose elected coordinator's socket died). Siblings are never gated.
  - **Ban / Twitch / owner-verify gates now key on `member_master`, not the raw sender string.** The old device-keyed ban check would have let a never-met banned stranger straight through on the parked path. Each early-`return`s via `sync_handler::send_join_rejection` with a prefixed reason.
  - INSIDE `if !already_member`: **private gate** (`state.is_private()` -> `server_private:{name}`) then **NSFW consent gate** (`state.is_nsfw() && !nsfw_confirmed` -> `nsfw_confirm:{name}`, a QUESTION not a rejection, see `is_interactive_reason`) then **member-cap gate** (`server_full:{name}:{max}`). On success: `MemberAdded` op authored and applied (display name from the master id), persisted, broadcast MLS-first with the plaintext `CrdtOpBroadcast` fallback (this site is one of the eight `feedback_mls_first_fallback_dead_targets` sweep candidates still using the `if !mls_sent` shape; covered here because the ring resolution's `op_json` is the actual convergence path for an absent joiner).
  - Snapshot, `SyncResponse` and every reject now go via `send_message_to_peer_in_room(server_id, joiner_device)`, the DETERMINISTIC server room, never a presence lookup, so the relay buffers them for an absent (parked) joiner and replays on their next join of that room. That buffered pair is how a parked join completes with nobody online.
  - Every final verdict (reject or admit) publishes `ServerJoinResolved` into the ring via `sync_handler::publish_join_resolution` when `requested_at != 0 && catchup_secs > 0` (admissions carry the `MemberAdded` op JSON so a member that was offline for the whole exchange still converges), EXCEPT interactive reasons (`nsfw_confirm:`/`twitch_required:`), which are questions and are never written into the ring.
- `ServerJoinResolved` (`join_resolved`, pending joins rung 1): a member's answer to a join, read out of the `~join` ring. **Joiner half runs FIRST:** if `pending_server_joins` holds this `server_id` and `joiner_master == local_peer_str && requested_at == pending.requested_at` (exact-nonce match, so a copy replayed out of a three-day ring can never resolve a request made afterwards): `admitted` is a no-op (the buffered snapshot/SyncResponse is what completes us; if the relay dropped them, the next live co-presence rejoin does); `!admitted` routes through `sync_handler::handle_join_refused` (the SAME landing pad as a targeted `ServerJoinRejected`, so the two legs of one answer can never diverge: an interactive reason should be unreachable here by construction, but routing through the shared handler means a hostile member forging one only costs a dismissible dialog, not a poisoned tile). **Member half:** requires we hold `server_states[server_id]` AND `resolver::resolve(sender)` is a CURRENT CRDT member (anyone in the room can publish on the topic; only a member can resolve anything). Records max-wins into `join_resolutions`, then ingests the carried `op_json` through `apply_remote_crdt_op` (see below), never a second, weaker apply.
- `ServerJoinRejected`: dedups the rejection popup: a join request reaches EVERY online member, so each may send its own refusal, and only the FIRST for an in-flight join is acted on. **NONCE GUARD (2026-08-29):** this frame now rides the deterministic server room (buffered and replayed on the joiner's next room join, normally the user asking AGAIN), so `requested_at != 0 && requested_at != pending.requested_at` is ignored outright (a copy naming an older ask must not touch a newer one); `0` means a pre-parked-joins peer, "refuse whatever is pending". Routes through the same `sync_handler::handle_join_refused` as the ring path.
- `ServerDeleteBroadcast` — verifies sender is Owner, removes server state.
- `MemberKickBroadcast` — verifies sender has KICK_MEMBERS and outranks us, removes server state.
- `SiblingServerAnnounce { server_id }` — (multi-device) one of OUR OWN devices is telling us to onboard a server. `same_identity` only. Returns early if already-`pending_server_joins` or tombstoned. **Otherwise ALWAYS runs the inline join flow — even if we ALREADY hold the server** (deliberate, 2026-06-19; the previous `contains_key`→`ServerUpdated` nudge was unreliable at refreshing the UI list). The join completes with 0 new ops when pending (`applied > 0 || pending_server_joins.contains_key`) and fires `NetworkEvent::ServerJoined` → Dart `onServerCreated` (UNCONDITIONAL list insert). The responder's same-identity `ServerJoinRequest` fast-path re-serves the snapshot idempotently; MLS is not re-keyed. Logs `running join flow (have_it=…)`.
- `SiblingStateSyncRequest` — (multi-device MANUAL sync, Security→Your Devices "Sync from this device") `same_identity` only. The SOURCE responds by announcing every non-deleted server via `SiblingServerAnnounce` (drives the requester's join flow above) + re-sharing its friend list via `FriendListSync`. Servers + friends only. Triggered by the requester's `NodeCommand::RequestStateSync { source_device_id }` (FFI `request_state_sync`), which targets the source via `inbox:{master}` (fallback: any room listing it). Logs `Manual state-sync from …: announced N server(s) + M friend(s)`.

**Channel sync (plaintext):**
- `ChannelSyncRequest` — queries DB for messages since timestamp (per-sender or legacy), plus the rows behind its `gap` digest (#90), responds with `ChannelSyncBatch` over Olm, paced through the frame budget to anyone but our own devices. Every first-page site builds the ask with `sync_handler::channel_sync_request(store, sid, cid, with_gap)`; the next page is `sync_handler::channel_next_page_request` (see `ChannelSyncBatch` below). The responder's 2 s de-dup is keyed by the ask itself (`channel_sync_ask_key`: since, every watermark, the digest), so a repeat is answered once and the next page's ask at once; keyed per channel, it dropped every page after the first. A page cut by its 200-row limit takes no gap row past its last row: the next pages serve every sender from there, and a gap row past the end would move the requester's cursor over tail rows it never got.
- `ChannelSyncProbeResponse` (plaintext and MLS) also requests a sync when the peer holds MORE rows (`msg_count > ours`): a row missed behind our newest never moves `latest`.
- `ChannelSyncProbe` / `ChannelSyncProbeResponse` — lightweight probe/response for checking if sync is needed.
- `DmSyncRequest { since_timestamp, both_directions, gap, changes, changes_after, gap_after, ask }` — **since 0.15 the arm is a boxed call into `dm_sync::answer_friend_off_loop` (the answer's store scans run on a blocking thread, the pages are sent from the arm), and the gap and change parts, parking, continuations and the landing live in `node/dm_sync.rs` (HOL-SEC-247; `rust_sync_handler.md` "DM catch-up", wiki `security_write_gates` section 92). What follows describes the since page and the ask back, which kept their rules.** Carried in Olm since 2026-09-28 (on presence only over an existing session, `NoSession::Drop`, because a new session asks on its own via `request_dm_resync_after_rekey`). (friend↔friend) responds with `DmSyncBatch` via Olm; a `gap` digest (#90) gets a gap page first (the rows behind `since` the requester is missing, `is_mine=1` only unless `both_directions`; since 0.15 paged by a (timestamp, id) cursor with a `gap_seen` echo). Replies go through `send_dm_sync_reply` (send, or queue + KeyRequest with no session). Item packing is `sync_handler::dm_sync_items(store, rows, local_master)` (the two parties' reactions and removals, the conversation's own file card, no row sharing a channel post's id), shared with the sibling responder below. **Multi-device PEER-FALLBACK (Step 5 second half, 2026-06-18):** `both_directions` (`#[serde(default)]`) is set by a MULTI-DEVICE requester (`!resolver::devices_for(local_master).is_empty()`); when set, the responder serves `get_dm_messages_for_sibling(convo, since, 200)` (BOTH directions) instead of `get_dm_messages_since` (`is_mine=1`-only). This lets a friend re-serve the requester's OWN messages that were sent from another (now-offline) device — otherwise stranded (the sibling backfill below needs the sibling ONLINE). Decision lives on the REQUESTER (always knows it's multi-device; the responder may not have ingested the requester's device list — cold-start race). Set at all FOUR DM-sync triggers (PeerJoined, RoomMembers, the ask back, `DmSyncBatch` pagination follow-up); the first three start from `dm_sync_anchor` (both directions), the follow-up from the page's own end (see `DmSyncBatch` below). **The ask back (#152, 0.14.2):** DM catch-up is ask-only, and a friend back in a FRESH session (a restart, another relay) only asks; what it wrote away from us reaches us only through an ask of ours, and presence cannot be trusted to tell us it came back (we were hidden or suspended, or it dropped silently: no `peer_left`, no `peer_joined`, an empty `members` diff, `is_new` false). So after answering an ACCEPTED FRIEND's `DmSyncRequest` (past every early return: blocked asker, our own removal) the responder asks that device back from its own `dm_sync_anchor`, same Olm carry (`NoSession::Drop`). Throttle `sync_handler::should_ask_dm_back`: once per (device, the ask's anchor = since, both_directions, gap digest) per 60 s, kept in `channel_sync_sent` under `dm_asked_back:` (pruned at 60 s). Keyed by the ask, not the device alone: a device-only key set at startup blocked the return of a friend that came back within the minute; a new session that wrote rows asks with a new anchor and is asked back at once, while two friends asking each other back stop as soon as their rows (so their anchors) stop changing. Since 0.15 (HOL-SEC-259) every ask back credits the device with DM pages, so one device gets at most `DM_ASK_BACKS_PER_GAP` = 3 asks back a minute however it varies its anchor (slots `dm_asked_back:{device}#i`). Strangers are never asked back. Harness: `fix152r_*_whose_app_was_in_the_background`, `fix152r_*_whose_socket_was_suspended`, `fix152_*_after_the_senders_silent_drop` (RED without it), `fix152r_the_dm_ask_back_stops_after_one_round`, `fix152r_a_stranger_is_never_asked_back`, `fix152r_each_device_is_asked_back_for_the_same_ask`; two `MockRelay`s via `move_node_to_relay`. **`DmSyncBatch` receiver — `mine` is RESPONDER-RELATIVE:** `DmSyncItem.mine` is `is_mine` in the SENDER's DB. From a FRIEND it's the OPPOSITE of ours (their sent = our received), so the receiver computes `is_mine = if same_identity(sender) { msg.mine } else { !msg.mine }` and uses it for BOTH the insert AND the per-direction sig-verify context. (The pre-both-directions path hardcoded the insert to `false` and only ever got the friend's own sends → implicitly `!mine` for that single case; this generalizes it.) Single-device + normal single-device friends never set the flag → byte-for-byte unchanged. NO FFI/codegen.
- `DmSiblingSyncRequest` — (since 0.15 answered by `dm_sync::answer_sibling_off_loop`, on a blocking thread: change digests for at most 128 conversations an ask, any cursor = a continuation serving only cursor parts, no gap or change compare of a blocked conversation, nothing while this device is removed) (multi-device Step 5, sibling DM offline-gap backfill) honored ONLY from a `same_identity` sender (a FRIEND must never pull our whole DB). Carries `per_convo_since: Vec<(friend_master, latest_ts)>` and `gaps: HashMap<convo, GapDigest>` (#90; each convo's gap rows go out as their own batch before the tail). Enumerates `get_dm_peer_ids()` and serves one `DmSiblingSyncBatch` per conversation via `get_dm_messages_for_sibling(convo, since, 200)` — **BOTH directions** (a sibling needs the friend's half too; `get_dm_messages_since` is `is_mine=1`-only). `DmSiblingSyncBatch` receiver files under `convo` (the FRIEND master, NOT `resolve(sender)`=our own master since the sender is our sibling), preserves `is_mine` direction, verifies the ORIGINAL sig context per direction (sigs never involve device ids → validate intact), emits `MessageReceived { is_own: msg.mine }`. Triggered from BOTH sibling-detection paths (swarm.rs inbox-proof AND `crypto_handler::ingest_sibling_device_list`) with our per-convo high-water from `get_latest_dm_timestamp_any()` (MAX ts, no is_mine filter); idempotent (message_id dedup), so the redundant double-fire is harmless. NO FFI/codegen.

**MLS management:**
- `MlsChannelMessage` — base64-decodes, MLS-decrypts, then dispatches the inner `MessageEnvelope` (see Layer 2). If group unknown, sends KeyPackage to coordinator (lowest online peer) for bootstrap. After 3 consecutive decrypt failures, drops group and requests re-bootstrap — but **only if those failures are SUSTAINED and no epoch probe is outstanding** (2026-08-27). `mls_decrypt_failures` carries `(count, first_failure_at)`: the drop also needs `MLS_DECRYPT_FAIL_WINDOW` (3s) elapsed, plus no `{group}|probe` cooldown entry younger than `EPOCH_PROBE_GRACE` (5s). Without those a rejoining member nuked its own group before it could be healed cheaply: the relay's availability cache replays every buffered channel frame AT ONCE, so three undecryptable frames land in the same millisecond, before the first `SyncRequest` carrying an epoch hint has even arrived. The log signature was `Sent epoch probe` → 3× `Decrypt failed` → `initiating MLS recovery` → `Ignoring MlsCommitCatchup for group we don't hold`. A burst is ONE event, not three.
- `MlsKeyPackage` — coordinator check (lowest online MLS member, **excluding the sender** — they don't have the group), cleans stale members, removes if already present (recovery re-add), queues for batch processing.
- `MlsWelcome` — joins MLS group from Welcome, then sends ChannelSyncRequest for channels with no messages. **Pending joins rung 1:** if `awaiting_mls_after_parked_join.remove(&server_id)` succeeds (a parked join had already completed its CRDT half here and was only waiting for the leaf), emits `NetworkEvent::PendingJoinUpdated { server_id, state: "ready", reason: "" }`, the badge-clearing counterpart of the `"admitted"` event fired earlier when the CRDT admission landed.
- `MlsCommit` — processes commit to advance MLS epoch, emits MlsEpochChanged for SFrame rotation. On failure, drops group and requests re-bootstrap.
- `MlsKeyPackageRequest` — responds with own KeyPackage if not already in the group.

**Social:**
- `FriendRequest` / `FriendAccept` / `FriendReject` / `FriendRemove` — persists to DB, registers DM room with signaling, emits events.
- `TypingIndicator` — emits TypingStarted.
- `StatusUpdate` — emits PeerStatusChanged.
- `ProfileUpdate` — validates sizes, decodes avatar/banner base64, saves to DB, updates server member display names, emits ProfileUpdated.
- `ProfileRequest` — sends own profile via `social::send_own_profile_to_peer()`.
- `ProfileRequestFor { target_peer_id }` — delegates to `social::handle_profile_request_for()` (looks up target's cached profile, sends back as ProfileRelay).
- `ProfileRelay` — delegates to `social::handle_profile_relay()` (saves profile + avatar with timestamp check, emits ProfileUpdated).
- `PeerDisconnecting` — emits PeerDisconnected.

**Removed public channels (0.14.4):** `RetiredPublic {}` (all twelve old `pub_*` tags) is `Lane::Retired`, so every lane check refuses an old client's frame before dispatch; the arm only logs `[HOLLOW-SECURITY] Dropped a removed public-channel frame`.

**File transfer:**
- `FileRequest` — reads file from disk, AES-encrypts, sends FileHeader + streams data. Arrives carried in Olm (as do `FileUnavailable`, `EmoteRequest`/`EmoteAssets`, `AutoDownloadPref`, `DmSyncRequest`); a plaintext copy is dropped at the relay entry.

### Layer 2: MessageEnvelope after decryption

After Olm decryption of `HavenMessage::Encrypted`, the plaintext is parsed as `MessageEnvelope`. This is also the inner dispatch for MLS-decrypted messages from `MlsChannelMessage`.

**Olm path (DMs + fallback):**
The Olm decryption result is matched against MessageEnvelope variants inline in `handle_incoming_request()`. Key variants:

- `ChannelMessage` — verifies server membership + signature, persists to DB (INSERT OR IGNORE dedup), emits ChannelMessageReceived.
- `DirectMessage` — verifies signature, persists to DB, emits MessageReceived.
- `ChannelSyncBatch` — `sync_handler::receive_channel_page`: lands a page only as the answer to an ask we recorded (its nonce), from `page_sender_allowed`, inside what we asked; ascending pages follow the same holder with a keyset next page (`after_mid`, the page's last (timestamp, id)), descending ones move the hole in their landing transaction (wiki `rust_sync_handler`, `security_write_gates` §65).
- `DmSyncBatch` — same pattern for DM sync batches. The next page starts at `sync_handler::dm_next_page_since(items, both_directions)`: the page's last timestamp (`>=` responder), one ms earlier for the `both_directions` ask (the `timestamp >` query), never our newest row (a live DM moved it past rows not served yet: harness `a_dm_sync_page_continues_past_a_dm_that_arrived_while_paging`, 250 of 451 lost before). `None` when the next ask would serve the whole page again (one ms fills it, or rows edited/hidden after its end keep qualifying through `updated_at`): paging stops. `dm_page_asked` (in `channel_sync_sent`, 10 s) asks a page once even when overlapping asks bring it twice. A repair after rate limit drops ends that early for its device: when the first page landed and the NEXT page's answer was dropped, the repair's page ended where that ask began and counted as asked, so the rows after it stayed missing until the friend next came back, or came only with its kept copies, 10 a second (300 waiting DMs: the newest 100 still missing after 100 s when the friend's app had restarted, else 34 s; harness `a_dm_page_the_bucket_dropped_is_asked_for_again`).
- `DmSiblingSyncBatch` — the sibling twin: next page from `dm_next_page_since(items, true)` via `sibling_next_page_request`, which names every OTHER conversation we hold with `i64::MAX` (nothing newer): the responder serves every conversation an ask leaves out from its start, so a one-convo follow-up used to re-serve page 1 of every other one, whose follow-ups re-served this one, without end between two devices (siblings are not rate limited). Harness `a_sibling_backfill_pages_each_conversation_once_past_a_live_dm`.
- `EditMessage` / `DeleteMessage` — verifies sender owns the message, persists edit/hide, emits events.
- `AddReaction` / `RemoveReaction` — persists to DB, emits events.
- `FileHeader` — validates file size, saves metadata, registers pending stream if AES key present, handles early-arrival race.
- `ShardStore` / `ShardStoreAck` — vault shard storage (gated by `vault_ops::shard_write_refused`; placement confirmed only by its target).
- `ShardRequest` / `ShardResponse` — vault shard retrieval (`shard_serve_refused` / `shard_write_refused`).
- `ShardDelete` — vault shard deletion (`vault_ops::handle_shard_delete`). The chunked and probe variants were deleted (HOL-SEC-024).
- `VaultManifestBroadcast` — saves manifest to ContentStore.
- `ShardMigrate` — stores migrated shard.
- `SessionAck` — marks Olm session as bidirectional (ratchet upgraded).
- `CrdtOp` / `SyncReq` / `SyncResp` — Olm fallback for CRDT sync when MLS is unavailable.
- Voice channel SDP/ICE variants (Olm fallback) — forwarded to Dart as VoiceChannelSignal events.

**MLS path (server channels):**
After MLS decryption in the `MlsChannelMessage` handler, the inner envelope is matched and dispatched to extracted handler functions:

- `ChannelMessage` -> `message_ops::handle_envelope_channel_message()`
- `EditMessage` -> `message_ops::handle_envelope_edit_message()`
- `DeleteMessage` -> `message_ops::handle_envelope_delete_message()`
- `AddReaction` / `RemoveReaction` -> `message_ops::handle_envelope_*_reaction()`
- `FileHeader` -> `file_handler::handle_envelope_file_header()`
- `FileChunk` -> `file_handler::handle_envelope_file_chunk()`
- `CrdtOp` -> `sync_handler::handle_envelope_crdt_op()`
- `ServerDelete` -> `sync_handler::handle_envelope_server_delete()`
- `MemberKick` -> `sync_handler::handle_envelope_member_kick()`
- `Typing` -> `social::handle_envelope_typing()`
- `ProfileUpdate` -> `social::handle_envelope_profile_update()`
- `SyncReq` / `SyncResp` -> `sync_handler::handle_envelope_sync_*()`
- `ChannelSyncReq` -> `sync_handler::handle_envelope_channel_sync_req()`
- `ChannelProbe` / `ChannelProbeResp` -> `sync_handler::handle_envelope_channel_probe*()`
- `ChannelSyncBatch` -> `sync_handler::receive_channel_page()` (Olm arm only; the MLS arm logs and drops, T2)
- MLS vault: `ShardDelete` -> `vault_ops::handle_shard_delete`, `VaultManifestBroadcast` -> `vault_ops::ingest_vault_manifest`; the Olm-only shard envelopes are ignored over MLS (HOL-SEC-024)
- Voice channel join/leave/SDP/ICE/audio/screen/camera state -> `voice_handler::handle_envelope_voice_channel_*()`
- `BroadcastMeta` -> `file_handler::handle_envelope_broadcast_meta()`

**MLS target filtering:** Before dispatching, the MLS path checks `envelope.target()`. If the envelope has a target peer and it is not us, it is silently discarded (the ratchet already advanced by decrypting).

**VC signal rate limiting:** Voice channel signal envelopes have a dedicated sub-rate-limiter check via `voice_handler::vc_rate_check()` before dispatch.

## Timer-Based Operations

### mls_batch_timer (2 seconds)
Two-phase processing per server:
1. **Batch removals** — drains `pending_mls_removals` queue (stale members + recovery re-adds), calls `remove_members_batch()` for a single commit.
2. **Batch additions** — drains `pending_mls_key_packages` queue, deduplicates by peer_id, calls `add_members_batch()` for a single commit, sends Welcome to new members (targeted `SendDirect` per joiner — each Welcome carries the ratchet tree).
Result: N recovering peers = 2 total epoch advances instead of 2N.

**Commit fan-out (Tier 1 large-server scaling, 2026-07-06):** both phases broadcast the commit as ONE `SendToRoom` frame via `crypto_handler::broadcast_mls_commit()` — never a per-device `SendDirect` loop (commit bytes are identical for every recipient; the relay fans out). The wire `MlsCommit` carries a `#[serde(default)] epoch` (POST-merge): receivers at/past that epoch SKIP processing instead of erroring into the drop-group + re-bootstrap path (a room broadcast also lands on fresh Welcome joiners and duplicates). Kick/leave/ban and `remove_identity_from_subgroups` use the same helper; commit-path `fan_to_own_siblings` was removed (siblings are in the room). See `reports/shipped/relay-and-sync/LARGE_SERVER_SCALING_2026.md` §7.

### rebootstrap_timer (30 seconds)
Presence audits (g13, `node/presence_audit.rs`): each audited room (every server room plus the active room, `audited_rooms`) is audited once every `AUDIT_TICKS` (10) ticks, 300 s, on its own phase (`due_on_tick(room, device, tick)`). ws_client sends `discover_peers` with `digest: true` and compares the relay's digest with what its socket was told, at the moment the answer is read; only a difference that survives a recheck raises `WsEvent::PresenceDrift`, and the node re-joins that room (the authoritative `members`). Before 0.13 every device asked for the full peer list of every room every 30 s: N^2 bytes per server (SCALE_PROBE_2026_10.md 2.6). Also hosts the Olm session reconciliation sweep (see Olm session establishment self-heal); since HOL-SEC-236 it no longer re-keys a co-present device of an audited room just for being there.

### turn_refresh_timer (50 minutes)
Sends `WsCommand::GetTurnCredentials` so long-lived sessions refresh TURN credentials (1h TTL) before expiry. A fresh set is also requested on every `WsEvent::Connected`; the resulting `WsEvent::TurnCredentials` is forwarded to Dart as `NetworkEvent::TurnCredentials` → `iceConfigProvider`.

### mls_persist_timer (2 seconds)
Flushes `mls_dirty` (RECEIVE-path MLS ratchet changes) via `persist_mls_state`. Receive-only by design: a regressed receive ratchet can ratchet forward after a crash, but SEND-path encrypts persist immediately inside `send_mls_broadcast*` (persist-on-encrypt rule — a send-side debounce was tried 2026-07 and wedged live messages with `TooDistantInThePast`; do not retry).

### sync_dispatch_timer (100ms)
Checks `SyncCoordinator` for servers that have passed the 500ms collection window. Dispatches channel sync probes across peers (fan-out pattern). Uses plaintext `ChannelSyncRequest` instead of MLS `ChannelProbe` for reliability after reconnection.

### stream_progress_timer (500ms)
Polls `ws_stream_transfer::stream_progress()` atomic counters and emits `FileProgress` events to Dart.

### rebalance_timer (30 minutes)
Full vault maintenance:
1. Updates last_seen for all connected server members.
2. File retention enforcement: deletes expired vault manifests and channel files per `retention_files` setting.
3. Message retention enforcement: prunes channel messages per `retention_messages` setting (absent = permanent since 2026-09-05; files stay 365d). Forward-only — only deletes messages sent after the policy was set (`retention_messages_since` timestamp). Uses `prune_channel_messages_in_range()`.
4. Shard health: detects under-replicated content, computes repair plans, requests shards from online holders (coordinator-only).
5. Leftovers: whole videos whose post never went out (`sweep_unposted_videos`) and shards our downloads pulled (`release_pulled`). The vault cache is evicted by the media budget's own timer since 0.16, not here.

### rebalance_debounce (10 seconds)
Event-driven vault rebalance triggered by peer join/leave. Processes `rebalance_pending` set. Runs repair (under-replicated content) and migration (shift shards to new members) with coordinator gating. Migration moves only shards WE hold (`from_peer == local_peer_str`; our own master is never in `online_peers`, which once kept every move from leaving), to ONE online device of the new holder (`preferred_online_device`: placements are master-keyed, and a send to a master id has no session or room), only past `vault_ops::shard_serve_refused` (a member who may read the file's channel, a file with a post still standing), and once per (content, shard, holder) per run (`shards_migrated`, cleared at 4096), since every presence change in the room reruns the rebalance. Before x2-hs286 the `ShardMigrate` went to the master id and never arrived. The holder keeps it through `shard_write_refused` + `shard_bytes_refused`; the coordinator's placements are not rewritten (no ack exists for a migration).

### gossip_rotation_timer (5 minutes)
`gossip_relay::handle_gossip_rotation()` — rotates gossip overlay neighbors based on peer scores.

### gossip_eviction_timer (60 seconds)
`gossip_relay::handle_gossip_eviction()` — removes stale broadcast IDs from dedup sets.

### gossip_exchange_timer (2 minutes)
`gossip_relay::handle_gossip_exchange()` — shares neighbor lists with peers.

### roster_show_timer (30 min + up to 5 min jitter, 0.14)
`roster_book::show_relay` re-shows our roster to the relay, so its fold (and `roster_check` answers) never goes stale between changes. Its first tick is spent at start (the show on connect already ran).

## The Windows debug worker stack (0.14)

Tokio worker threads have a 2048 KiB stack. In a DEBUG build an async function's poll frame holds every future built inside it, and `Box::pin(callee(..))` still builds the callee's future in the CALLER's frame before boxing it. The event loop and `handle_incoming_request` sit near the bottom of that stack, so every new arm spends headroom: in 0.14 the denylist and the age gate each passed the Windows suite alone and together aborted 17 harness tests with `0xc00000fd` (worst path, an encrypted request, at 2023 KiB). Rules that keep it in:
- `handle_incoming_request` is a plain (non-async) fn that builds and boxes `handle_incoming_request_inner` in its own short frame. New work that needs a future from the loop or a request arm goes through a `BoxedStep<'a>` built in a short non-async helper (`settle_age_gate`, `relay_refuses`, `emit_boxed`), never inline.
- Store calls from those arms run on the blocking pool (`off_worker_stack`): SQLCipher's frames do not fit.
- Large values ride boxed: `ServerState` boxes its large fields (3088 -> 1920 bytes), a join lock link's device proof is boxed inside `CrdtPayload`, and the server load, silent re-ask and join snapshot adoption leave the loop's poll frame.
- `MlsManager` is a by-value type in `run_event_loop`. Built inline, its restore and creation kept about nine copies of it in the loop's frame (each 48-byte table added to the manager cost about 430 bytes of stack); they now run in the plain fns `restore_mls_manager` / `new_mls_manager` (the loop's frame fell by 15.7 KiB). Keep it that way, and put a new table behind a pointer: `LeadBook` keeps its tables in a boxed `Inner` (guard test `the_lead_book_stays_one_box_wide`). In Nov 2026, seven tables added to `LeadBook` grew the loop by 3.7 KiB and aborted 76 harness tests on the CrdtOpBroadcast fold path (loop + `handle_incoming_request_inner` + `apply_remote_crdt_op_inner` 73 KiB + the fold's sync frames).
- After 74dae4d6 the worst path was 1965 KiB (about 56 KiB headroom); later work spent nearly all of it. Frames measured on the PC on Nov 27 2026: `run_event_loop` poll 1087000 bytes after the fix (1104920 on main 6ab4b8e29), `handle_incoming_request_inner` 773080. Release frames are far smaller, so only the Windows debug suite shows an overflow: run it on the PC for any change that adds an arm or a field to a type the loop holds by value.
- To see which frames grew, read the frame sizes rather than guess: after a debug test build on the PC, `llvm-readobj --unwind` (rustup's llvm-tools) over the `.o` files of the newest `target/debug/incremental/hollow_core-*/s-*` session lists every function's ALLOC_SMALL/ALLOC_LARGE. Diff two builds (base and change) by demangled name.

## Signaling Events — REMOVED (2026-07)

The `sig_event_rx` select arm and the whole HTTP signaling task are gone (see `rust_networking.md` → "HTTP Signaling — RETIRED"). `PeerDiscovered` now comes from the WS `DiscoveredPeers` handler.

## Off-Loop CPU Re-entry Commands (internal, never from FFI)

Two CPU-heavy send paths hop off the event loop via `spawn_blocking` and RE-ENTER through `cmd_tx` so the dispatcher keeps processing messages/CRDT/call signaling meanwhile:

- `NodeCommand::SendFileConverted(Box<SendFileConvertedPayload>)` — image WebP/GIF conversion result; `handle_send_file` offloads convertible images, `finish_send_file` resumes at the store/fan-out steps with the `order_us` and `album` minted before the hop (non-image files go straight through inline).
- `NodeCommand::VaultUploadPrepared(Box<VaultUploadPreparedPayload>)` — Reed-Solomon encode + local shard writes done on the blocking pool; `handle_vault_upload_prepared` resumes distribution/manifest broadcast. Failures emit `FileFailed`/`VaultUploadFailed` from the spawned task directly.

## Coordination Between WS, WebRTC, and Gossip

The event loop coordinates all three transport layers:

**WS relay** is the primary transport. All messages flow through `ws_cmd_tx` (UnboundedSender to the WS client). Helper functions `send_message_to_peer()` and `send_mls_broadcast()` route messages via WS.

**WebRTC** is used for binary file/shard transfers and voice signaling. The loop tracks peers with active data channels in `webrtc_peers`. File/shard sends prefer WebRTC when available (`file_handler::stream_to_peer()` checks `webrtc_peers` first). WebRTC transfer lifecycle is managed through NodeCommand variants: `WebRtcTransferComplete`, `WebRtcSendComplete`, `WebRtcTransferFailed`.

**Gossip overlay** activates for servers with 6+ members. The loop maintains per-server `GossipOverlay` instances in `gossip_overlays`. Peer join/leave updates the overlay. File broadcasts use gossip for large server fan-out (`file_handler::broadcast_to_gossip_neighbors()`). Three timers maintain gossip health.

**Transport selection for sends:**
1. `send_message_to_peer()` finds the WS room containing the target peer and sends plaintext via WS `SendDirect`.
2. `send_encrypted_message()` Olm-encrypts and sends via WS `SendDirect` to a specific peer. Used for all targeted sends (shard requests, sync batches, file headers, voice signaling).
3. `send_mls_broadcast()` MLS-encrypts and sends via WS `SendToRoom` (all members receive). Used for group messages (channel messages, CRDT ops, profile updates).
4. `file_handler::stream_to_peer()` checks `webrtc_peers` first (sends via `NodeCommand` to Dart which drives WebRTC), falls back to WS stream transfer.

## Error Handling and Recovery

### Olm decrypt failure
1. Check cooldown (5s per peer) to prevent rapid session thrashing.
2. Remove stale session, persist state.
3. Emit `MessageSyncFailed` for all servers where the peer is a member (prevents UI stuck on "Syncing...").
4. Send `KeyRequest` to re-establish session.
5. Within cooldown window: silently drop the stale message.

### Olm session establishment self-heal
The relay never ACKs a direct message, so a dropped KeyRequest/KeyBundle/SessionAck/PreKey would strand the handshake (recoverable only by both peers restarting). Hardening:
- **Confirmed vs unconfirmed sessions** — `OlmManager` exposes `has_confirmed_session()` (inbound-derived, or outbound that the peer acknowledged via SessionAck / a decrypted reply that cleared `outbound_only`) and `has_unconfirmed_session()`. `SessionEstablished` is emitted ONLY on real confirmation (SessionAck received at the `MessageEnvelope::SessionAck` arm, or a successful normal-decrypt that flips an unconfirmed session) — never optimistically on outbound-session creation. Optimistic emit was the "A sends, B never sees it" bug.
- **Reconciliation sweep** — in the 30s `rebootstrap_timer`, `ask_related_online`: for every online peer (in `ws_room_peers`, gated to `keyx_reach::may_start` (own devices, accepted friends and our own pending requests, shared-server members, bound leaves of our groups; HOL-SEC-236) / peers with queued sends) lacking a confirmed session whose `key_request_in_flight` entry is stale, resend `KeyRequest`. A half-built session no longer counts alone: a stranger's unasked KeyBundle builds one. The `is_friend` term (built once per sweep from `load_friends(Some("accepted"))` plus our pending outgoing rows, matched via `resolve(peer)`) is the BACKSTOP for the friend-handshake Olm wedge (the deferred side holds NO session at all), so without it a wedged friend with no queued DM was never swept. The same helper runs at the loop head when `keyx_reach::Watch` sees a relationship begin, without the friend rows. The prompt heal is the DM-room co-presence re-key (PeerJoined/RoomMembers); this guarantees EVENTUAL convergence. Converts "wedged until restart" into "self-heals within ~30s" (and now within seconds via the co-presence re-key).
- **KeyRequest against an existing session** — no longer silently ignored: if the session is unconfirmed or the peer re-requests, tear down + re-bundle (gated by the 5s `decrypt_fail_cooldown`).
- **Glare defer** (higher peer) REFRESHES its in-flight timestamp instead of clearing it, so a dropped low-peer PreKey self-heals via the sweep.
- **Prune** (`prune_stale_sessions`) returns pruned peer IDs; the caller clears their `key_request_in_flight` + `decrypt_fail_cooldown`.

### MLS decrypt failure
1. **Immediate sync from sender** — request `ChannelSyncRequest` from the peer who sent the undecryptable message (5s dedup): the subgroup's channel, or for the server group every text channel we may read outside a subgroup (`server_group_channels`; rooms are unfiltered since 0.14.1, so it may be any of them). A frame for a restricted channel we may not read never elects a bootstrap coordinator; it is noted once a minute (`mls_unreadable:` key in `channel_sync_sent`, never `mls_bootstrap_requested`, which judges whether a Welcome was asked for). Recovers the dropped message before the sender's next successful message advances per-sender timestamps past the gap.
2. Increment per-server failure counter.
3. After 3 consecutive failures: drop the broken MLS group, send recovery KeyPackage to the coordinator (lowest online peer).
4. Reset counter on any successful decrypt.

### MLS recovery after Welcome
After joining from Welcome, sync ALL channels from the coordinator (not just empty ones). Messages dropped during the stale epoch left gaps even in channels with existing history. The coordinator also requests sync FROM each recovered peer after batch-add, so both sides recover.

### MLS group loss (auto-recovery)
Three paths detect and recover from a missing MLS group:
1. **MlsChannelMessage unknown group** — sends KeyPackage to coordinator (not owner).
2. **PeerJoined** — if we're missing a group for a shared server, sends KeyPackage to the joining peer.
3. **RoomMembers (startup)** — checks all shared servers, sends KeyPackage for any missing groups.

The KeyPackage handler excludes the sender from coordinator election (they sent it because they lost their group). Without this exclusion, the lowest-peer-ID member losing their group creates a deadlock.

### MLS commit failure
Drop stale local group, send KeyPackage to coordinator for re-bootstrap.

### WebRTC transfer failure
`file_handler::handle_webrtc_transfer_failed()` removes peer from `webrtc_peers`, falls back to WS stream for the pending send. Also serves as the receiver-side re-request path: the Dart flush-verify (short on-disk file after `sink.close()`) and the Rust decrypt-failure auto-retry both route here / through `FileRequest`. See `rust_file_handler.md` → Decrypt-failure auto-retry.

### Peer discovery (WS-based, replaces HTTP /bootstrap)
Primary peer discovery rides the LIVE WS connection, not the HTTP `/bootstrap` poll (which paid a fresh TLS handshake per request and could stall under a WS frame burst on the relay's single event loop). The `rebootstrap_timer` sends `WsCommand::DiscoverPeers { room }` for the active room + each server; the relay responds with `discovered_peers` (the room's `ws_rooms` peer set). `WsEvent::DiscoveredPeers` populates `ws_room_peers` and key-exchanges with any peer lacking a confirmed session (reusing the sweep's freshness guard). HTTP bootstrap is kept as a non-fatal fallback: its failures are logged quietly, never surfaced as `NetworkEvent::Error`. The relay's `members`-on-join response already covers most discovery, so this is belt-and-suspenders. **Superseded in 0.13 by the presence audit** (see `rebootstrap_timer`), and since 0.14 the relay never names ids in `discovered_peers` (digest and count only); a list from a relay older than 0.13 adds no presence, so peers arrive only through `members` and presence frames.

### WS disconnect
A session lost (`WsEvent::SessionLost`) clears `ws_room_peers`, `synced_peers`, `key_request_in_flight`, `mls_bootstrap_requested`, drains `pending_messages`, and cleans up in-progress WS transfers. The WS client auto-reconnects; on a fresh session (`WsEvent::Connected`), rooms are re-joined and full sync is retriggered for all peers. A socket lost with the session held (`WsEvent::Suspended`) clears nothing; see "Relay sessions" above.

### MLS Welcome after join
After joining from Welcome, sends plaintext `ChannelSyncRequest` for channels with no messages (MLS epoch may be stale on responder, so MLS sync would silently fail).

## Dispatch Pattern Summary

The architecture follows a strict delegation pattern:
- `swarm.rs` owns all mutable state and the `select!` loop.
- `swarm.rs:handle_incoming_request()` handles plaintext HavenMessage dispatch and Olm decryption, with inline handling for crypto handshake and some message types.
- Domain-specific modules (`message_ops`, `sync_handler`, `file_handler`, `vault_ops`, `voice_handler`, `social`, `gossip_relay`) export `pub(crate) async fn handle_*()` functions.
- Handler functions receive individual state variables as parameters (not a context struct).
- Both Olm and MLS paths converge on the same handler functions (e.g., `message_ops::handle_envelope_channel_message()` is called from both the Olm inline match and the MLS dispatch).
- Recovery/Share messages are intercepted before `handle_incoming_request()` in the WS event match and handled with `continue` to skip the general dispatcher.

## Helper Functions (in swarm.rs)

- `dm_room_code(a, b)` — deterministic DM room code from two MASTER ids, keyed by an X25519 agreement of the two master keys so nobody else can name it (`node/dm_room.rs`, 2026-09-28; see `rust_types.md`). **Function of the two ids only — NO resolver lookup** (changed 2026-06-15). Resolving inside it broke the invariant that two friends always derive the SAME room: if one side's resolver diverged (stale/polluted link, or one side ingested a device list the other hadn't) they computed different rooms and never met → keying errors. Callers pass the MASTER for the local end (the event loop's `local_peer_str` is master) and the friend's identity id for the remote end, so all of a master's devices land in the same room. A per-device fan-out send computes the room from the recipient's MASTER (`resolver::resolve` at the call site) and uses the device id only as the direct `target_peer` — it must NOT pass a device id here.
- `SyncCoordinator` — struct for multi-peer fan-out sync coordination with 500ms collection window.

All other helper functions have been extracted to their respective modules (see comments at line ~2563):
- `send_message_to_peer` -> `crypto_handler`
- `send_own_profile_to_peer` -> `social`
- `handle_completed_stream`, `stream_to_peer`, `broadcast_to_gossip_neighbors` -> `file_handler`

## Security Enforcement in the Loop

The event loop enforces security at multiple levels:
- **Per-peer rate limiting** on all incoming WS messages (token bucket).
- **VC signal sub-rate-limiter** (tighter limits for voice signaling).
- **Server membership verification** before accepting channel messages, shard operations, CRDT ops.
- **Permission checks** on CrdtOpBroadcast — validates the AUTHOR's role per payload type.
- **Signature verification** on messages using `message_signing_payload()` + `verify_message_signature()`.
- **Message text truncation** to 4,000 characters.
- **Profile field truncation** (display_name 64, status 96, about_me 256 chars).
- **File size validation** against server limit (default 34 MB), the larger of the server limit and the send limit for an explicit pull.
- **Emoji length limit** on reactions (10 characters).
- **Ban check** on ServerJoinRequest before any other verification.
- **Twitch proof validation** on server join with enriched rejection reasons.
- **Owner-only gating** for server deletion and Twitch owner-verify joins.
- **Outranking check** for kick/ban operations.
- **SDP size limit** (64 KB) on voice channel offers/answers.
