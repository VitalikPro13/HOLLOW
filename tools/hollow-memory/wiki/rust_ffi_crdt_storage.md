# FFI CRDT and Storage API

Two FFI modules expose Rust CRDT operations and local database access to Dart via flutter_rust_bridge. `api/crdt.rs` handles server/channel/member CRDT mutations and queries. `api/storage.rs` handles message persistence, profiles, settings, file metadata, reactions, unread counts, verified peers, and backup/restore.

## Architecture: Command Dispatch vs Direct DB Read

Every function in these modules follows one of two patterns:

**Command dispatch (mutating operations):** Acquires the global node lock via `get_node()`, sends a `NodeCommand` variant through `state.cmd_tx` (tokio mpsc channel), and returns immediately. The swarm event loop processes the command asynchronously. These functions return `"pending"` or `Ok(())` -- the actual result arrives via `NetworkEvent` stream to Dart.

**Direct DB read (query operations):** Opens `~/.hollow/messages.db` directly using `MessageStore::open()` with the identity-derived passphrase. Deserializes `ServerState` JSON from the `server_states` table. No node lock needed. Every DB-read function in `api/crdt.rs` independently derives the DB passphrase from `identity::load_or_create_identity()` -> protobuf encoding -> first 32 bytes hex-encoded. In `api/storage.rs`, reads go through the global `STORE` singleton instead.

**`MessageStore::open()` is the universal open path (~139 call sites) and is cheap + concurrency-safe.** It sets the SQLCipher key, the journal mode (WAL everywhere except iOS=TRUNCATE — load-bearing for the App Group NSE, `0xdead10cc`), perf PRAGMAs, and creates tables. It does NOT run `VACUUM`/`auto_vacuum` migration — that one-time legacy conversion (`auto_vacuum=0` → INCREMENTAL, a full exclusive-lock file rewrite) lives in `MessageStore::migrate_auto_vacuum_once`, called ONCE in `api::network::start_node`'s single-connection window (before the first open + the long-lived `CrdtStore`/`CryptoStore` actor connections). Running the VACUUM/page-1 probe inside `open()` raced the SQLCipher codec across the concurrent connections and logged harmless-but-noisy `hmac check failed for pgno=1`. The harness mirrors the migration call in `spawn_node_with_friends` for parity. Likewise the swarm startup shard-integrity check (a separate `ContentStore` connection) is gated on `!server_states.is_empty()` — a serverless node has no shards to verify, so it skips that extra concurrent open. (A small residual hmac log remains from a concurrent-write interaction on the actor connections; harmless, all data correct.)

## FFI Struct Definitions (crdt.rs)

### ServerFfi
Fields: `server_id: String`, `name: String`, `member_count: u32`, `channel_count: u32`, `is_nsfw: bool`, `held_out: bool`, `restoring: bool`. Returned by `get_joined_servers()`. `held_out` = our own fold no longer counts us there (R-CR-19, see below); `restoring` = a recovery hold keeps our seat while our fold does not count us on our own, and no owner notice has told us yet (HOL-SEC-286, R-CR-35); at most one of the two is set. Dart reads them, never re-derives them.

