# Sync Handler — CRDT Operations and Server Management

Source: `rust/hollow_core/src/node/sync_handler.rs` (~2740 lines after the 2026-07-14 dedup refactor)

This module contains all server-side CRDT operation handlers for server lifecycle, channel management, member management, roles, labels, permissions, nicknames, storage pledges, message pinning, channel layout, and message sync. The shared shape (gate → author → persist → emit → broadcast) lives ONCE in a driver + chunk helpers; each handler keeps only its own gate, payload, event, and side effects.

## Common Handler Pattern (the driver + chunk helpers)

Most simple handlers are one-call wrappers around the shared driver:

```rust
author_broadcast_op(
    server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
    &server_id,
    OpGate::Perm(Permission::MANAGE_CHANNELS),      // or OwnerOrAdmin / CanMute / ManageRolesOutranking / SelfOrPerm / Always
    Some("Permission denied: cannot manage channels"), // None = log-only silent deny (nickname/twitch/layout/pin/unpin)
    CrdtPayload::ChannelPostingChanged { .. },
    &format!("Setting channel {channel_id} posting to {posting}"),  // log label
    NetworkEvent::ServerUpdated { server_id: server_id.clone() },   // prebuilt event
    OpBroadcast::MlsFirst { mls, crypto_store },    // or OpBroadcast::PlaintextWithFan { local_device_id }
    crdt_store,
).await
```

Driver sequence (identical to the old per-handler bodies): (1) `server_states.get_mut` (missing server → `false`, no event), (2) `gate_allows()` — deny returns `true` and emits the `Error` event unless silent, (3) `author_op()` = `create_op` → `apply_op` → `crdt_store.insert_op` + `save_state_snapshot` (CrdtStore actor batches writes; no `MessageStore::open()` for CRDT persistence), (4) send the prebuilt `NetworkEvent`, (5) broadcast.

Broadcast modes:
- **`OpBroadcast::MlsFirst`** → `broadcast_op_mls_first()`: MLS `MessageEnvelope::CrdtOp` via `send_mls_broadcast` when the group exists, then ALWAYS also the plaintext `CrdtOpBroadcast` twin via `broadcast_crdt_op_to_members` (idempotent — op_log dedups, receivers re-validate; a skewed-epoch MLS receiver silently drops ciphertext with no recovery, the plaintext copy guarantees convergence). Siblings converge for free (room broadcast hits their sockets).
- **`OpBroadcast::PlaintextWithFan`** → `broadcast_op_plaintext_with_fan()`: plaintext member broadcast + `fan_to_own_siblings` (the master-keyed member broadcast excludes the actor's identity, so plaintext-only ops must fan to our OWN online siblings, EXCLUDING the acting device `local_device_id`). Used by role/nickname/twitch/layout/pin/unpin/pledge.

Handlers with extra duties stay custom but use the chunk helpers directly: `deny()`, `author_op()`, `broadcast_op_mls_first()` (create_server, create_channel, change_role, emote_op, delete_server) — and kick/ban/leave use `other_member_targets()` (collect BEFORE apply_op removes the member), `broadcast_removal_op(targets, skip)` (skip = the kicked/banned identity, which gets `MemberKickBroadcast` instead; `None` for leave so siblings apply the self-removal), and `mls_remove_identity_and_broadcast()` (all leaves of an identity + `broadcast_mls_commit`; kick/ban emit the SFrame epoch event, leave drops the group on failure).

Handler signatures use the `pub(crate)` type aliases from `types.rs` (`ServerStates`, `WsCmdTx`, `WsRoomPeers`, `GossipOverlays`, `EventTx`) — added both for readability and to keep the thin wrappers under Sonar's CPD 100-token window (see memory `sonar-cpd-dedup-technique`).

Server tombstone: `CrdtPayload::ServerDeleted` (Step 9D) marks `ServerState.deleted` + drains membership but keeps the shell/op_log; see `handle_delete_server`. Owner-authorship of a `ServerDeleted` op is validated at every ingest (the `allowed` matches + a pre-merge filter in both sync-response paths).

## Imports and Dependencies

- `crate::crdt::operations::{CrdtPayload, Permission, MemberRole, CrdtOp}`
- `crate::crdt::server_state::ServerState`
- `crate::crypto::{CryptoStore, MlsManager, OlmManager}`
- `crypto_handler::{peer_is_reachable, send_message_to_peer, send_mls_broadcast, persist_mls_state, send_encrypted_message}`
- `types::*` — NetworkEvent, NodeCommand, HavenMessage, MessageEnvelope, SyncMessageItem, SyncReactionItem, SyncFileMetaItem

## handle_create_server()

`sync_handler.rs:handle_create_server()` — Creates a new server. Called from `swarm.rs` when processing `NodeCommand::CreateServer`.

Parameters: `server_states`, `mls`, `event_tx`, `ws_cmd_tx`, `ws_room_peers`, `bundle_keypair`, `local_peer_str`, `local_device_id`, `name`

Flow:
1. Generate random 16-byte server ID via `getrandom::fill()`, hex-encoded (32 chars)
2. Create `ServerState::new(server_id, name, local_peer)` — the creator is automatically the owner
3. Create and apply `CrdtPayload::ServerCreated { name, owner_peer_id }` op
4. Persist state + op to SQLCipher
5. Insert state into `server_states` HashMap
6. Join WS relay room via `WsCommand::JoinRoom { room_code: server_id }`
7. Auto-pledge 512 MB storage for the owner — creates and applies `CrdtPayload::StoragePledgeChanged { peer_id: owner, pledge_bytes: 536870912 }`, re-persists state
8. Create MLS group via `mls_mgr.create_group(&server_id)`, persist MLS state
9. Emit `NetworkEvent::ServerCreated { server_id, name }` to Dart
10. **Multi-device (Step 9D): announce the new server to our OWN online siblings** via `fan_to_own_siblings(... HavenMessage::SiblingServerAnnounce { server_id })`. The server room is brand-new and siblings aren't in it, so this is the only way they learn it exists. Each sibling runs a same-identity join fast-path (see `ServerJoinRequest` in `rust_swarm_dispatch`) → gets the snapshot + its own MLS leaf. No-op for a sole single-device install.

No broadcast to OTHER members needed — the server has only one identity (the creator) at creation. New members receive full state via SyncResponse when they join.

**Pending joins rung 1 (2026-08-29):** right after the room join and BEFORE the storage pledge, `register_relay_catchup()` is called on the just-inserted state so the server's `~join` ring exists from the instant of creation. Without it a stranger's parked request in the gap between "server created" and "first `RoomMembers`" is dropped by the relay instead of buffered, so a server would be un-joinable-while-empty for however long the owner stayed alone in the room.

## register_relay_catchup()

`sync_handler.rs:register_relay_catchup(ws_cmd_tx, state, server_id)`: registers a server's text channels (plus the join ring) with the relay's per-room topic ring buffer, when `state.relay_catchup_secs() > 0`. Additive/refresh-only, never clears (clearing is the Owner/Admin toggle site in `handle_update_server_setting`).

The channel list ALWAYS gets one extra entry appended: `super::types::JOIN_TOPIC` (`"~join"`). A parked join is deposited by somebody who is not a member yet, and can therefore never register the ring themselves: the members have to have done it while they were here, which is why the join ring rides the same registration call as the text channels instead of a separate site. This also means the list is never empty even for a voice-only server, so the old `channels.is_empty()` early return is gone.

`relay_catchup_secs == 0` (the owner turned catch-up off) means no ring at all: a parked join on that server just waits for co-presence with no ring to carry it, the same degrade as before rung 1 existed, minus the loud 15s failure.

Called from `handle_create_server` (server creation), the `SubscribeChannels` command handler, and the `WsEvent::RoomMembers` connect sweep in `swarm.rs`. Since 2026-09-05 the `SubscribeChannels` path registers and pulls ONLY when `ws_room_peers` already holds the server room: the relay silently refuses `set_topic_buffer` and `topic_catchup` from a socket that has not joined, and stamping `relay_catchup_done` before the join used to lose that channel's catch-up for the whole connection (a cold start opens the last channel before the socket has joined, so this was the normal path). The `RoomMembers` sweep performs the pull instead. Harness: `channel_relay_catchup_survives_subscribe_before_room_join`. (The public-channel double send, 0x03 plus the topic, went with public channels in 0.14.4: every channel op is an MLS topic frame now.)

## handle_create_channel()

`sync_handler.rs:handle_create_channel()` — Creates a channel within an existing server.

Parameters: `server_states`, `mls`, `event_tx`, `ws_cmd_tx`, `ws_room_peers`, `bundle_keypair`, `local_peer_str`, `server_id`, `channel_id`, `name`, `category`, `channel_type`

Returns `bool` — `true` if the caller should skip to next iteration (permission denied or server not found).

Permission: `Permission::MANAGE_CHANNELS`

Channel ID: arrives WITH the command; the handler never mints one. `node::types::new_channel_id()` builds it (`"{server_id_first_8_chars}-{random_4_bytes_hex}"`, e.g. `"a1b2c3d4-deadbeef"`) and the FFI calls it so it can return the real id to Dart.

CrdtPayload: `ChannelAdded { channel_id, name, category, channel_type }`

Emits: `NetworkEvent::ChannelAdded { server_id, channel_id, name, channel_type }`

Broadcasts via MLS `MessageEnvelope::CrdtOp` or plaintext `HavenMessage::CrdtOpBroadcast`.

## handle_remove_channel()

`sync_handler.rs:handle_remove_channel()` — Removes a channel from a server.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `ChannelRemoved { channel_id }`

Emits: `NetworkEvent::ChannelRemoved { server_id, channel_id }`

Standard broadcast pattern (MLS or plaintext fallback).

## handle_rename_server()

`sync_handler.rs:handle_rename_server()` — Renames a server.

Permission: `Permission::MANAGE_SERVER`

CrdtPayload: `ServerRenamed { new_name }`

Emits: `NetworkEvent::ServerUpdated { server_id }` — triggers Dart-side provider invalidation for `myPermissionsProvider`, `myRoleProvider`, `serverMembersProvider`.

Standard broadcast pattern.

## handle_rename_channel()

`sync_handler.rs:handle_rename_channel()` — Renames a channel within a server.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `ChannelRenamed { channel_id, new_name }`

Emits: `NetworkEvent::ChannelRenamed { server_id, channel_id, new_name }`

Standard broadcast pattern.

## handle_update_server_setting()

`sync_handler.rs:handle_update_server_setting()` — Updates a key-value server setting.

Parameters include `key: String` and `value: String` — generic settings store.

No explicit permission check in the handler (relies on caller-side validation or the CRDT op validation in `handle_envelope_crdt_op`).

CrdtPayload: `ServerSettingChanged { key, value }`

Emits: `NetworkEvent::ServerUpdated { server_id }`

Standard broadcast pattern.

## handle_delete_server()

`sync_handler.rs:handle_delete_server()` — Deletes a server. Owner-only. **CRDT-op-only tombstone (Step 9D)** — deletion is a replicable `CrdtPayload::ServerDeleted`, NOT the old one-shot, so an OFFLINE member reconciles it on reconnect (the old one-shot was missed forever).

Parameters: `server_states`, `mls`, `event_tx`, `ws_cmd_tx`, `ws_room_peers`, `sig_cmd_tx`, `bundle_keypair`, `local_peer_str`, `local_device_id`, `server_id`

Permission: `Permission::MANAGE_SERVER` (checked via `state.has_permission()`)

Flow:
1. Permission check — error message says "only the owner can delete the server"
2. **Capture `member_targets` (every member except us) BEFORE the op applies.** `ServerDeleted` DRAINS `members`/`roles`/`channels` as part of `apply_op`, so reading `state.members` afterward to decide who to notify iterates an empty map.
3. Create + apply `CrdtPayload::ServerDeleted { deleted_at }` — sets `ServerState.deleted`, drains members/roles/channels, but KEEPS the shell + op_log
4. Persist: `save_state` + `insert_op` (mandatory — `op_log` is `#[serde(skip_serializing)]`, so without `insert_op` the owner stops serving the tombstone after restart)
5. Fan the op to `member_targets` AND to our OWN siblings (`fan_to_own_siblings`): MLS `MessageEnvelope::CrdtOp` when the group exists, and the plaintext `CrdtOpBroadcast` twin **UNCONDITIONALLY**, not `if !mls_sent`. The old `if !mls_sent` guard measured the WRONG end of the wire: it only fired when OUR OWN encrypt failed, never when a perfectly reachable receiver simply couldn't read MLS (no leaf yet, since a parked join completes its CRDT half before co-presence forms the leaf, by design, or a skewed epoch). Combined with the pre-apply-membership bug above, the fallback had been dead code on every path since it was written: deletions only ever reached members through the MLS `SendToRoom`. Field-caught by the fleet (`scripts/fleet_pending_join.ps1 -DeleteBeforeMessage`): a parked-admitted member with no MLS leaf logged `Received MlsChannelMessage for unknown group` and kept the server forever. Duplication is free (`ServerDeleted` ingest is owner-author validated at every site and `apply_op` is idempotent). See memory `feedback_mls_first_fallback_dead_targets` (eight sibling MLS-first-else sites still pending the same sweep).
6. Tear down our local MLS group, but **KEEP the CRDT tombstone shell + signaling registration** so we keep serving the tombstone to reconnecting peers (no `server_states.remove` / `delete_server`)
7. Emit `NetworkEvent::ServerDeleted { server_id }`

The bespoke one-shot `ServerDeleteBroadcast` / MLS `ServerDelete` SEND is removed; their receivers were converted to apply a tombstone (rollout safety for a pre-9D peer). Tombstoned servers are hidden from `get_joined_servers` (and harness `servers()`). **Owner-author of a `ServerDeleted` op is validated at EVERY ingest** (the `CrdtOpBroadcast`/`handle_envelope_crdt_op` `allowed` matches + a filter before `merge_ops` in BOTH `SyncResponse` and `handle_envelope_sync_resp`, checked against the receiver's own role map — never the relayer). Reconnect self-heal: a synced op that sets `is_deleted()` emits `ServerDeleted`; a plain kick (self no longer in members after merge) or ban emits `MemberLeft`.

## handle_join_server()

`sync_handler.rs:handle_join_server()`: initiates joining a server by ID. **Rewritten 2026-08-29 for pending joins rung 1: the join is CRDT-FIRST, no MLS KeyPackage rides the request at all.** The design assumption that a carried KeyPackage was the hard part turned out false: the coordinator admits into the CRDT and sends the snapshot + op log, and the MLS leaf is a SEPARATE leg the coordinator starts on next co-presence (`MlsKeyPackageRequest` -> fresh KP -> batch add -> `MlsWelcome`), exactly the existing recovery machinery. A carried-KP rung 2 has a real prerequisite first: the KP private half lives only in OpenMLS's in-RAM `MemoryStorage`, and `persist_mls_state` is not called after minting, so a restart before any incidental persist loses it.

Parameters: `pending_server_joins`, `ws_cmd_tx`, `ws_room_peers`, `cmd_tx`, `server_id`, `twitch_proof_json`, `nsfw_confirmed`, `crdt_store`, `master_keypair`, `device_peer_id`, `db_path`, `db_passphrase`

Flow:
1. Stamp a millisecond nonce, `requested_at = now_ms()`. This is the request's identity on the wire: every answer (a reject, a `join_resolved` ring frame) names it, so a copy replayed out of a three-day ring can never resolve or kill a NEWER request.
2. Build our own master-signed device list ONCE (`crypto_handler::build_local_device_list`) and cache it on the `PendingJoin` entry for every re-send. A member serving this from the ring has never been online with us, so the carried list is the only thing that can attribute the request to our MASTER instead of to this device.
3. Construct `PendingJoin { twitch_proof_json, nsfw_confirmed, requested_at, parked: false, last_deposited_at: 0, device_list }`.
4. **Persist the row FIRST**, `crdt_store.upsert_pending_join(pending_join_row(&server_id, &pending, "pending", ""))`, before anything can go wrong. A crash inside the 15s live window still leaves a row the boot path picks up; a join that completes deletes it.
5. Insert into `pending_server_joins` (RAM).
6. Join the WS relay room: `WsCommand::JoinRoom { room_code: server_id }`.
7. Send `HavenMessage::ServerJoinRequest { server_id, twitch_proof_json, nsfw_confirmed, requested_at, device_list, parked: false }` to every peer already visible in the WS room. If none are visible yet, the `RoomMembers` handler in `swarm.rs` picks up `pending_server_joins` and sends it when peers show up.
8. Spawn a **4-second** `NodeCommand::RetryPendingJoin { server_id }` task (`handle_retry_pending_join()` re-asks every room peer, and members serve a repeat inside their retry window, so a dead elected coordinator degrades to the old fan-out rather than a stuck join), then a **15-second** `NodeCommand::CheckPendingJoinTimeout { server_id }` task.

The MemberAdded / snapshot / SyncResponse admission happens in `swarm.rs`'s `ServerJoinRequest` arm (see `rust_swarm_event_loop.md`); completion is detected in the `ServerStateSnapshot`/`SyncResponse` handling when the pending entry is removed.

**2026-09-05 (rung 2 + the short window):** `handle_join_server` mints the join's MLS KeyPackage ONCE per row through `crypto_handler::mint_key_package` (generate + `persist_mls_state`, the only mint site in `node/`) and stores it on `PendingJoin.key_package` / the `pending_server_joins.key_package` column; `deposit_parked_join` puts it on the PARKED ring copy only (a live request carries `None`). Two timers are armed per request: `JOIN_EMPTY_ROOM_WINDOW` (3 s, `CheckPendingJoinTimeout { only_if_empty: true }`) parks only if `ws_room_peers[server_id]` exists and holds nothing but our own ids; `JOIN_LIVE_WINDOW` (15 s) is the authority otherwise. `discard_join_key_package` (called LAST in `handle_join_refused` and `handle_discard_pending_join`) deletes the unused bundle via `MlsManager::discard_key_package` and persists. `request_channel_catchups` is the one definition of the connect-time channel catch-up, re-issued after the Welcome that ends a parked join. The `ChannelSyncRequest` / `ChannelSyncProbe` MLS/Olm twins (`handle_envelope_channel_sync_req` / `handle_envelope_channel_probe`) gate on `crypto_handler::channel_readable_by` (membership-or-public AND `can_see_channel`) before serving anything.

## handle_check_pending_join_timeout()

`sync_handler.rs:handle_check_pending_join_timeout()`: the 15s live window elapsed with nobody there to answer. **This is not a failure any more (rewritten 2026-08-29).** The old behaviour removed the pending entry and emitted `ServerJoinFailed`; now the join PARKS:

1. No-op if the entry is already gone (join completed / discarded) or already `parked` (a stale timer from an earlier attempt).
2. `pending.parked = true`, stamp `last_deposited_at = now_ms()`.
3. `deposit_parked_join()` writes the copy into the server room's `~join` ring.
4. `crdt_store.upsert_pending_join(pending_join_row(&server_id, pending, "pending", ""))`: the row's `state` column stays `"pending"`; only `parked`/`last_deposited_at` (RAM-only fields) changed.
5. Emit `NetworkEvent::ServerJoinParked { server_id }`.

The node STAYS in the room, which is how both legs of the eventual answer reach it: the relay buffers targeted frames (snapshot, SyncResponse, rejects) and replays them on this device's next join of that room, and the `~join` ring catch-up is gated on room membership. `ServerJoinFailed` has no Rust emitter anywhere any more (the variant stays in `types.rs` for old Dart builds).

## handle_discard_pending_join()

`sync_handler.rs:handle_discard_pending_join()`: the user gave up on a pending or rejected tile (`NodeCommand::DiscardPendingJoin`). Removes the RAM entry, `crdt_store.delete_pending_join(server_id)`, leaves the WS room, emits `NetworkEvent::PendingJoinUpdated { server_id, state: "discarded", reason: "" }`.

Before the room goes, `join_lane::withdraw` sends our master-signed withdrawal of the ask (into the `~join` ring and live, sealed like the ask): the ring copy of the ask cannot be recalled, but every member that reads the withdrawal before it records a `JoinWithdrawn` op and admits nobody on it (wiki `security_write_gates` §83). What keeps the discard local is still that no row means no boot rejoin of that room, which is what would otherwise let a late admission's buffered snapshot land.

**A joiner's withdrawal, member side (`handle_join_withdrawn`, `refuse_withdrawn_ask`).** Opened from a join box (live or out of the ring; `join_hold` never holds one, so it is noted before any parked ask it spends leaves the hold at the ring's end): a withdrawal that verifies for its joiner, from a sender nobody revoked, for a joiner not in, is only NOTED in RAM (`join_withdrawals`, bounded and fair per server). The ask arm checks the notes for the ask's joiner and stamp, counting a note only from a device the ask's own roster counts (an ask with no roster: the device that sealed it); an ask the verdict would admit that meets one is refused `join_withdrawn` (`refuse_withdrawn_ask`: a rejection plus a ring resolution), and a member who may kick the joiner also authors `JoinWithdrawn` (through `author_op`, MLS-first with the Olm twin). Traps: writing an op per withdrawal heard (strangers mint identities; HOL-SEC-271); a record by a member without kick rights (the fold refuses it: its author picks its point); holding a withdrawal with the asks (a full hold dropped it) or releasing a parked ask before its ring ends (`RING_WAIT`, never `HOLD_WAIT`); writing a withdrawal for a joiner already in; spending a newer ask than the one named.

## pending_join_row()

`sync_handler.rs:pending_join_row(server_id, pending: &PendingJoin, state, reason) -> PendingJoinRow`: builds the persisted twin of a live `PendingJoin` for the CrdtStore actor. `created_at` is always set to `pending.requested_at`, but it is only used on INSERT: the DB `upsert_pending_join` preserves the ORIGINAL `created_at` on conflict, so a repeat request keeps saying when the user first asked while `requested_at` becomes the new nonce.

## deposit_parked_join()

`sync_handler.rs:deposit_parked_join(ws_cmd_tx, server_id, pending: &PendingJoin)`: writes the parked copy of a request into the server room's `~join` ring via `WsCommand::SendToRoomTopic { room_code: server_id, topic: JOIN_TOPIC, data }`. The frame is a `HavenMessage::ServerJoinRequest` with `parked: true` and **`twitch_proof_json` deliberately stripped to `None`**: the ring is readable by any socket in the room for its whole retention (anyone holding the invite link), and a peer id is accepted exposure while a Twitch account name tied to that peer id is not. A member reading a proofless request on a Twitch-gated server takes no action (see the `parked` rules in the `ServerJoinRequest` arm), so the join simply waits for co-presence, where the LIVE re-request still carries the proof and today's gate runs unchanged.

Called from `handle_check_pending_join_timeout` (first park) and from the `WsEvent::RoomMembers` re-deposit (every `REDEPOSIT_INTERVAL_MS` = 12h while still parked, in `swarm.rs`).

## publish_join_resolution()

`sync_handler.rs:publish_join_resolution(ws_cmd_tx, server_id, joiner_master, requested_at, admitted, reason, op_json)`: publishes a member's answer to a join into the room's `~join` ring as `HavenMessage::ServerJoinResolved`. Two jobs at once: it reaches a joiner that is not here right now (read on their next `TopicCatchup`), and it tells every OTHER member the join is already resolved so one that returns days later does not re-serve it. `op_json` carries the `MemberAdded` op JSON when `admitted`, `None` otherwise.

## is_interactive_reason()

`sync_handler.rs:is_interactive_reason(reason: &str) -> bool`: `reason.starts_with("nsfw_confirm:") || reason.starts_with("twitch_required:")`. These refusals are really QUESTIONS (the member is asking the joiner for something, and the next request carries the answer), handled differently at both ends: a member never writes one into the `~join` ring (a question parked in a TTL buffer would re-serve on every member's catch-up for days), and the joiner never keeps a row for one (a persisted tile would restore the pending join at every boot and pop the same dialog forever).

## handle_join_refused()

`sync_handler.rs:handle_join_refused(pending_server_joins, event_tx, crdt_store, server_id, reason)`: the ONE place a refusal lands on the joiner, whichever leg carried it (the targeted `ServerJoinRejected`, or a `join_resolved{admitted: false}` frame out of the ring). **Since the join lock (2026-09-28) a refusal NEVER ends a join**: a removed member or a modified client can fake one, so the row, the room, the ring copy and the timers all stay, and a real admission still completes it (the completion path then emits `PendingJoinUpdated{admitted}` so the tile goes).

- **Interactive reason** (`is_interactive_reason`, NSFW consent / Twitch proof): `TwitchJoinRejected` fires ONCE per ask (`pending.asked`), and the ask stays open under it but stops parking and re-sending. The user's answer re-asks through `handle_join_server` (fresh nonce); Dart discards the pending join if the user cancels the prompt (`showNsfwConfirmDialog` / `showTwitchJoinDialog` `.then`).
- **Final reason**: `pending.refused = reason`, row state `rejected` (via `tile_state`); `TwitchJoinRejected` only `if !pending.parked`; `PendingJoinUpdated { state: "rejected", reason }`. A repeat of the same reason is ignored. A refused join still parks (silently, no `ServerJoinParked`) and deposits its ring copy, so a real member can admit it later. Boot restores `rejected` rows as live joins too.

## The join lock, joiner side (2026-09-28)

Design: `design_A_frame_authority.md` "BUILT (session 16, the join lock)"; memory `project_join_lock`.
- `handle_join_server` builds the `PendingJoin` (card + avatar up to 256 KB ride inside the request) and asks the relay for the lock (`request_join_lock` -> `WsCommand::LockGet`); nothing is sealed until a chain verifies. `handle_join_lock_chain` verifies it back to the owner (40-hex id + founding nonce, or the invite's `owner=`), stores it on `pending.lock`, sends the live copies the first time and deposits a parked copy that waited for it.
- Every answer to our join is HELD (`hold_join_answer`, which asks for the lock again) and judged only against a read asked after it arrived (`pending.lock_asks` pairs replies with asks): `judge_join_answer` opens it only from the newest door; an older door that genuinely sealed it = `Stale` -> `reask_join` (new nonce, sealed to the newest door, once per lock; a join our leave waits on asks again only once in all, and only when the stale box opens to a `SyncResponse`). The hold keeps 16 answers per join; a full one gives up the oldest answer of the sender holding the most (counting the newcomer, whose own share loses a tie; `make_room_for_answer`), so one flooding socket only rotates its own answers.
- `recent_join_of` / `note_completed_join` / `recent_join_answer`: for 5 min after completion, a sync answer sealed to our reply key from the verified door still merges (a real admission overtakes a stale one).
- `reask_join_locks` (batch tick) re-asks every 15 s while a join has no lock or holds answers; `send_pending_request` asks for the lock when a device appears and nothing could be sealed yet.
- Member side: answers are sealed from `state.join_lock.newest_door()`; a member's parked ask sealed after its admission (`member_since`) is served again.
- **0.14 member side.** Every ask passes one verdict shared with the answer before anything is written (HOL-SEC-192, d42cad43): only the member that answers stores the asker's roster and card; one that steps aside holds them in `node/join_stash.rs` (RAM, bounded per ask, count and bytes, fair per server) and lands them once the asker's admission folds in. A member back from away judges no ask while the relay's newest door is not one its state holds (`join_hold`, at most the relay's 60 s grace). An away device answers no door ask and serves no hidden first join ask (d0c101a2: its view is frozen); a hidden sender reaches at most three provers per broadcast, picked per frame from its seal head, and members answer door asks only when the frame picked them (d75229ee).
- **Invite reset (2f06e8ed).** The owner's `JoinKeySet` retires the old key (newest 8 kept) and moves the lock at once. The joiner's ask names its invite key (`hollow-join-ask2`); `join_verdict::link_refusal` refuses an old link FIRST, before any gate that names the server (`invite_reset`; a pre-reset joiner build gets `invite_outdated`); a box a retired key opens is refused as reset whatever it asks. While the key in force was set no later than the owner identity's newest cut (its roster's newest recovery, the owner devices' own cut-off record of a lost removal, or when a member's hold of the owner's devices began; `ServerState::join_key_waits`), a newcomer naming it gets NO answer and no ring resolution (`Verdict::Later`, HOL-SEC-235), however the hold ends: its parked ask stays open and is judged again, refused as reset once a settling or an invite reset replaces the key. `sets_missing_join_key` lets only the lowest caught-up owner device in the room, not away, with no join or whole-log fetch under way, set a missing key.
- **Join lock writes are device-bound (5af8f7b7, 898b145c).** Every lock link carries a device proof (`hollow-lock-dev1`); change keys are sealed to the devices the stored roster counts (8 per identity, closest to the phrase first) once the fold accepts device grants. Removing any member identity's device moves the lock (a mod remover moves first; settled only by a door minted after no MLS group of the server lists the removed leaf, at most once per identity and server per 10 min). An owner whose offers the relay never keeps (a 0.13 relay drops the proof) backs off after each miss up to 10 min. A recovery that drops a device moves the lock in every server of that identity. A stranger joiner of a cut server parks the lock op until the owner's roster lands (92c504bf); a hidden member's door ask waits for the relay's chain read (or 15 s), re-reads the chain every 20 s and asks again when it shows a lock past its door (9dca9022).

## Re-entry after a phrase recovery (shared servers, F5, 0.14.3)

A recovering fresh install learns its servers from friends (`shared_servers`). A keyed entry
re-enters through the join lock like an invite, signing no ask. A KEYLESS entry is taken only
for a self-certifying id (a pinned one syncs by state vector, which never ends a digest round,
so it could never complete). A keyless entry (the friend's
fold keeps the key only because part A's hold counts a cut-off device's `JoinKeySet`, or its
fold has not rebuilt under the roster yet: `ServerState::join_key_dropped`) is a SYNC re-entry:
`PendingJoin.sync_from` lists the friend devices that named it, `ask_join_lock` returns at once
for it (no lock, no join box), swarm `ask_sync_reentries` sends a digest ask over the skeleton
Carried to one source (next source after 15 s of silence, 6 asks; an answer to the open round
restarts its 105 s lapse clock, `Joins::progressed`; a lapsed one forgets its sources as answered,
`Asks::forget_answered`, so each one's next arrival asks again), and the `SyncResponse` arm
takes answers only from those devices, ends the re-entry on a founding op for another owner
(`end_sync_reentry_or_leave`, nothing kept, the answer's rosters included: they are kept only once
the fold shows the server is ours), and completes only on the answer that ends that
device's digest round (`OpSync::ends_round`); only an answer to the open round
(`OpSync::answers_round`) puts the next ask off, so a source sending bare answers (a deferred
witness answer rides a nonce-less `SyncResponse` with no ops and no digest) cannot stall it. Traps: the Olm `Carried` gate drops every OTHER
pending join's `SyncResponse` (answers come from the reply key), so a new pending-join kind
that syncs must pass that gate on purpose; the skeleton sits in `server_states` while pending,
so `Joins::lapsed`'s "joined" means held AND no join pending, and the lock keeper is told to
wait (`set_restoring`) or it mints an owner base for a fold that seats only us. The witness
restore registers only on a later tick (5 s, after the store rows land), so a COMPLETED sync
re-entry stays in that wait (`Joins::reentered`) until that restore registers or a settling is
held; without it the lock keeper minted F's lock over the members' door on the completion tick.
Never judge that wait by seats: an "I don't know" rollback settles on a state that seats only us,
and the lock must then come (review F5c). The wait covers keyed re-entries of servers we own as
well: a 0.14.2 friend still names the cut-off device's key, and that re-entry ends in the same
fold that seats only us. Members keep the cut-off device's door meanwhile
(part A keeps its `JoinLock` op, `lock_maker_counts`), so they stay visible in the room. Rows:
`security_write_gates` §64.

## send_join_rejection()

`sync_handler.rs:send_join_rejection(ws_cmd_tx, server_id, joiner_device, joiner_master, requested_at, reason, catchup_secs)`: refuses a join on BOTH legs. The targeted leg goes to the joiner's DETERMINISTIC server room (`send_message_to_peer_in_room`), not through presence lookup, so the relay buffers it for an absent joiner and replays it on that device's next join of that room. When `requested_at != 0 && !is_interactive_reason(reason) && catchup_secs > 0`, also calls `publish_join_resolution(.., admitted: false, ..)`. Interactive reasons are deliberately NEVER written into the ring (see `is_interactive_reason`).

## handle_change_role()

`sync_handler.rs:handle_change_role()` — Changes a member's power role.

Parameters include `peer_id` (target) and `new_role` (string).

Permission: `state.can_change_role(&local_peer, &peer_id, &new_member_role)` — tier-gated, can only change roles of members below your own rank.

Key detail on CRDT priority: Uses the **author's** (local user's) role priority, not the target role's priority. This ensures demotions work correctly — an Owner (priority 3) demoting an Admin (priority 2) to Member sends priority 3, which beats the existing priority 2 in the AdminLwwReg (Last-Writer-Wins Register).

```rust
let author_role = state.get_role(&local_peer);
let op = state.create_op(CrdtPayload::RoleChanged {
    peer_id, role: new_member_role, priority: author_role.priority(),
});
```

CrdtPayload: `RoleChanged { peer_id, role, priority }`

Emits: `NetworkEvent::RoleChanged { server_id, peer_id, new_role }`

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast` (does NOT use MLS envelope for role changes — iterates members directly).

## handle_kick_member()

`sync_handler.rs:handle_kick_member()` — Kicks a member from a server.

Permission: `state.can_kick(&local_peer, &peer_id)` — tier-gated.

Critical ordering: Collects broadcast targets BEFORE `apply_op()` removes the member from `state.members`.

```rust
let broadcast_targets: Vec<String> = state.members.keys()
    .filter(|m| *m != &local_peer)
    .cloned()
    .collect();
let _ = state.apply_op(&op);
```

CrdtPayload: `MemberRemoved { peer_id }`

Emits: `NetworkEvent::MemberLeft { server_id, peer_id }`

Two-phase notification:
1. CRDT op broadcast to remaining members (excluding kicked peer)
2. Kick notification to the kicked peer specifically:
   - `MessageEnvelope::MemberKick { sid }` via Olm (`send_encrypted_message()`), PLUS plaintext `HavenMessage::MemberKickBroadcast` as redundancy

MLS cleanup after kick:
1. `mls_mgr.remove_member(&server_id, &peer_id)` — generates commit bytes
2. `mls_mgr.merge_pending_commit(&server_id)` — applies commit locally
3. `persist_mls_state()`
4. Export SFrame key for voice channel key rotation: `mls_mgr.export_secret(&server_id, "sframe", b"", 32)`
5. Emit `NetworkEvent::MlsEpochChanged { server_id, epoch, sframe_key }`
6. Broadcast MLS commit (base64) to remaining members via `HavenMessage::MlsCommit`

## handle_leave_server()

`sync_handler.rs:handle_leave_server()` — Self-removal from a server.

Guard: **Owner cannot leave**, only delete (the owner is fixed; there is no transfer). Returns error `NetworkEvent::Error` with message.

Flow:
1. Check role is not Owner
2. Create `CrdtPayload::MemberRemoved { peer_id: local_peer }` (same payload as kick)
3. Collect broadcast targets before `apply_op()`
4. Persist state with self removed
5. Broadcast CRDT op to remaining members
6. MLS self-removal: `mls_mgr.remove_member(&server_id, &local_peer)`, merge commit, broadcast MLS commit to remaining members. On MLS removal failure, falls back to `mls_mgr.remove_group(&server_id)` (force-drops the group locally)
7. Remove from `server_states` HashMap
8. Unregister from signaling: `SignalingCmd::Unregister`
9. Leave WS relay room: `WsCommand::LeaveRoom`
10. Delete server state from SQLCipher
11. Emit `NetworkEvent::ServerDeleted { server_id }` — same event as deletion, Dart side handles identically (server disappears from UI)

**0.14: the leave lands (24224155, `node/leave_book.rs`).** The leave op is kept in the `LeaveBook` (32 leaves, 30 days, saved), and this device keeps the server's room and door until the owner's own answer shows the membership closed; it re-hands the op whenever an owner device comes online. A sibling that hears its identity's own signed leave records it and ends a join it was ANNOUNCED, judged by the leave's clock. The book also keeps the EARLIEST leave since the ask that opened the membership (`opened_by`, `AskFloor`), which a later rejoin's ask names (d0c101a2). While the relay refuses the server a pending leave waits and lands on the lift (`unsent_ops`).

**A leave while a join of ours is pending (Nov 26).** After the owner check, a leave whose join may still land (`leave_waits_for_join`: our ask out live, a held answer, an adopted state, a re-entry) marks it `leaving` (`LeaveWait`) and returns: the tile goes, the row turns into a `leaving` row (`LEAVING_ROW`, `left_at`; `PendingJoinRow::shows_tile` hides it from `list_pending_joins`), the KeyPackage is discarded, the join stops asking (`stops_asking`) and never parks. When it lands, `handle_sync_response` keeps the state (stored), queues the leave (`LeaveBook::leave_on_landing`), rejoins the room for the leave book and RETURNS before every post-join step (no Joined, sibling announce, profile asks, pledge, KeyRequests or KeyPackage); the event loop runs it at the top of its next turn, before it reads another event (`LeaveBook::take_landed` -> `swarm::leave_server_now`, the same step as `NodeCommand::LeaveServer`; no command channel, so nothing can drop it and no leaf ask or KeyPackage answer runs in between), now a member's signed leave, and `end_join_for_our_leave` deletes the row. After `LEAVE_WAITS_FOR_JOIN` (90 s) `end_joins_our_leave_outwaited` leaves at once if the adopted state counts us; otherwise it drops the adopted state and groups and keeps the join quiet (row, room, reply key; it reads the lock only to judge a held answer) until `LEAVING_JOIN_KEEPS` (14 days, two relay retentions), then ends it with its room. Inside the wait an answer from a moved door that opens to a `SyncResponse` earns ONE re-ask (`reask_join`, `LeaveWait::reasked`), so the owner answers from the newest door. Boot (`swarm::restore_leaving_join`): a leaving row whose held state counts us leaves; past the bound it is deleted (or, with a state held, dropped with no op); else the join waits again. Anything else ends the join once the leave's path is decided (`end_join_for_our_leave`, after `author_op` for a member). Both the wait and the end withdraw our ask once (`join_lane::withdraw`), so a member that has not admitted us yet never will. Traps: ending the join before `author_op` loses it on a refused leave; leaving the room in the join's end drops a room a leave book needs; a self-leave signed without our fold's consent is refused by any owner whose admission it predates; deleting the row at the leave (or at landing) loses the membership on a restart; an answer held in RAM for its lock read at a restart is gone, so the row is marked `leaving-answered` and the next start asks once more (`ask_on_lock`, spent in `join_lane::went_out`).

## handle_ban_member()

`sync_handler.rs:handle_ban_member()` — Bans a member from a server (removal + ban list).

Permission: `state.can_ban(&local_peer, &peer_id)` — tier-gated.

Same ordering as kick: collects broadcast targets before `apply_op()`.

CrdtPayload: `MemberBanned { peer_id }` — different from `MemberRemoved`, adds the peer to the server's ban list so they cannot rejoin.

Emits: `NetworkEvent::MemberLeft { server_id, peer_id }` — same event as kick/leave.

Notification to banned peer: `HavenMessage::MemberKickBroadcast` (same message as kick — the ban distinction is server-side only).

MLS cleanup: identical to kick — `remove_member()`, `merge_pending_commit()`, epoch rotation, SFrame key export, commit broadcast.

## handle_unban_member()

`sync_handler.rs:handle_unban_member()` — Removes a member from the server's ban list.

Permission: `Permission::KICK_MEMBERS` — same permission that gates kick/ban.

CrdtPayload: `MemberUnbanned { peer_id }`

Emits: `NetworkEvent::ServerUpdated { server_id }` — NOT `MemberJoined` (unbanning does not re-add the member, they must rejoin).

Standard broadcast pattern (MLS or plaintext fallback).

## handle_label_op()

`sync_handler.rs:handle_label_op()` — Unified handler for all label CRDT operations.

Parameters include a raw `CrdtPayload` (the specific label variant) rather than separate handlers per operation.

Handles these CrdtPayload variants:
- `LabelCreated { label_id, name, color, access }` — requires `MANAGE_ROLES`
- `LabelDeleted { label_id }` — requires `MANAGE_ROLES`
- `LabelUpdated { label_id, name, color, access: Option<bool> }` — requires `MANAGE_ROLES` (`access: None` preserves the stored flag)
- `LabelAssigned` / `LabelUnassigned { peer_id, label_id }` — self-toggle allowed ONLY for an existing COSMETIC label, otherwise `MANAGE_ROLES`

Self-toggle logic (issue #32 lockdown — access labels gate channels, so self-assign would be privilege escalation): the gate is `state.can_self_toggle_label(local_peer, peer_id, label_id)` — same-identity AND the label exists AND `!access` (unknown ids fail closed). `op_allowed` uses the SAME helper at ingest so the two gates cannot drift.

Emits: `NetworkEvent::ServerUpdated { server_id }`

Standard broadcast pattern.

`handle_set_channel_public()` is gone: public channels were removed in 0.14.4. An old opening `ChannelPublicChanged` op still parses and `op_allowed` refuses it for everyone (owner included); the close is admitted. `author_public_closes` (maintenance tick, after `author_home_relays`) writes that close for each channel an older member may still serve to guests (`ServerState::channels_old_clients_serve`: the newest opening we hold or our fold's kept flag dates at or after the newest close), once per opening: every identity that may manage channels closes, no election (the first by standing may be on 0.14), through `our_caught_up_device` (the join-key setter's rule: lowest own device in the room, on screen, no join or whole-log fetch, caught up); `public_closes_named` applies both filters before naming scans the log. `author_checked` witnesses the opening (drift-bounded) so the close wins 0.14's LWW. A refused close backs off (`PublicCloseBackoff`, 30 s doubling to 1 h). Harness hook `PUBLIC_CLOSE_OFF`. Both match blocks keep a `ServerUpdated` arm for the op so it never falls into `_ =>`.

## handle_set_channel_visibility()

`sync_handler.rs:handle_set_channel_visibility()` — Sets channel visibility mode.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `ChannelVisibilityChanged { channel_id, visibility }` — `visibility` is a String ("everyone" | "moderator" | "admin").

Emits: `NetworkEvent::ServerUpdated { server_id }`

**Per-channel MLS subgroups (Option B, 2026-06-22):** channel visibility is now CRYPTOGRAPHICALLY enforced for restricted text channels. When a channel becomes restricted (`channel_uses_subgroup` true) the handler does NOT itself build the subgroup — it applies the CRDT op + emits ServerUpdated, and the swarm.rs `SetChannelVisibility` arm calls `crypto_handler::reconcile_subgroups_for_server(... Some(channel_id))` (coordinator-gated) to create + populate the subgroup (pulling qualifying members' KeyPackages). When a channel becomes `Everyone` again, this handler tears the subgroup down locally (`mls.remove_group(subgroup_id)`). The reconciler also runs on `handle_change_role` (role shifts who qualifies), on the label command arms (Assign/Unassign/Delete/Update — labels can gate channels, `only_channel = None`), on the grant/visibility-labels command arms (`Some(cid)`), on received CRDT ops in `handle_envelope_crdt_op` / `handle_incoming_request` (RoleChanged/ChannelVisibilityChanged/MemberRemoved/MemberBanned + the #32 set: ChannelVisibilityLabelsChanged/ChannelGrantSet/ChannelGrantRevoked/Label*), and on the 30s `grant_sweep_timer` when a grant expires. Kick/ban/leave drop the identity from all subgroups (`remove_identity_from_subgroups`). See `project_per_channel_mls_subgroups` + `project_channel_access_labels_grants` memories.

**Issue #32 pairing:** picking a plain tier while `visibility_labels` is non-empty makes this handler ALSO author a `ChannelVisibilityLabelsChanged{[]}` clearing op (the UI presents tier + labels as ONE selector).

## handle_set_channel_visibility_labels() / handle_set_channel_posting_labels()

Issue #32. Set (empty vec = clear) the label gate. When the gate turns ON, a plain `ChannelVisibilityChanged{"admin"}` (resp. `ChannelPostingChanged{"admin"}`) stamp is authored FIRST — pre-#32 clients drop the unknown labels op but honor the stamp, so the channel fails closed. Both ops come from one node's HLC in sequence, so replicas converge regardless of arrival order. Permission `MANAGE_CHANNELS`; visibility variant mirrors the subgroup teardown hook; posting never affects subgrouping (no reconcile).

## handle_grant_channel_access() / handle_revoke_channel_access()

Issue #32. `ChannelGrantSet { channel_id, peer_id, expires_at }` / `ChannelGrantRevoked`. Authoring-side friendly validation (channel exists, target is a member — stricter than ingest is the safe asymmetry). Permission `MANAGE_CHANNELS`; standard `author_broadcast_op` MlsFirst; the swarm arms reconcile the channel's subgroup afterwards.

## handle_set_channel_posting()

`sync_handler.rs:handle_set_channel_posting()` — Sets who can post in a channel.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `ChannelPostingChanged { channel_id, posting }` — `posting` is a String ("everyone" | "moderator" | "admin").

Emits: `NetworkEvent::ServerUpdated { server_id }`

Posting is enforced send-side (`can_post_in_channel` at the send gates) — not at ingest, by design. Clears `posting_labels` (authors the empty-labels op) when a plain tier is picked while a label gate was set.

## handle_change_role_permissions()

`sync_handler.rs:handle_change_role_permissions()` — Modifies the permission bitmask for a power role.

Parameters: `server_id`, `role` (String), `permissions` (u32 bitmask).

Permission: Requires `Permission::MANAGE_ROLES` AND the actor's role must outrank the target role (`actor_role.outranks(&target_role)`). This prevents Moderators from editing Admin permissions, for example.

```rust
let actor_role = state.get_role(&local_peer);
let target_role = MemberRole::from_str(&role);
if !state.has_permission(&local_peer, Permission::MANAGE_ROLES) || !actor_role.outranks(&target_role) {
    // denied
}
```

CrdtPayload: `RolePermissionsChanged { role, permissions }`

Emits: `NetworkEvent::ServerUpdated { server_id }` — triggers Dart-side `myPermissionsProvider` invalidation.

Standard broadcast pattern.

## handle_mute_member() / handle_unmute_member()

`sync_handler.rs:handle_mute_member()` — Server-wide mute (read-only member). Parameters: `server_id`, `peer_id` (normalized to MASTER via `resolver::resolve` before the op), `expires_at` (epoch ms; `u64::MAX` = permanent).

Permission: `state.can_mute(&local_peer, &target)` — same hierarchy as kick/ban (KICK_MEMBERS + actor outranks target). Unmute requires KICK_MEMBERS only.

CrdtPayload: `MemberMuted { peer_id, expires_at }` / `MemberUnmuted { peer_id }` — stored in `ServerState.muted_members: HashMap<String, AdminLwwReg<u64>>` (master-keyed). Expiry is LAZY: `is_muted(peer, now_ms)` compares against the wall clock — no timers anywhere. `MemberUnmuted` writes 0 then retain-prunes (mirrors the MemberUnbanned sweep).

Emits: `NetworkEvent::ServerUpdated`. Standard broadcast pattern (MLS + plaintext CrdtOpBroadcast).

Enforcement: send-side in `message_ops::handle_send_channel_message` + `file_handler::handle_send_file`; receive-side (LIVE path only, never sync backfill) in `message_ops::handle_envelope_channel_message` + both FileHeader ingest paths. See memory `project_moderation_trio`.

## handle_set_channel_slow_mode() / handle_set_channel_media_only()

`sync_handler.rs` — Both are one-call wrappers over `author_broadcast_op` (MANAGE_CHANNELS gate → op → persist → ServerUpdated → MLS-first broadcast); the old shared `handle_channel_moderation_change()` body was absorbed into the driver.

CrdtPayload: `ChannelSlowModeChanged { channel_id, seconds }` (u32, 0 = off) / `ChannelMediaOnlyChanged { channel_id, media_only }` — stored as `ChannelInfo.slow_mode` / `ChannelInfo.media_only`.

Slow mode: minimum seconds between messages per member; Moderator+ (and Owner) are EXEMPT (`ServerState::bypasses_slow_mode`). Send-side gate uses `MessageStore::latest_own_channel_ts` (is_mine=1); receive-side gate (live path only) uses `channel_sender_has_msg_in_range` on signed timestamps. Message edits are never gated.

Media-only: only image/GIF/video attachments allowed (`img || vthumb.is_some() || mime.starts_with("video/")`); captions ride the file message row; standalone text and other file types rejected at send + dropped at live ingest. The channel file-send path also runs `can_post_in_channel` here (gap closed 2026-07 — it historically skipped posting permission).

## handle_set_nickname()

`sync_handler.rs:handle_set_nickname()` — Sets a per-server nickname for a member.

Permission: Members can set their own nickname. Setting another member's nickname requires `Permission::MANAGE_ROLES` (Admin+).

CrdtPayload: `NicknameChanged { peer_id, nickname }`

Emits: `NetworkEvent::MemberJoined { server_id, peer_id }` — reuses the MemberJoined event to trigger Dart-side member list refresh (not a true "join" event).

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast` (no MLS wrapper for nickname changes).

## handle_set_twitch_username()

`sync_handler.rs:handle_set_twitch_username()` — Sets the verified Twitch username for a member in a server.

Permission: Same as nickname — self or `Permission::MANAGE_ROLES`.

CrdtPayload: `TwitchUsernameChanged { peer_id, twitch_username }`

Emits: `NetworkEvent::MemberJoined { server_id, peer_id }` — same refresh trick as nickname.

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast`.

## handle_request_channel_sync()

`sync_handler.rs:handle_request_channel_sync()` — On-demand message sync when user opens a channel.

Parameters include `channel_sync_sent: &mut HashMap<String, std::time::Instant>` for deduplication.

Dedup: Skips if the same `"{server_id}:{channel_id}"` key was synced within the last 5 seconds.

Flow:
1. Check dedup key, insert current instant
2. Open MessageStore, query latest channel timestamp via `store.get_latest_channel_timestamp()`
3. Query per-sender timestamps via `store.get_per_sender_timestamps()` — for gap-aware sync
4. Send `HavenMessage::ChannelSyncRequest { server_id, channel_id, since_timestamp, sender_timestamps }` to all online server members

The sync request includes both a global `since_timestamp` and per-sender timestamps, enabling the responder to identify exactly which messages the requester is missing per sender (prevents re-sending messages already received from other sync sources).

## handle_update_channel_layout()

`sync_handler.rs:handle_update_channel_layout()` — Updates the channel ordering/category layout for a server.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `ChannelLayoutUpdated { layout_json }` — the layout is stored as a JSON string in the CRDT.

Emits: `NetworkEvent::ServerUpdated { server_id }`

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast`.

## handle_pin_message()

`sync_handler.rs:handle_pin_message()` — Pins a message in a channel.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `MessagePinned { channel_id, message_id }`

Emits: `NetworkEvent::MessagePinned { server_id, channel_id, message_id }`

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast`.

## handle_unpin_message()

`sync_handler.rs:handle_unpin_message()` — Unpins a message from a channel.

Permission: `Permission::MANAGE_CHANNELS`

CrdtPayload: `MessageUnpinned { channel_id, message_id }`

Emits: `NetworkEvent::MessageUnpinned { server_id, channel_id, message_id }`

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast`.

## handle_set_storage_pledge()

`sync_handler.rs:handle_set_storage_pledge()` — Sets how much disk space a member pledges to a server's vault.

No explicit permission check — any member can set their own pledge. The `peer_id` in the payload is always `local_peer`.

CrdtPayload: `StoragePledgeChanged { peer_id, pledge_bytes }` — `pledge_bytes` is u64 (bytes).

Emits: `NetworkEvent::ServerUpdated { server_id }`

Broadcasts via plaintext `HavenMessage::CrdtOpBroadcast`.

(`handle_check_pending_join_timeout()` moved — see the section right after `handle_join_server()` above; it now PARKS instead of failing.)

## build_channel_sync_batch() (the ONE channel-sync responder)

`sync_handler.rs:build_channel_sync_batch(store, sid, cid, since, sender_timestamps, gap, partial_ok, until)` builds one page (at most 200 messages): per-sender query when watermarks exist else the legacy single timestamp; `channel_sync_items()` packs `SyncMessageItem`s with reactions, file metadata (one `IN (...)` query) and link previews, stamps `total` + `has_more`. `channel_sync_items` is the channel twin of swarm's `build_dm_sync_items`; both return `SyncPage { items, truncated }` and **every responder must OR `truncated` into its `has_more`** (see `rust_types.md` § Sync Batches).

Callers: the `ChannelSyncRequest` arm in swarm.rs (Olm or plaintext), which first asks `crypto_handler::sync_partner(state, peer, Some(channel))`: a device of a CURRENT member who may see the channel, not revoked (HOL-SEC-194, c7caff62: a member page carries deleted posts' text, so no one else gets a page, and a member device the responder cannot place yet is refused until its roster lands, then gets its whole history on the retry). The never-filled `pending_sync_requests` queue and `flush_pending_sync_requests` are GONE (their flush served the page with no check), as are the MLS `SyncReq`/`SyncResp`/`ChannelSyncReq`/`ChannelProbe` envelope handlers: catch-up asks ride Olm (`Carried`).

**Held from X (AR-39, e45c0bec, wiki `security_write_gates` §65).** A device lacking part of a channel (it cleared it, or its history begins later) serves only rows from ONE held-from row X picked by one rule from its own rows (`MessageStore::channel_held_from`), and says so with `held_from`, so a cleared holder and a late one answer alike and no ask finds the floor. A 0.14 asker sends `partial_ok: true` (and `until` to bound what it asks of a partial holder), takes those rows and asks other holders for the rest; an older asker whose ask reaches below X gets an empty page with more to come (`Page::Stuck`) and asks another holder. A device that held nothing notes what it lacks as a hole before the rows land (`note_held_page`) and asks for it after catching up. A cleared device counts what its clear took as held per sender and per day (`count_cleared_batch`, `channel_cleared_*` tables; `channel_ask_spans`/`channel_gap_anchor`), so its asks match the ones it would have sent without the clear and it still gets the posts it missed while away. Dart reads `channel_history_cleared` for the empty-state copy ("Older messages were cleared from this device." / "Older messages aren't on this device yet.").

**Server clear (ef4f4ac2).** Settings > Files & storage > Clean up clears every server; a server's own Files & storage page clears that server only. Cleared history stays gone on every path (relay replay, push, synced item, file card, reactions, paging below the floor); a post from a member whose clock trails ours lands if the clear never held it. A clear cut short finishes at the next start. Each clear batch also keeps, before its rows go, the newest proven date per (server, sender, device) in `channel_cleared_devices` (`count_cleared_proofs`; at most 64 devices per sender, 4,096 pairs per server), so a later retire's post window never drops below it (7555cddd).

## handle_envelope_crdt_op()

`sync_handler.rs:handle_envelope_crdt_op()` — Processes incoming CRDT ops received via MLS `MessageEnvelope::CrdtOp`.

This is the **receiver-side** permission validation for all CRDT operations. Every op received from another peer is checked here before being applied.

Parameters: `server_states`, `bundle_keypair`, `event_tx`, `sid`, `op_json`

Flow:
1. Deserialize `CrdtOp` from `op_json`
2. **`state.op_allowed(&op)`** — the ingest permission matrix now lives ONCE as a method on `ServerState` (`crdt/server_state.rs`), shared verbatim with the plaintext `CrdtOpBroadcast` ingest in swarm.rs so the two can never drift. Override-aware (`get_permissions`, honoring `RolePermissionsChanged`), validates `op.author` (the creator), never the transport sender.

| CrdtPayload variant | Permission required (in `op_allowed`) |
|---|---|
| `ChannelAdded`, `ChannelRemoved`, `ChannelRenamed`, `ChannelLayoutUpdated` | `MANAGE_CHANNELS` |
| `RoleChanged { peer_id, role }` | `state.can_change_role(&op.author, peer_id, role)` |
| `ServerRenamed`, `ServerSettingChanged` | Owner or Admin |
| `MemberRemoved { peer_id }` | Self-removal (`peer_id == op.author`, voluntary leave) always allowed; otherwise `KICK_MEMBERS` + must outrank target |
| `MemberAdded` | Must be a current member (`is_member`, resolver-aware) |
| `NicknameChanged` / `TwitchUsernameChanged` / `StoragePledgeChanged { peer_id }` | Self or Owner/Admin |
| `MessagePinned`, `MessageUnpinned` | `MANAGE_CHANNELS` |
| `RolePermissionsChanged { role }` | `MANAGE_ROLES` + must outrank target role |
| `MemberBanned` / `MemberMuted { peer_id }` | `KICK_MEMBERS` + must outrank target |
| `MemberUnbanned` / `MemberUnmuted` | `KICK_MEMBERS` |
| `ChannelVisibilityChanged`, `ChannelPostingChanged`, `ChannelPublicChanged`, `ChannelSlowModeChanged`, `ChannelMediaOnlyChanged` | `MANAGE_CHANNELS` |
| `LabelCreated`, `LabelDeleted`, `LabelUpdated` | `MANAGE_ROLES` |
| `LabelAssigned { peer_id }`, `LabelUnassigned { peer_id }` | Self or `MANAGE_ROLES` |
| `EmojiAdded` (+ name/hash validation) / `EmojiRemoved` | `MANAGE_EMOTES` |
| `ServerDeleted` | Owner only (tombstone) |
| `ServerCreated` | Always allowed |

3. If not allowed: log `[HOLLOW-SECURITY] REJECTED MLS CrdtOp from {author}` and return
4. Apply op: `state.apply_op(&op)`; check if actually new (op_log length before/after)
5. If new: persist state + op via CrdtStore, then `emit_crdt_apply_event()` emits the NetworkEvent per payload type (extracted helper; the plaintext twin in swarm.rs keeps its own richer match — self-eviction teardown, MLS teardown on delete):

**CRITICAL**: Specific payload variants are explicitly listed to emit `NetworkEvent::ServerUpdated` (not the `_ =>` wildcard which emits `SyncCompleted`). The `ServerUpdated` Dart handler invalidates `myPermissionsProvider`, `myRoleProvider`, and `serverMembersProvider`. New CrdtPayload variants that affect permissions/channels/labels MUST be added to the explicit match arms, not left to fall into `_ =>`.

Event mapping:
- `ChannelAdded` -> `NetworkEvent::ChannelAdded`
- `ChannelRemoved` -> `NetworkEvent::ChannelRemoved`
- `MemberAdded` -> `NetworkEvent::MemberJoined`
- `MemberRemoved` -> `NetworkEvent::MemberLeft`
- `RoleChanged` -> `NetworkEvent::RoleChanged`
- `ServerSettingChanged`, `ServerRenamed`, `RolePermissionsChanged`, `MemberBanned`, `MemberUnbanned`, `ChannelVisibilityChanged`, `ChannelPostingChanged`, `ChannelPublicChanged`, all Label variants -> `NetworkEvent::ServerUpdated`
- Everything else (`_ =>`) -> `NetworkEvent::SyncCompleted { ops_applied: 1 }`

## handle_envelope_server_delete()

`sync_handler.rs:handle_envelope_server_delete()` — **Legacy** receiver for `MessageEnvelope::ServerDelete` via MLS (a pre-9D peer may still send it; new senders route deletion through the `ServerDeleted` CRDT op). Converted to a TOMBSTONE (Step 9D), not a hard-delete.

Permission: Sender must be Owner. Checked via `state.get_role(sender_peer_id) == MemberRole::Owner`.

If sender is not owner: logs `[HOLLOW-SECURITY] REJECTED MLS ServerDelete` and returns.

Flow on valid owner deletion (if not already deleted):
1. Synthesize + apply a local `CrdtPayload::ServerDeleted { deleted_at }` op (sets `deleted`, drains members, keeps shell)
2. Persist: `insert_op` + `save_state` (keep the shell to relay the tombstone onward)
3. Remove our local MLS group + persist
4. Emit `NetworkEvent::ServerDeleted`

The plaintext `HavenMessage::ServerDeleteBroadcast` receiver (in `swarm.rs`) does the same tombstone conversion.

## handle_envelope_member_kick()

`sync_handler.rs:handle_envelope_member_kick()` — Processes incoming `MessageEnvelope::MemberKick` via MLS. This is the **receiver side** — the local node is being kicked.

Permission validation: Sender must have `KICK_MEMBERS` permission AND must outrank the local peer.

```rust
let can_kick = if let Some(state) = server_states.get(&sid) {
    let sender_role = state.get_role(sender_peer_id);
    let our_role = state.get_role(local_peer);
    (sender_perms & Permission::KICK_MEMBERS) != 0 && sender_role.outranks(&our_role)
} else { false };
```

If rejected: logs `[HOLLOW-SECURITY] REJECTED MLS MemberKick` and returns.

On valid kick:
1. Remove from `server_states`
2. Delete from SQLCipher
3. Remove MLS group + persist
4. Emit `NetworkEvent::ServerDeleted` — same event as leaving/deletion (server disappears from UI)

## CRDT catch-up (op sync)

The MLS `SyncReq`/`SyncResp` handlers are gone. CRDT catch-up is the salted range digest (`node/op_sync.rs`, `crdt/digest.rs`; wiki `rust_crdt` § Range Digest Sync), asked over Olm with `SyncRequest`. Since 0.14 (550d6b01) the per-device form detection (the `dg` mark, vector re-asks, old-build test mode) and the mesh hand-on of an older author's op are deleted. The state vector, which loses ops (HOL-SEC-175), is read only where `op_sync::reads_vector(server_id)` holds (a legacy, non-self-certifying id) by replicas still on the legacy anchor; a vector ask for a 40-hex id is answered with nothing, and on a legacy server the vector serves the op log only to members. A stranger's sync ask gets silence; roster asks (`op_sync::roster_ask`, `want_rosters`) carry no digest or vector and are paced per asker and in all.

## handle_envelope_channel_sync_batch()

`sync_handler.rs:handle_envelope_channel_sync_batch()` — Processes incoming `MessageEnvelope::ChannelSyncBatch` via MLS. Inserts received messages into local DB.

The entire batch is wrapped in a SQLite transaction (`begin_transaction()`/`commit_transaction()`) for 10-50x faster ingest vs individual autocommits. Signature verification (`verify_sync_item_sig`, skips edited items) uses `verify_message_signature_cached()` with a `HashMap<String, Vec<u8>>` pk cache to avoid redundant PeerId derivation across messages from the same sender.

The per-item work is split into helpers: `upsert_synced_channel_message()` (insert / edit / `repair_wedged_sender`) and `apply_sync_item_extras()` (hidden flag, file metadata, reactions). Both are deliberately **synchronous and RETURN the `NetworkEvent`s to emit** — an async helper taking `&MessageStore` would hold the reference across an await and un-Send the event-loop future (rusqlite `Connection` is `!Sync`; see memory `rusqlite Connection is !Sync`).

Flow per message in batch:
1. Insert via `store.insert_channel_message()` — returns 1 if new (deduplication by message_id). `is_mine = resolver::same_identity(&msg.s, local_peer)` (multi-device: any of our own devices is ours).
1b. **Multi-device self-heal (existing row).** If the message already exists, is not an edit, and carries a signature: when that signature VERIFIES (`check_backfill_signature` over the canonical `hollow-msg2:ch:{sid}:{cid}:{s}:{ts}:...` payload (v3 `hollow-msg3` when the item carries `album`) — it binds the PeerId to the pubkey, so the synced copy is provably from `msg.s`; since 0.8.5 only a `Valid` verdict reaches this point at all) AND the locally stored sender (`store.get_channel_message_sender(mid)`) differs from `msg.s`, repair the row via `store.repair_channel_message_sender(mid, &msg.s, is_mine, sig, pk)`. This converges a row that was stored under a sender DEVICE id before the device→master resolve fix (the "12D3KooW… + unverified signature" bubble): `insert_channel_message` is `INSERT OR IGNORE` and the `already_exists` skip means the correct copy could never overwrite the corrupt one, so this UPDATE is the only path. No event is emitted (the corrected sender renders on the next `loadHistory`; faking a `ChannelMessageEdited` would wrongly mark it edited and not move the in-memory senderId). Safe — repair only ever replaces an attribution with a cryptographically verified one. The plaintext `ChannelSyncBatch` handler in `swarm.rs` does the same, reusing its existing `verify_message_signature_cached` result.
2. If `hidden_at` is set: apply via `message_ops::apply_verified_channel_deletion()` — REJECT-ABSENT (0.8.4): honored only when the item's `hidden_sig`/`hidden_pk` verify as the row author's `"ch-delete"` proof; a verified apply goes through `store.set_channel_message_hidden_verified()` (also stores the proof for onward serving)
3. If `file_meta` is present: insert via `store.insert_file_metadata()`, emit `NetworkEvent::FileHeaderReceived`
4. If message has reactions: insert each via `store.add_reaction()`

Pagination: If `has_more == Some(true)`, the caller read `ChannelPageEnd::of(&messages)` before filtering, and the follow-up is `channel_next_page_request(&store, sid, cid, end)` carried over Olm: every sender we hold rows of and every sender in the page, from the page's last timestamp. Never our own per-sender watermarks (a live post moves them past unserved rows; their lookback keeps a busy page in place). A page sharing one timestamp sends no follow-up.

Completion: When `has_more != Some(true)`, emit `NetworkEvent::MessageSyncCompleted { server_id, new_message_count }`

## Permission Bitmask Reference

Permissions used in this module (from `crate::crdt::operations::Permission`):
- `MANAGE_CHANNELS` — create/remove/rename channels, set visibility/posting, pin/unpin, update layout
- `MANAGE_SERVER` — rename/delete server, change settings
- `MANAGE_ROLES` — change role permissions, manage labels (create/delete/update/assign others)
- `KICK_MEMBERS` — kick, ban, unban members

Tier-gated operations (require outranking the target):
- `handle_change_role()` — `state.can_change_role()`
- `handle_kick_member()` — `state.can_kick()`
- `handle_ban_member()` — `state.can_ban()`
- `handle_change_role_permissions()` — `actor_role.outranks(&target_role)`
- `handle_envelope_crdt_op()` — validates all of the above on the receiver side

## NetworkEvent Emission Summary

| Event | Emitting handlers |
|---|---|
| `ServerCreated` | `handle_create_server` |
| `ServerUpdated` | `handle_rename_server`, `handle_update_server_setting`, `handle_unban_member`, `handle_label_op`, `handle_set_channel_visibility`, `handle_set_channel_posting`, `handle_change_role_permissions`, `handle_set_storage_pledge`, `handle_update_channel_layout`, `handle_envelope_crdt_op` (for settings/rename/permissions/ban/label variants, and `ChannelPublicChanged`) |
| `ServerDeleted` | `handle_delete_server`, `handle_leave_server`, `handle_envelope_server_delete`, `handle_envelope_member_kick` |
| `ChannelAdded` | `handle_create_channel`, `handle_envelope_crdt_op` |
| `ChannelRemoved` | `handle_remove_channel`, `handle_envelope_crdt_op` |
| `ChannelRenamed` | `handle_rename_channel` |
| `MemberJoined` | `handle_set_nickname`, `handle_set_twitch_username`, `handle_envelope_crdt_op` (MemberAdded) |
| `MemberLeft` | `handle_kick_member`, `handle_ban_member`, `handle_envelope_crdt_op` (MemberRemoved) |
| `RoleChanged` | `handle_change_role`, `handle_envelope_crdt_op` |
| `ServerJoinParked` | `handle_check_pending_join_timeout` (no `ServerJoinFailed` emitter exists anywhere any more) |
| `PendingJoinUpdated` | `handle_discard_pending_join` (`discarded`), `handle_join_refused` (`discarded` on an interactive reason, else `rejected`); `admitted`/`ready` are emitted from `swarm.rs` (join completion and the `MlsWelcome` arm respectively), not this module |
| `SyncCompleted` | `handle_envelope_crdt_op` (wildcard `_ =>`), `handle_envelope_sync_resp` |
| `MessageSyncStarted` | swarm.rs channel catch-up ask |
| `MessageSyncCompleted` | `handle_envelope_channel_sync_batch` |
| `MessageSyncFailed` | swarm.rs channel catch-up send failure |
| `MessagePinned` | `handle_pin_message` |
| `MessageUnpinned` | `handle_unpin_message` |
| `MlsEpochChanged` | `handle_kick_member`, `handle_ban_member` |
| `FileHeaderReceived` | `handle_envelope_channel_sync_batch` |
| `Error` | Multiple handlers (permission denied cases) |

## Broadcast Strategy

Both routes live in two shared helpers — never hand-roll a broadcast:

**`broadcast_op_mls_first()`** (default, `OpBroadcast::MlsFirst`): MLS `MessageEnvelope::CrdtOp` via `send_mls_broadcast()` when the group exists, then ALWAYS ALSO the plaintext `HavenMessage::CrdtOpBroadcast` twin via `broadcast_crdt_op_to_members()`. The plaintext copy is unconditional — NOT an on-error fallback — because a receiver at a skewed MLS epoch silently drops the ciphertext with no recovery (common after mobile micro-disconnects); it's idempotent (op_log dedups, receivers re-validate via `op_allowed`). `broadcast_crdt_op_to_members` floods the gossip mesh AND always carries the twin to every member device plus our own online siblings (0.13: no receiver forwards an op over the relay, so the author's fan is the only live delivery; catch-up sync covers the rest).

**`broadcast_op_plaintext_with_fan()`** (`OpBroadcast::PlaintextWithFan`): plaintext member broadcast + `fan_to_own_siblings` for ops with no MLS path — `handle_change_role`, nickname, twitch, layout, pin/unpin, storage pledge.

`handle_create_server()` — no broadcast (single member at creation; siblings get `SiblingServerAnnounce`).