### PendingJoinFfi (pending joins rung 1, 2026-08-29)
A join that has not completed yet, for the pending tile. Fields: `server_id: String`, `requested_at: i64`, `state: String` (`"pending"`, waiting for a member to come back, or `"rejected"`, a member answered no, `reason` says which gate), `reason: String`, `last_deposited_at: i64` (when the request was last written into the server room's join ring; `0` while the join is still live). Returned by `list_pending_joins()`.

### ChannelFfi
Fields: `channel_id: String`, `name: String`, `category: Option<String>`, `channel_type: String` ("text" or "voice"), `visibility: String` ("everyone"/"moderator"/"admin"), `posting: String` ("everyone"/"moderator"/"admin"), `slow_mode: u32`, `media_only: bool`, and (issue #32) `visibility_labels: Vec<String>`, `posting_labels: Vec<String>`, **`me_can_see: bool`, `me_can_post: bool`** — computed in `get_server_channels()` via `can_see_channel_at`/`can_post_in_channel_at` with the local master + now_ms (fails closed with no identity; mute NOT folded in). Dart consumes these instead of re-implementing the ladder. Returned by `get_server_channels()`.

### MemberFfi
Fields: `peer_id: String`, `display_name: String`, `role: String`, `nickname: String`, `twitch_username: String`, `labels: Vec<LabelFfi>`. Returned by `get_server_members()`. Role comes from `state.get_role()`, nickname from `state.get_nickname()`, twitch from `state.get_twitch_username()`, labels from `state.get_member_labels()`.

### LabelFfi
Fields: `label_id: String`, `name: String`, `color: String`, `access: bool` (issue #32 — access labels gate channels, staff-assigned only). Used in `MemberFfi.labels` and returned by `get_server_labels()`.

### ChannelGrantFfi
Fields: `peer_id: String`, `expires_at_ms: i64`, `permanent: bool` (issue #32; mirrors MutedMemberFfi). Returned by `get_channel_grants()` (active grants only — expired rows filtered).

### StorageStatsFfi
Fields: `total_pledged_bytes: u64`, `total_used_bytes: u64`, `my_pledge_bytes: u64`, `my_used_bytes: u64`, `member_count: u32`, `min_pledge_mb: u64`. Returned by `get_storage_stats()`.

### VaultFileStatusFfi
Fields: `content_id: String`, `file_name: String`, `original_size: u64`, `k: u16`, `m: u16`, `local_shard_count: u16`, `is_reconstructable: bool`, `channel_id: String`, `created_at: i64`. Returned by `get_vault_file_statuses()`. `is_reconstructable` is true when `local_shard_count >= k`.

## Server CRUD (crdt.rs) -- Command Dispatch

### crdt.rs:create_server()
Signature: `fn create_server(name: String) -> Result<String, String>`. Sends `NodeCommand::CreateServer { name }`. Returns `"pending"` -- the actual server_id arrives via NetworkEvent. The swarm handler generates the server_id, creates the initial ServerState CRDT, joins the WSS relay room, and broadcasts to peers.

### crdt.rs:rename_server()
Signature: `fn rename_server(server_id: String, new_name: String) -> Result<(), String>`. Sends `NodeCommand::RenameServer { server_id, new_name }`. The handler applies a CRDT rename op and broadcasts to peers.

### crdt.rs:delete_server()
Signature: `fn delete_server(server_id: String) -> Result<(), String>`. Sends `NodeCommand::DeleteServer { server_id }`. Removes from local DB and memory. Owner-only operation.

### crdt.rs:join_server()
Signature: `fn join_server(server_id: String, twitch_proof_json: Option<String>) -> Result<(), String>`. Sends `NodeCommand::JoinServer { server_id, twitch_proof_json }`. Connects to the server's signaling room and requests membership from existing members. The optional `twitch_proof_json` carries Twitch OAuth proof for servers requiring Twitch verification.

### crdt.rs:leave_server()
Signature: `fn leave_server(server_id: String) -> Result<(), String>`. Sends `NodeCommand::LeaveServer { server_id }`. The local user is removed from the server. Owner cannot leave, only delete (the owner is fixed; there is no transfer).

### Pending server joins (rung 1, 2026-08-29)

A join whose members are ALL offline no longer fails after 15s -- it PARKS: `join_server()` still sends `NodeCommand::JoinServer`, but a live window with no answer persists the request and deposits it into the server room's `~join` ring instead of emitting a failure. These three FFIs are the Dart-side surface for the resulting tile.

- **`crdt.rs:list_pending_joins()`** -- Signature: `fn list_pending_joins() -> Result<Vec<PendingJoinFfi>, String>`. **Direct DB read** (like `get_joined_servers()`): opens the store, calls `store.load_pending_joins()`, maps each `PendingJoinRow` to `PendingJoinFfi`. These rows are written by the node's `CrdtStore` actor and only ever read here.
- **`crdt.rs:discard_pending_join()`** -- Signature: `fn discard_pending_join(server_id: String) -> Result<(), String>`. **Command dispatch.** Sends `NodeCommand::DiscardPendingJoin { server_id }`. Drops the row, forgets the in-memory entry, leaves the server room -- a late admission can never complete a join the user walked away from. A state the join folded that does not count us (`sync_handler::discard_drops_state`: a batch that arrived while pending, a skeleton, a refused admission of ours outside a recovery) goes too, with its MLS groups and every stored row (`delete_server`); before, it outlived the join and came back after a restart. A server listed held out stays for its own Leave. Harness `a16g_a_given_up_join_whose_batch_folded_leaves_no_server`.
- **`crdt.rs:retry_pending_join()`** -- Signature: `fn retry_pending_join(server_id: String) -> Result<(), String>`. **Command dispatch.** Sends `NodeCommand::RequestPendingJoinAgain { server_id }`. "Request again" on a rejected tile: reuses the row's stored NSFW consent + Twitch proof under a FRESH nonce, same code path as the original request.

Events: `ServerJoinParked { server_id }` (the live window elapsed, now parked) and `PendingJoinUpdated { server_id, state, reason }` (`state` = `rejected` / `admitted` / `ready` / `discarded`), see `rust_types.md`.

### crdt.rs:reset_server_invite_link() (0.14, 2f06e8ed; honest result HOL-SEC-235, Nov 27)
Signature: `fn reset_server_invite_link(server_id: String) -> Result<InviteResetFfi, String>`. Owner only (Server settings > Access, with a confirm; one tap while links are paused). Writes a new `JoinKeySet`: every invite link made before stops working, asks made with one are refused (`invite_reset`), people already in stay; the join lock moves at once. See `rust_crdt` § Join key and lock. Waits for the node's answer (`NodeCommand::ResetInviteLink { reply }`, 10 s): `Ok(starts_at_ms: None)` = the key stands and the pause (if any) lifted; `Ok(starts_at_ms: Some(T))` = HELD: the owner's cut (`owner_cut_ms`, a recovery may be dated up to 10 min ahead) is not yet behind our clock, so a key set now would wait for ever (`join_key_waits`); `sync_handler::handle_reset_invite_link` never mints it (`ServerState::invite_reset_due_ms`), keeps the reset in RAM (`PendingInviteResets`, one per server, a restart drops it) and the 2 s `invite_reset_timer` sets it once our clock passes T (emitting `ServerUpdated`). Never stamped past our wall (the drift bound peers hold our ops to). `Err` = nothing changed: not the owner, a cut further ahead than any recovery may be dated (our clock is wrong), the op refused, the pause still standing after the key, or no answer. Tests: `sync_handler` `an_invite_reset_under_a_cut_dated_ahead_sets_its_key_once_our_clock_passes`, `crdt::hold` `an_invite_reset_waits_for_our_clock_to_pass_a_cut_dated_ahead`.

### crdt.rs:invite_link() (HOL-SEC-235 notice, Nov 27; one read since the t7 review)
Signature: `fn invite_link(server_id: String) -> Option<InviteLinkFfi>` (async in Dart), `InviteLinkFfi { ours, paused, key }`. ONE read of the node's LIVE state via `NodeCommand::InviteLink` (`api::crdt::invite_link_read`; the stored JSON lacks the authority view, base and hold, and lags a commit): `ours` = we are `anchor_owner()`; `paused` = `ServerState::join_key_admits_nobody()` (= no key in force, which `link_refusal` refuses every ask against, OR `join_key_waits()` OR `join_key_dropped(&authority)`); `key` = `join_public_text()` from that SAME state, `None` while paused, so no link is built from a key the read did not judge (t7 review F2: the stored key could lag the live pause after a slow commit). `None` = unknown: a server the node does not hold, node down, no answer in 3 s; `inviteLinkProvider` then keeps its last answer, so unknown never reads as "lifted" or "usable". `invite_paused_for(state, me)` = `ours && paused` (the owner's notice, and what `handle_reset_invite_link` must see lifted before it says done). `server_invite_key` (stored) stays for `serverInviteLinkFor`'s other callers (a pending join). Never a second copy of the rule: the gate's clauses and the read live in `crdt/hold.rs`. Tests: `crdt::hold` `the_paused_invite_notice_shows_only_the_owner_a_key_that_waits`, `the_paused_invite_notice_names_a_key_a_cut_off_device_set`, `a_member_replica_reads_the_paused_invite_links_until_the_owner_resets`, `a_member_replica_reads_a_key_a_cut_off_owner_device_set_as_paused`, `no_key_in_force_reads_as_paused_and_a_key_that_admits_is_handed_with_it`; harness `a_key_in_force_at_the_trigger_admits_nobody_during_the_hold` (F ours+paused, J not ours+paused with no key, N `None`, both hand the live key after the settling), `pr_f5_a_keyed_reentry_still_ends_with_a_key_the_cut_off_device_never_held` (F with no key reads paused, then the settling's key).

### Device proof screens (`api/device_proof.rs`, 0.14 track C, dcce6b29)
- `server_recovery(server_id) -> ServerRecovery`: the strip under a server chat's header (owner restoring, member removed meanwhile, owner with lost-device reviews). Refresh on `ServerUpdated` and app resume.
- `refold_reviews(server_id) -> RefoldReviews` / `answer_refold_review(...)`: the owner's Lost devices page (REVIEW items of `crdt/refold.rs`); an answer is final.
- `restore_choices() -> Restores` (poll every 2 s while open) / `choose_restore(server_id, cp: Option<String>)`: the restore chooser after a phrase recovery; `None` = "I don't know".

### Age gate (`api/age_gate.rs`, 0.14, bef48c7d + 5965e6b9)
`age_gate_status()`, `age_hidden_servers()` (every joined server this device hides; empty on a computer or an open gate), `server_age_hidden(server_id) -> Option<bool>` (push-isolate safe, opens the store itself; `None` while locked), `mark_age_gate_asked()`, `set_age_gate_for_phones(allow)` (a computer only; rides carried `AgeGateSync` to every own device), `set_age_gate_on_this_phone(allow)` (sideloaded Android only), `set_age_gate_store_install(bool)` (an Android build says at start whether a store installed it). Wiki `security_write_gates` §68, §71.

NSFW channels (#137, 0.15.3, §111): `AgeGateFfi.show_nsfw_channels` (this device's switch, never on while `allowed_here` is false), `set_show_nsfw_channels(on)` (refused where 18+ is not allowed; Dart re-reads by itself, no event), `nsfw_hidden_channels(server_id: Option<String>) -> Vec<String>` (`server:channel` keys, channels without access included: for silence, never for a count), `crdt.rs:set_channel_nsfw(server_id, channel_id, nsfw)`. `ChannelFfi.nsfw` = marked; `nsfw_hidden` = hidden here and accessible; `me_can_see` / `me_can_post` are false for a hidden channel, so what lists every channel to a manager asks `me_can_see || nsfw_hidden`. `voice_channel_join` errs for a hidden channel. `RefoldItemKind::ChannelNsfw` = a lost device's mark waiting for review.

## Channel CRUD (crdt.rs)

### crdt.rs:create_channel()
Signature: `fn create_channel(server_id: String, name: String, category: Option<String>, channel_type: String) -> Result<String, String>`. MINTS the id with `node::new_channel_id(&server_id)`, sends `NodeCommand::CreateChannel { server_id, channel_id, name, category, channel_type }`, and **returns that channel_id**. `channel_type` is "text" or "voice".

The id is minted here, not in the handler, because the UI needs it synchronously: "create a channel in this category" writes the new channel into the layout before any event comes back. This used to return the literal string `"pending"`, which issue #61 duly wrote into the layout as a channel id that nothing would ever match. Creation is still asynchronous and a permission failure still drops the command, so a caller storing this id must tolerate one that never materialises (layout normalisation does).

### crdt.rs:remove_channel()
Signature: `fn remove_channel(server_id: String, channel_id: String) -> Result<(), String>`. Sends `NodeCommand::RemoveChannel { server_id, channel_id }`.

### crdt.rs:rename_channel()
Signature: `fn rename_channel(server_id: String, channel_id: String, new_name: String) -> Result<(), String>`. Sends `NodeCommand::RenameChannel { server_id, channel_id, new_name }`.

### crdt.rs:set_channel_visibility()
Signature: `fn set_channel_visibility(server_id: String, channel_id: String, visibility: String) -> Result<(), String>`. Sends `NodeCommand::SetChannelVisibility`. Visibility values: "everyone", "moderator", "admin". UI-filtered only -- all members still receive messages via the server-wide MLS group.

### crdt.rs:set_channel_posting()
Signature: `fn set_channel_posting(server_id: String, channel_id: String, posting: String) -> Result<(), String>`. Sends `NodeCommand::SetChannelPosting`. Posting values: "everyone", "moderator", "admin". Same UI-only enforcement caveat as visibility.

### crdt.rs:set_channel_public() (removed in 0.14.4)
Gone with public channels, along with `request_public_channels`, `request_public_channel_sync`, `request_public_file` and `leave_guest_room`; every channel uses the MLS/Olm path.

### crdt.rs:update_channel_layout()
Signature: `fn update_channel_layout(server_id: String, layout_json: String) -> Result<(), String>`. Sends `NodeCommand::UpdateChannelLayout { server_id, layout_json }`. `layout_json` is a JSON array of `ChannelLayoutItem` objects that defines channel ordering and category grouping.

### crdt.rs:get_channel_layout()
**Direct DB read.** Signature: `fn get_channel_layout(server_id: String) -> Result<String, String>`. Opens DB, loads ServerState, serializes `state.channel_layout` to JSON string. Returns the JSON array of `ChannelLayoutItem`.

### crdt.rs:pin_message()
Signature: `fn pin_message(server_id: String, channel_id: String, message_id: String) -> Result<(), String>`. Sends `NodeCommand::PinMessage`. Requires MANAGE_CHANNELS permission.

### crdt.rs:unpin_message()
Signature: `fn unpin_message(server_id: String, channel_id: String, message_id: String) -> Result<(), String>`. Sends `NodeCommand::UnpinMessage`. Requires MANAGE_CHANNELS permission.

### crdt.rs:get_pinned_messages()
**Direct DB read.** Signature: `fn get_pinned_messages(server_id: String, channel_id: String) -> Result<Vec<String>, String>`. Opens DB, loads ServerState, calls `state.get_pinned_messages(&channel_id)`. Returns list of message IDs.

## Server Queries (crdt.rs) -- Direct DB Read

All query functions follow the same pattern: derive passphrase from identity, open `MessageStore`, load server state JSON, deserialize `ServerState`, extract data.

### crdt.rs:get_joined_servers()
Signature: `fn get_joined_servers() -> Result<Vec<ServerFfi>, String>`. Calls `store.load_all_servers()` which returns `(server_id, state_json)` pairs. Deserializes each into `ServerState`, maps to `ServerFfi` with name, member_count, channel_count. Silently skips servers that fail to deserialize (handles old data gracefully).

Which servers list, and which are `held_out` or `restoring`, is ONE rule, `sync_handler::own_listing(sid, state, our master, joining, marks)` (`marks` = `settled_out::Desk::marks` live, `settled_out::stored_marks` with the node down): deleted = hidden; a kept leave (`leave_pending`) = hidden; an owner's `SettledOut` notice bound to this open hold = HELD OUT; no members yet (mid-bootstrap) or counted = member; otherwise a pending join of ours, a meeting (`conf:`) or a Legacy server = hidden (as before); a removal of us a recovery may undo (the R33-11 shell) = member (its own shell banner speaks); a refused admission of ours the silent re-ask (M2, `may_reask_admission`) is about to ask again for = hidden, as before; HELD OUT only where we HELD a membership the fold no longer counts (`held_membership`: the recovery's `pre` state lists us, a rebuild refused our own admission, or our record's last event admits us): listed under its name, opening to "You may no longer be a member" with Leave (nothing sent, `leaves_without_op`); anything else (a declined join's batch, which never admitted us) = hidden. Before those last rules, a server in recovery whose hold keeps our seat is RESTORING (no notice yet). `get_server_channels` sets `me_can_post` false where a notice applies. The verdict comes from the event loop's live state and pending joins (`NodeCommand::GetOwnServerListings`, asked BEFORE the store lock; the send AND the answer share one 3 s bound); while the loop answers, a stored row it no longer holds is hidden (a leave, kick or delete whose `delete_server` has not committed yet). A server judged with the node down (startup, `loadFromDb` runs before the node) is judged from its stored rows (`floor_pending` for the recovery, `pending_server_joins` rows). A locked identity judges nothing (all listed, none held out). Dart coalesces `onServerUpdated`: a burst shares one `get_joined_servers` read, an update during a read gets the next one. Tests `the_stored_list_marks_only_a_settled_drop_held_out`, `only_a_member_the_settling_dropped_is_listed_held_out`, `a_state_that_never_admitted_us_is_never_listed_held_out`, harness `a16g_a_member_a_settling_dropped_lists_its_server_held_out`, `a16g_a_member_the_settling_keeps_is_never_listed_held_out_during_the_hold`, `a16g_a_member_past_the_floor_the_in_app_settling_keeps_is_never_listed_held_out`.

### crdt.rs:get_server_channels()
Signature: `fn get_server_channels(server_id: String) -> Result<Vec<ChannelFfi>, String>`. Loads single server state, calls `state.channels_list()`, maps each to `ChannelFfi`. Converts `ChannelType::Voice` to "voice", everything else to "text". Maps `ChannelVisibility` and `ChannelPosting` enums to lowercase strings.

### crdt.rs:get_server_members()
Signature: `fn get_server_members(server_id: String) -> Result<Vec<MemberFfi>, String>`. Calls `state.members_list()`, enriches each member with `state.get_role()`, `state.get_nickname()`, `state.get_twitch_username()`, and `state.get_member_labels()`. Labels are mapped to `LabelFfi` structs.

### crdt.rs:get_server_setting()
Signature: `fn get_server_setting(server_id: String, key: String) -> Result<String, String>`. Reads from `state.settings` HashMap. Each setting is a CRDT register -- calls `.read().clone()` to get the current value. Returns empty string if key not set.

### crdt.rs:get_server_labels()
Signature: `fn get_server_labels(server_id: String) -> Result<Vec<LabelFfi>, String>`. Calls `state.labels_list()`, maps to `LabelFfi` structs.

### crdt.rs:get_banned_members()
Signature: `fn get_banned_members(server_id: String) -> Result<Vec<String>, String>`. Calls `state.banned_list()`. Returns peer_id strings of banned members.

## Roles and Permissions (crdt.rs)

### crdt.rs:get_my_role()
**Direct DB read.** Signature: `fn get_my_role(server_id: String) -> Result<String, String>`. Gets local user's peer_id from identity, calls `state.get_role(&peer_id)`. Returns "owner", "admin", "moderator", or "member".

### crdt.rs:get_my_permissions()
**Direct DB read.** Signature: `fn get_my_permissions(server_id: String) -> Result<u32, String>`. Gets local user's peer_id, calls `state.get_permissions(&peer_id)`. Returns bitmask. The bitmask is defined in `crdt::server_state` (SEND_MESSAGES=1, MANAGE_CHANNELS=2, MANAGE_ROLES=4, KICK_MEMBERS=8, BAN_MEMBERS=16, MANAGE_SERVER=32).

### crdt.rs:change_member_role()
**Command dispatch.** Signature: `fn change_member_role(server_id: String, peer_id: String, new_role: String) -> Result<(), String>`. Sends `NodeCommand::ChangeRole { server_id, peer_id, new_role }`. Requires MANAGE_ROLES permission. Enforced tier-gating: can only change roles below your own rank.

### crdt.rs:change_role_permissions()
**Command dispatch.** Signature: `fn change_role_permissions(server_id: String, role: String, permissions: u32) -> Result<(), String>`. Sends `NodeCommand::ChangeRolePermissions { server_id, role, permissions }`. Owner-only operation.

### crdt.rs:get_role_permissions()
**Direct DB read.** Signature: `fn get_role_permissions(server_id: String, role: String) -> Result<u32, String>`. Calls `state.get_role_permissions(&role)`. Returns custom permissions if set, otherwise default for that role.

## Member Management (crdt.rs) -- Command Dispatch

### crdt.rs:kick_member()
Signature: `fn kick_member(server_id: String, peer_id: String) -> Result<(), String>`. Sends `NodeCommand::KickMember`. Requires KICK_MEMBERS permission and must outrank the target.

### crdt.rs:ban_member()
Signature: `fn ban_member(server_id: String, peer_id: String) -> Result<(), String>`. Sends `NodeCommand::BanMember`. Prevents rejoin. Requires BAN_MEMBERS permission.

### crdt.rs:unban_member()
Signature: `fn unban_member(server_id: String, peer_id: String) -> Result<(), String>`. Sends `NodeCommand::UnbanMember`. Allows the member to rejoin.

### crdt.rs:set_nickname()
Signature: `fn set_nickname(server_id: String, peer_id: String, nickname: String) -> Result<(), String>`. Sends `NodeCommand::SetNickname`. Pass empty string to clear.

### crdt.rs:set_twitch_username()
Signature: `fn set_twitch_username(server_id: String, peer_id: String, twitch_username: String) -> Result<(), String>`. Sends `NodeCommand::SetTwitchUsername`.

## Labels (crdt.rs) -- Command Dispatch

All label mutations send NodeCommands. Labels are cosmetic (self-picked) or access (staff-given), and either kind can gate a channel (issues #32, #137; separate from power roles).

### crdt.rs:create_label()
Signature: `fn create_label(server_id: String, name: String, color: String, access: bool) -> Result<(), String>`. Sends `NodeCommand::CreateLabel`. The label_id is generated server-side.

### crdt.rs:delete_label()
Signature: `fn delete_label(server_id: String, label_id: String) -> Result<(), String>`. Sends `NodeCommand::DeleteLabel`.

### crdt.rs:update_label()
Signature: `fn update_label(server_id: String, label_id: String, name: String, color: String, access: bool) -> Result<(), String>`. Sends `NodeCommand::UpdateLabel` (wire op carries `access: Some(bool)`; `None` on the wire = preserve, for pre-#32 authors).

### crdt.rs:assign_label()
Signature: `fn assign_label(server_id: String, label_id: String, peer_id: String) -> Result<(), String>`. Sends `NodeCommand::AssignLabel`. Self-assign is refused Rust-side for access labels.

### crdt.rs:unassign_label()
Signature: `fn unassign_label(server_id: String, label_id: String, peer_id: String) -> Result<(), String>`. Sends `NodeCommand::UnassignLabel`.

## Channel Access Gates + Temporary Grants (crdt.rs, issue #32)

### crdt.rs:set_channel_visibility_labels() / set_channel_posting_labels()
Signatures: `fn set_channel_*_labels(server_id, channel_id, labels: Vec<String>) -> Result<(), String>`. Empty vec = clear the gate back to tier mode. Non-empty also stamps the legacy tier to Admin+ (handler-side, old-client fallback).

### crdt.rs:grant_channel_access()
Signature: `fn grant_channel_access(server_id, channel_id, peer_id, duration_secs: i64) -> Result<(), String>`. `<= 0` = until revoked (`u64::MAX`), else `now_ms + secs*1000` — exact mute_member math.

### crdt.rs:revoke_channel_access()
Signature: `fn revoke_channel_access(server_id, channel_id, peer_id) -> Result<(), String>`.

### crdt.rs:get_channel_grants()
**Direct DB read.** Signature: `fn get_channel_grants(server_id, channel_id) -> Result<Vec<ChannelGrantFfi>, String>`. Via `state.channel_grants_list(cid, now_ms)` — expired entries filtered.

## Server Settings and Avatar (crdt.rs)

### crdt.rs:update_server_setting()
**Command dispatch.** Signature: `fn update_server_setting(server_id: String, key: String, value: String) -> Result<(), String>`. Sends `NodeCommand::UpdateServerSetting { server_id, key, value }`. The key-value pair is stored in `ServerState.settings` as a CRDT register.

### crdt.rs:set_server_avatar()
**Command dispatch (wraps update_server_setting).** Signature: `fn set_server_avatar(server_id: String, raw_bytes: Vec<u8>) -> Result<(), String>`. Processes raw image bytes to 128x128 WebP via `image_convert::process_avatar_image()`, base64-encodes the result, then calls `update_server_setting(server_id, "server_avatar", b64)`. Avatar data is stored directly in the CRDT state as a base64 string.

### crdt.rs:clear_server_avatar()
**Command dispatch (wraps update_server_setting).** Calls `update_server_setting(server_id, "server_avatar", "")`.

### crdt.rs:get_server_avatar()
**Direct DB read (wraps get_server_setting).** Signature: `fn get_server_avatar(server_id: String) -> Result<Option<Vec<u8>>, String>`. Calls `get_server_setting(server_id, "server_avatar")`, base64-decodes if non-empty. Returns `None` if no avatar set, `Some(bytes)` with the 128x128 WebP data otherwise.

## Vault and Storage Stats (crdt.rs)

### crdt.rs:set_storage_pledge()
**Command dispatch.** Signature: `fn set_storage_pledge(server_id: String, pledge_bytes: u64) -> Result<(), String>`. Sends `NodeCommand::SetStoragePledge`. Sets the local user's storage contribution pledge for the server.

### crdt.rs:get_storage_stats()
**Direct DB read + vault read.** Signature: `fn get_storage_stats(server_id: String) -> Result<StorageStatsFfi, String>`. Complex aggregation from multiple sources:
1. CRDT state: `state.total_pledged_bytes()`, `state.get_storage_pledge(&peer_id)`, `state.members.len()`, `state.min_pledge_mb()`
2. Vault ContentStore: `content_store.total_manifest_size(&server_id)` for server total, `content_store.total_storage_used(&server_id)` for local shards
3. MessageStore: `store.total_file_storage_for_server(&server_id)` for P2P file sizes, `store.total_message_storage_for_server(&server_id)` for message text sizes
4. Calculation: `total_used_bytes` = manifest_total + msg_used (if vault has data), else file_used + msg_used. `my_used_bytes` = local_shards + file_used + msg_used. Does not double-count manifests and P2P files.

### crdt.rs:get_vault_file_statuses()
**Direct DB read.** Signature: `fn get_vault_file_statuses(server_id: String) -> Result<Vec<VaultFileStatusFfi>, String>`. Opens ContentStore, lists manifests for the server, filters out full-replication files (k=0, m=0), counts local shards per content_id. Sets `is_reconstructable = local_count >= k`. Used by the Archive tab's shard status indicator.

### crdt.rs:vault_upload_file()
**Command dispatch with preprocessing.** Signature: `fn vault_upload_file(server_id: String, channel_id: String, file_path: String, message_id: String) -> Result<String, String>`. Reads the file from disk, determines MIME type from extension via `vault::pipeline::mime_from_ext()`, encrypts with AES-256-GCM via `vault::pipeline::aes_encrypt()`, computes `content_id` from ciphertext hash via `vault::content_store::content_id()`, then sends `NodeCommand::VaultUploadFile` with all encrypted data. Returns the content_id immediately. The swarm handler performs erasure coding, shard distribution, and manifest broadcast.

### crdt.rs:vault_download_file()
**Hybrid: cache check + command dispatch.** Signature: `fn vault_download_file(server_id: String, content_id: String) -> Result<String, String>`. First checks the local vault cache via `vault::pipeline::check_cache(&content_id, &ext)` -- if cached, returns the disk path immediately. If not cached, sends `NodeCommand::VaultDownloadFile` to the swarm for reconstruction (potentially fetching missing shards from peers). Returns empty string, signaling Dart to watch for a `VaultDownloadComplete` event containing the disk path.

### crdt.rs:delete_vault_content()
**Command dispatch.** Signature: `fn delete_vault_content(server_id: String, content_id: String) -> Result<(), String>`. Sends `NodeCommand::DeleteVaultContent`. Admin-only, requires MANAGE_SERVER permission. Broadcasts `ShardDelete` to all connected members and removes local shards.

## Recovery Pool (crdt.rs) -- Command Dispatch

### crdt.rs:initiate_recovery_pool()
Signature: `fn initiate_recovery_pool(server_id: String) -> Result<String, String>`. Generates a random 16-char hex token (8 random bytes), constructs `hollow://recovery?server={server_id}&token={token}` invite link, sends `NodeCommand::InitiateRecoveryPool { server_id, token }`. Returns the invite link.

### crdt.rs:join_recovery_pool()
Signature: `fn join_recovery_pool(invite_link: String) -> Result<(), String>`. Parses the invite link to extract `server_id` and `token` by splitting on `server=` and `token=` delimiters. Sends `NodeCommand::JoinRecoveryPool { server_id, token }`.

### crdt.rs:stop_recovery_pool()
Signature: `fn stop_recovery_pool(server_id: String) -> Result<(), String>`. Sends `NodeCommand::StopRecoveryPool { server_id }`.

## Storage Module Architecture (storage.rs)

### Global Store Singleton
`static STORE: OnceLock<Mutex<Option<MessageStore>>>` -- initialized once via `open_message_store()`. All subsequent storage FFI functions access the store through `get_store()` which returns a reference to this global. Functions acquire the mutex, unwrap the `Option`, and delegate to `MessageStore` methods. This avoids re-opening the DB on every call (unlike `api/crdt.rs` query functions which open fresh connections each time).

### storage.rs:derive_db_key()
Internal helper. Loads identity, protobuf-encodes the keypair, hex-encodes the first 32 bytes. Same derivation used in `api/crdt.rs` query functions. Deterministic for the same identity.

### storage.rs:open_message_store()
Signature: `fn open_message_store() -> Result<(), String>`. Must be called after identity is loaded, typically once at app start. Creates `~/.hollow/` directory if needed. Opens `~/.hollow/messages.db` with SQLCipher encryption using the identity-derived passphrase. Stores the `MessageStore` in the global `STORE` singleton. No-ops if already open (returns `Ok(())`).

## FFI Struct Definitions (storage.rs)

### StoredMessage
DM message struct. Fields: `id: i64`, `peer_id: String`, `text: String`, `is_mine: bool`, `timestamp: i64`, `signature: Option<String>`, `public_key: Option<String>`, `message_id: Option<String>`, `edited_at: Option<i64>`, `hidden_at: Option<i64>`, `reply_to_mid: Option<String>`, `file_id: Option<String>`, `link_preview: Option<LinkPreviewRef>`, `album_id: Option<String>`. Returned by `load_messages()`, `load_all_dm_messages()`, `search_dm_messages()`.

### StoredChannelMessage
Server channel message struct. Fields: `id: i64`, `server_id: String`, `channel_id: String`, `sender_id: String`, `text: String`, `is_mine: bool`, `timestamp: i64`, `signature: Option<String>`, `public_key: Option<String>`, `message_id: Option<String>`, `edited_at: Option<i64>`, `hidden_at: Option<i64>`, `reply_to_mid: Option<String>`, `file_id: Option<String>`, `link_preview: Option<LinkPreviewRef>`, `album_id: Option<String>`. Returned by `load_channel_messages()`, `load_all_channel_messages()`, `search_channel_messages()`.

### StoredMessageEdit
Edit history entry. Fields: `message_id: String`, `old_text: String`, `new_text: String`, `edited_at: i64`, `signature: Option<String>`, `public_key: Option<String>`, `prev_signature: Option<String>`, `prev_public_key: Option<String>`, `prev_timestamp: Option<i64>`. Returned by `load_message_edits()`.

### UserProfile
Fields: `peer_id: String`, `display_name: String`, `status: String`, `about_me: String`, `updated_at: i64`, `avatar_bytes: Option<Vec<u8>>`, `banner_bytes: Option<Vec<u8>>`. Returned by `get_profile()`, `get_all_profiles()`.

### FriendFfi
Fields: `peer_id: String`, `status: String`, `direction: String`, `requested_at: i64`, `updated_at: i64`. Returned by `load_friends()`.

### StoredReaction
Fields: `message_id: String`, `emoji: String`, `peer_id: String`, `added_at: i64`. Returned by `load_reactions()`.

### StoredFileInfo
File metadata struct. Fields: `file_id: String`, `file_name: String`, `file_ext: String`, `mime_type: String`, `size_bytes: u64`, `chunk_count: u32`, `chunks_received: u32`, `is_image: bool`, `width: Option<u32>`, `height: Option<u32>`, `message_id: Option<String>`, `context_type: String`, `context_id: String`, `sender_id: String`, `is_mine: bool`, `created_at: i64`, `completed_at: Option<i64>`, `disk_path: Option<String>`, `expired_at: Option<i64>`, `video_thumb: Option<VideoThumbRef>`. The `video_thumb` field indicates this file is a thumbnail for a vault-stored video -- Dart renders a play button overlay. Conversion from internal `StoredFile` to FFI struct handled by `stored_file_to_ffi()` helper.

## DM Message Operations (storage.rs)

### storage.rs:save_message()
Signature: `fn save_message(peer_id, text, is_mine, timestamp, signature, public_key) -> Result<i64, String>`. Inserts a DM message. Delegates to `ms.insert()` with `None` for message_id, reply_to_mid, and file_id (those are set elsewhere). Returns the SQLite row id.

### storage.rs:load_messages()
Signature: `fn load_messages(peer_id: String, limit: i32) -> Result<Vec<StoredMessage>, String>`. Loads recent DM messages for a peer, ordered oldest-first, up to `limit`. Delegates to `ms.load_for_peer()`. Excludes soft-deleted messages (hidden_at set).

### storage.rs:load_all_dm_messages()
Signature: `fn load_all_dm_messages(peer_id: String) -> Result<Vec<StoredMessage>, String>`. Loads ALL DM messages including soft-deleted (hidden_at set). No limit. Ordered oldest-first. Used by the Archive "My Data" viewer for full data export.

### storage.rs:count_dm_messages()
Signature: `fn count_dm_messages(peer_id: String) -> Result<u32, String>`. Counts all DM messages for a peer including hidden/deleted. Delegates to `ms.count_dm_messages()`.

### storage.rs:search_dm_messages()
Signature: `fn search_dm_messages(peer_id: String, query: String, limit: i32) -> Result<Vec<StoredMessage>, String>`. Full-text search within DM messages for a specific peer. Delegates to `ms.search_dm_messages()`.

### storage.rs:get_dm_peer_ids()
Signature: `fn get_dm_peer_ids() -> Result<Vec<String>, String>`. Returns all distinct peer IDs that have DM messages in the local database. Used to populate the DM conversation list.

## Channel Message Operations (storage.rs)

### storage.rs:save_channel_message()
Signature: `fn save_channel_message(server_id, channel_id, sender_id, text, is_mine, timestamp, signature, public_key) -> Result<i64, String>`. Inserts a channel message. Delegates to `ms.insert_channel_message()` with `None` for message_id, reply_to_mid, and file_id. Returns row id cast to i64.

### storage.rs:load_channel_messages()
Signature: `fn load_channel_messages(server_id: String, channel_id: String, limit: i32) -> Result<Vec<StoredChannelMessage>, String>`. Loads recent channel messages, ordered oldest-first, up to `limit`. Delegates to `ms.load_channel_messages()`.

### storage.rs:load_all_channel_messages()
Signature: `fn load_all_channel_messages(server_id: String, channel_id: String) -> Result<Vec<StoredChannelMessage>, String>`. Loads ALL channel messages including soft-deleted. No limit. Ordered oldest-first. Used by the Archive "My Data" viewer.

### storage.rs:count_channel_messages_ffi()
Signature: `fn count_channel_messages_ffi(server_id: String, channel_id: String) -> Result<u32, String>`. Counts all channel messages including hidden/deleted. Note the `_ffi` suffix to avoid name collision with internal methods.

### storage.rs:search_channel_messages()
Signature: `fn search_channel_messages(server_id: String, channel_id: String, query: String, limit: i32) -> Result<Vec<StoredChannelMessage>, String>`. Full-text search within a specific channel. Delegates to `ms.search_channel_messages()`.

### storage.rs:clear_server_messages() (0.14, ef4f4ac2)
Signature: `fn clear_server_messages(server_id: Option<String>) -> Result<ClearedMessages, String>`. Clears one server's channel history (`Some`) or every server's (`None`) from THIS device and keeps it cleared (channel floors: sync and backfill never store it again). DMs stay, nothing is sent; other members keep their copies. A clear cut short finishes at the next start.

### storage.rs:channel_history_cleared() / channel_history_begins_later() (0.14, f0805308, e45c0bec)
Both `fn (server_id, channel_id) -> Result<bool, String>`: the empty state's copy ("Older messages were cleared from this device." / "Older messages aren't on this device yet.") instead of claiming the channel starts there.

## Edit History (storage.rs)

### storage.rs:load_message_edits()
Signature: `fn load_message_edits(message_ids: Vec<String>) -> Result<Vec<StoredMessageEdit>, String>`. Batch loads edit history for multiple message IDs. Delegates to `ms.load_edits_for_messages()` which returns `HashMap<String, Vec<(old_text, new_text, edited_at, signature, public_key, prev_signature, prev_public_key, prev_timestamp)>>`. Flattens into a single `Vec<StoredMessageEdit>` sorted by `edited_at` ascending. Each edit preserves the cryptographic chain: `prev_signature` and `prev_public_key` link back to the message or prior edit being replaced.

## Reactions (storage.rs)

### storage.rs:load_reactions()
Signature: `fn load_reactions(message_ids: Vec<String>) -> Result<Vec<StoredReaction>, String>`. Batch loads reactions for multiple message IDs. Delegates to `ms.load_reactions_for_messages()` which returns `HashMap<String, Vec<(emoji, peer_id, added_at)>>`. Flattens into a single `Vec<StoredReaction>`. Efficient bulk loading for displaying reactions on a page of messages.

## Unread Counts (storage.rs)

### storage.rs:count_unread_dm()
Signature: `fn count_unread_dm(peer_id: String, last_seen_message_id: String) -> Result<u32, String>`. Counts DM messages newer than the given last-seen message ID. Only counts non-hidden messages from the other peer (`is_mine = 0`). Used when the user has previously opened the DM and has a last-seen marker.

### storage.rs:count_unread_channel()
Signature: `fn count_unread_channel(server_id: String, channel_id: String, last_seen_message_id: String) -> Result<u32, String>`. Counts channel messages newer than the given last-seen message ID. Only counts non-hidden messages from other members (`is_mine = 0`).

### storage.rs:count_all_unread_dm()
Signature: `fn count_all_unread_dm(peer_id: String) -> Result<u32, String>`. Counts ALL non-hidden messages from others in a DM. Used for never-opened DMs where there is no last-seen marker.

### storage.rs:count_all_unread_channel()
Signature: `fn count_all_unread_channel(server_id: String, channel_id: String) -> Result<u32, String>`. Counts ALL non-hidden messages from others in a channel. Used for never-opened channels.

## Profiles (storage.rs)

### storage.rs:get_profile()
Signature: `fn get_profile(peer_id: String) -> Result<Option<UserProfile>, String>`. Returns the stored profile for a specific peer with ALL fields including avatar/banner blobs. Returns `None` if no profile stored. Delegates to `ms.load_profile()`.

### storage.rs:get_all_profiles()
Signature: `fn get_all_profiles() -> Result<Vec<UserProfile>, String>`. Returns all stored profiles with blobs. **Legacy — use `get_all_profiles_light()` instead.**

### storage.rs:get_all_profiles_light()
Signature: `fn get_all_profiles_light() -> Result<Vec<UserProfile>, String>`. Returns all profiles WITHOUT avatar/banner blobs (avatar_bytes=None, banner_bytes=None). Used for fast startup loading. Delegates to `ms.load_all_profiles_light()`.

### storage.rs:get_profile_light()
Signature: `fn get_profile_light(peer_id: String) -> Result<Option<UserProfile>, String>`. Single profile without blobs. Used by `ProfileNotifier.reloadProfile()` on ProfileUpdated events.

### storage.rs:get_avatar()
Signature: `fn get_avatar(peer_id: String) -> Result<Option<Vec<u8>>, String>`. Returns only the avatar BLOB for a peer. Used by `AvatarNotifier.loadAvatar()` for on-demand lazy loading.

### storage.rs:get_banner()
Signature: `fn get_banner(peer_id: String) -> Result<Option<Vec<u8>>, String>`. Returns only the banner BLOB for a peer. Used by `bannerProvider` for on-demand lazy loading.

## App Settings KV Store (storage.rs)

### storage.rs:save_setting()
Signature: `fn save_setting(key: String, value: String) -> Result<(), String>`. Saves a key-value setting to the local database. Delegates to `ms.save_app_setting()`: a DM's read marker (`seen:dm:{peer}`) that names an older row than the one held is not saved. Used for app preferences, UI state, license key, etc.

### storage.rs:load_setting()
Signature: `fn load_setting(key: String) -> Result<Option<String>, String>`. Loads a setting by key. Returns `None` if not set. Delegates to `ms.load_app_setting()`: `seen_ts:{dm|ch}:...` answers how far the conversation is read in ms (`read_marker_floor`: the marker's own row or a sibling's mark, the later one), not the bare setting.

### The recovery phrase is never stored (design ID-1)
`save_mnemonic` and `get_mnemonic` are gone (HOL-SEC-076). A pre-0.12 identity's stored
`recovery_mnemonic` signs the identity's first recovery at the first 0.12 start
(`roster_book::ensure_own`, session 35) and stays until the person confirms it on this device
(`api/roster.rs::confirm_stored_phrase`) or types the phrase for any phrase operation; a pinned
key never erases it. Exports and imports scrub it (`scrub_device_secrets`).
A 0.11 link copied the stored phrase, so every device of the identity upgrades on its own
with only its own consent; a start that builds the first roster from a 0.11 list therefore
announces it once it connects (`swarm.rs` `announce_first_roster` ->
`roster_book::announce_phrase_change`), or the siblings never count each other (session 36,
test `a_legacy_identity_whose_devices_both_kept_the_phrase_stays_one_identity`; the harness's
shared resolver hides the split itself, the fleet upgrade showed it).

## Verified Peers / RAT Files (storage.rs)

### storage.rs:set_peer_verified()
Signature: `fn set_peer_verified(peer_id: String) -> Result<(), String>`. Marks a peer as identity-verified (fingerprint confirmed in person). Delegates to `ms.set_peer_verified()`.

### storage.rs:remove_peer_verified()
Signature: `fn remove_peer_verified(peer_id: String) -> Result<(), String>`. Removes verified status. Delegates to `ms.remove_peer_verified()`.

### storage.rs:is_peer_verified()
Signature: `fn is_peer_verified(peer_id: String) -> Result<bool, String>`. Checks verification status. Delegates to `ms.is_peer_verified()`.

### storage.rs:get_verified_peers()
Signature: `fn get_verified_peers() -> Result<Vec<(String, i64)>, String>`. Returns all verified peers as `(peer_id, verified_at_ms)` pairs. Delegates to `ms.get_verified_peers()`.

## Friends (storage.rs)

### storage.rs:load_friends()
Signature: `fn load_friends(status: Option<String>) -> Result<Vec<FriendFfi>, String>`. Loads all friends, optionally filtered by status (e.g., "accepted", "pending"). Delegates to `ms.load_friends()` which returns tuples of `(peer_id, status, direction, requested_at, updated_at)`. Maps to `FriendFfi` structs.

## File Metadata Operations (storage.rs)

### storage.rs:get_file_metadata()
Signature: `fn get_file_metadata(file_id: String) -> Result<Option<StoredFileInfo>, String>`. Gets file metadata by ID. Delegates to `ms.get_file_metadata()`, maps through `stored_file_to_ffi()`.

### storage.rs:get_content_id_for_file()
Signature: `fn get_content_id_for_file(file_id: String) -> Result<Option<String>, String>`. Gets the vault `content_id` linked to a file. Returns `None` for DM files or files in servers with <6 members (those use P2P replication, not vault erasure coding).

### storage.rs:get_files_for_message()
Signature: `fn get_files_for_message(message_id: String) -> Result<Vec<StoredFileInfo>, String>`. Gets all files attached to a specific message. Used to render file attachments in the chat UI.

### storage.rs:get_incomplete_files()
Signature: `fn get_incomplete_files() -> Result<Vec<StoredFileInfo>, String>`. Returns files where transfer is not yet complete (`completed_at` is NULL or `chunks_received < chunk_count`). Used for sync resume after reconnection.

### storage.rs:mark_file_complete()
Signature: `fn mark_file_complete(file_id: String, disk_path: String) -> Result<(), String>`. Marks a file as complete with its disk path.

### storage.rs:get_missing_file_ids()
Signature: `fn get_missing_file_ids() -> Result<Vec<String>, String>`. Finds file_ids from messages that have no completed file on disk. Used to discover files that need downloading after message sync (late joiner scenario).

### storage.rs:reset_stale_files()
Signature: `fn reset_stale_files() -> Result<u32, String>`. Checks all completed files and resets those whose `disk_path` no longer exists on disk. Returns the count of reset entries. The reset files will be re-requested from peers on next sync.

### storage.rs:get_missing_image_file_ids_for_server()
Signature: `fn get_missing_image_file_ids_for_server(server_id: String) -> Result<Vec<String>, String>`. Gets file IDs for missing images in a specific server. Used for late-joiner image sync in 6+ member servers where images are fully replicated but the late joiner doesn't have them yet.

## Identity (storage.rs)

### storage.rs:has_identity()
Signature: `fn has_identity() -> Result<bool, String>`. Checks if `~/.hollow/identity.key` exists on disk. Used at app startup to determine whether to show the onboarding flow or go straight to login.

## Backup and Restore (storage.rs)

### storage.rs:export_backup()
Signature: `fn export_backup(output_path: String, include_vault: bool, include_files: bool, passphrase: String) -> Result<u64, String>`. Creates an encrypted `.hollow` backup file. Process:
1. Builds a ZIP archive in memory containing `identity.key` and `messages.db` (always included), plus optionally the vault pieces of every server and `files/*` downloaded files. Pieces are written LOOSE as `vault/<shard key>.shard`, though they live in `vault/<server>/` on disk: `snapshot_landing` up to 0.15.2 refuses the whole backup for a deeper path (and 0.14.0 to 0.15.2 exported no piece at all). Everything is in memory, so past 512 MB of pieces in a backup and 256 MB in a device link (or when their rows cannot be read) the export goes ahead WITHOUT them (`vault_rides`), and the dialogs say so before the button is pressed (`keptFilesPast`, Dart holds the same bounds, guard `test/widget/kept_files_past_limit_test.dart`)
2. Derives a 256-bit encryption key from the user passphrase via Argon2id (memory=64MB, iterations=3, parallelism=1, 16-byte random salt)
3. Encrypts the ZIP with AES-256-GCM (12-byte random nonce)
4. Writes output format: `[6-byte "HOLLOW" magic][16-byte salt][12-byte nonce][ciphertext...]`
5. Returns the total file size in bytes

### storage.rs:import_backup()
Signature: `fn import_backup(backup_path: String, passphrase: String) -> Result<(), String>`. Restores from a `.hollow` backup file. Must be called BEFORE `start_node()` since it overwrites the data directory. Process:
1. Validates the 6-byte "HOLLOW" magic header
2. Minimum size check: 6 + 16 + 12 + 16 bytes (magic + salt + nonce + minimum ciphertext with GCM tag)
3. Extracts salt and nonce, derives key via same Argon2id parameters
4. Decrypts ciphertext with AES-256-GCM. Wrong passphrase returns `"Wrong passphrase or corrupted backup"`
5. Validates the ZIP contains `identity.key` (required)
6. Stages all files, moves each loose vault piece under the server its row in the staged database names (`ContentStore::file_loose_pieces`; one without a row, of another size, or that would not move is erased and logged, never a reason to refuse the restore; without a `messages.db` they all go), then moves the set into `~/.hollow/`

## Complete Function Classification

### Command dispatch functions (send NodeCommand, return immediately):
`crdt.rs`: `create_server`, `create_channel`, `remove_channel`, `rename_server`, `rename_channel`, `update_server_setting`, `set_server_avatar` (wraps update_server_setting), `clear_server_avatar` (wraps update_server_setting), `join_server`, `leave_server`, `delete_server`, `change_member_role`, `kick_member`, `ban_member`, `unban_member`, `set_nickname`, `set_twitch_username`, `update_channel_layout`, `pin_message`, `unpin_message`, `change_role_permissions`, `set_storage_pledge`, `vault_upload_file`, `delete_vault_content`, `initiate_recovery_pool`, `join_recovery_pool`, `stop_recovery_pool`, `create_label`, `delete_label`, `update_label`, `assign_label`, `unassign_label`

### Hybrid functions (cache check then optional command dispatch):
`crdt.rs`: `vault_download_file`

### Direct DB read functions (open DB, query, return):
`crdt.rs`: `get_joined_servers`, `get_server_channels`, `get_server_members`, `get_server_setting`, `get_server_avatar` (wraps get_server_setting), `get_my_role`, `get_my_permissions`, `get_role_permissions`, `get_channel_layout`, `get_pinned_messages`, `get_banned_members`, `get_server_labels`, `get_storage_stats`, `get_vault_file_statuses`

### Global store singleton functions (use STORE static):
`storage.rs`: All functions -- `open_message_store`, `save_message`, `load_messages`, `load_all_dm_messages`, `load_message_edits`, `count_dm_messages`, `count_channel_messages_ffi`, `save_channel_message`, `load_channel_messages`, `load_all_channel_messages`, `search_channel_messages`, `search_dm_messages`, `load_reactions`, `get_profile`, `get_all_profiles`, `save_setting`, `load_setting`, `set_peer_verified`, `remove_peer_verified`, `is_peer_verified`, `get_verified_peers`, `count_unread_dm`, `count_unread_channel`, `count_all_unread_dm`, `count_all_unread_channel`, `get_dm_peer_ids`, `load_friends`, `get_file_metadata`, `get_content_id_for_file`, `get_files_for_message`, `get_incomplete_files`, `mark_file_complete`, `get_missing_file_ids`, `reset_stale_files`, `get_missing_image_file_ids_for_server`, `has_identity`, `export_backup`, `import_backup`

## DB Access Pattern

Both `api/crdt.rs` and `api/storage.rs` use the global `STORE` singleton (`OnceLock<Mutex<Option<MessageStore>>>`, initialized by `open_message_store()`). Every function acquires the mutex and unwraps the Option. If the store hasn't been opened, all functions return `"Message store is not open"`.

For the 3 crdt.rs functions that need the local peer_id (`get_my_role`, `get_my_permissions`, `get_storage_stats`), a separate `CACHED_PEER_ID` OnceLock caches it on first access via `get_peer_id()`.

Functions that need `ContentStore` access (`get_storage_stats`, `get_vault_file_statuses`, `vault_download_file`) still derive `db_path`/`passphrase` via `derive_db_key_public()` because ContentStore opens its own connection.
