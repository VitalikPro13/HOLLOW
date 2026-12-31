use flutter_rust_bridge::frb;

use super::network::{get_node, get_runtime};
use std::collections::HashMap;

use crate::node;
use crate::node::sync_handler::OwnListing;

/// Server info for FFI (Dart-visible).
pub struct ServerFfi {
    pub server_id: String,
    pub name: String,
    pub member_count: u32,
    pub channel_count: u32,
    /// Flagged for adults by its owner (the 18+ consent server).
    pub is_nsfw: bool,
    /// Our own fold no longer counts us here and nothing still holds us (a recovery's
    /// settling dropped us): the app says we may no longer be a member and offers Leave.
    pub held_out: bool,
    /// HOL-SEC-286: a recovery hold keeps our seat while our fold does not count us; we
    /// wait to learn whether we are still a member. No posting; Leave waits for the outcome.
    pub restoring: bool,
}

/// A join that has not completed yet, for the pending tile.
///
/// `state` is `pending` or `rejected` (`reason` says which gate refused), and
/// `last_deposited_at` is when the request was last written into the server room's
/// join ring, 0 while the join is still live.
pub struct PendingJoinFfi {
    pub server_id: String,
    pub requested_at: i64,
    pub state: String,
    pub reason: String,
    pub last_deposited_at: i64,
}

/// Channel info for FFI (Dart-visible).
///
/// `me_can_see` / `me_can_post` are computed HERE with the full Rust predicate (tier
/// ladder, label gates, unexpired grants, SEND_MESSAGES bit) so Dart never
/// re-implements the access ladder. Mute is NOT folded into `me_can_post`: it stays
/// a separate signal. Both are false for a channel this device hides as NSFW: a surface
/// that must list such a channel (a manager's page) asks `me_can_see || nsfw_hidden`.
pub struct ChannelFfi {
    pub channel_id: String,
    pub name: String,
    pub category: Option<String>,
    pub channel_type: String,
    pub visibility: String,
    pub posting: String,
    pub slow_mode: u32,
    pub media_only: bool,
    pub visibility_labels: Vec<String>,
    pub posting_labels: Vec<String>,
    pub me_can_see: bool,
    pub me_can_post: bool,
    /// False for a voice channel whose text chat is off (#107): hide its chat.
    pub chat_open: bool,
    /// A voice channel's own setting: "server" (follow it), "on" or "off".
    pub voice_chat: String,
    /// Marked NSFW by who manages the server's channels.
    pub nsfw: bool,
    /// Marked, hidden on this device, and one we have access to otherwise: what "2 NSFW
    /// channels hidden" may count, so a channel we may not see is never given away.
    pub nsfw_hidden: bool,
}

/// A temporary channel access grant for FFI (Dart-visible). `permanent` =
/// until revoked; otherwise `expires_at_ms` is the epoch-ms expiry. Mirrors
/// [MutedMemberFfi].
pub struct ChannelGrantFfi {
    pub peer_id: String,
    pub expires_at_ms: i64,
    pub permanent: bool,
}

/// A muted member for FFI (Dart-visible). `permanent` = no expiry;
/// otherwise `expires_at_ms` is the epoch-ms expiry.
pub struct MutedMemberFfi {
    pub peer_id: String,
    pub expires_at_ms: i64,
    pub permanent: bool,
}

/// Member info for FFI (Dart-visible).
pub struct MemberFfi {
    pub peer_id: String,
    pub display_name: String,
    pub role: String,
    pub nickname: String,
    pub twitch_username: String,
    pub labels: Vec<LabelFfi>,
}

/// Label info for FFI (Dart-visible). A label of either kind can gate a channel:
/// `access` ones are assigned only by MANAGE_ROLES holders, the rest by any member
/// to itself.
pub struct LabelFfi {
    pub label_id: String,
    pub name: String,
    pub color: String,
    pub access: bool,
}

/// Storage stats for a server, returned to Dart via FFI.
pub struct StorageStatsFfi {
    pub total_pledged_bytes: u64,
    pub total_used_bytes: u64,
    pub my_pledge_bytes: u64,
    pub my_used_bytes: u64,
    pub member_count: u32,
    pub min_pledge_mb: u64,
}

/// Status of a single vault file (erasure-coded), returned to Dart for the
/// Archive tab's shard status indicator.
pub struct VaultFileStatusFfi {
    pub content_id: String,
    pub file_name: String,
    pub original_size: u64,
    pub k: u16,
    pub m: u16,
    pub local_shard_count: u16,
    pub is_reconstructable: bool,
    pub channel_id: String,
    pub created_at: i64,
}

/// Create a new server. Returns the server_id.
#[frb]
pub fn create_server(name: String) -> Result<String, String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let state = guard.as_ref().ok_or("Node is not running")?;

    let rt = get_runtime();
    rt.block_on(
        state
            .cmd_tx
            .send(node::NodeCommand::CreateServer { name }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok("pending".to_string())
}

/// Create a channel in a server. Returns the NEW channel's id.
///
/// The id is minted here rather than inside the handler because the caller needs it
/// in the same breath: "create a channel in this category" writes the layout before
/// any event comes back, and a placeholder id left a dangling layout entry.
///
/// The channel itself is still created asynchronously and a permission failure drops
/// the whole thing, so a caller that stores this id must tolerate one that never
/// materialises. Layout normalisation does: it drops references to missing channels.
/// references to channels that do not exist.
#[frb]
pub fn create_channel(
    server_id: String,
    name: String,
    category: Option<String>,
    channel_type: String,
) -> Result<String, String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    // Drop the mutex before the send: holding it across block_on(send) serializes
    // every other FFI call.
    drop(guard);

    let channel_id = node::new_channel_id(&server_id);
    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::CreateChannel {
            server_id,
            channel_id: channel_id.clone(),
            name,
            category,
            channel_type,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(channel_id)
}

/// Remove a channel from a server.
#[frb]
pub fn remove_channel(server_id: String, channel_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::RemoveChannel {
            server_id,
            channel_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get all servers the user has joined. Reads from the local DB.
#[frb]
pub fn get_joined_servers() -> Result<Vec<ServerFfi>, String> {
    // Our MASTER id, since memberships are master-keyed. If the identity cannot load
    // (locked), skip the membership filter rather than hiding everything.
    let local_master = crate::identity::load_existing_identity()
        .ok()
        .flatten()
        .map(|id| id.keypair.peer_id());
    // Asked before the store lock is taken, so the event loop never waits on it.
    let live = local_master.as_ref().and_then(|_| live_own_listings());
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    joined_servers_in(store, local_master, live)
}

/// The event loop's [`OwnListing`] of every server it holds, or `None` when the node is
/// down or does not take and answer the ask within 3 s (the stored rows then decide).
fn live_own_listings() -> Option<HashMap<String, OwnListing>> {
    let node = get_node();
    let cmd_tx = {
        let guard = node.lock().ok()?;
        guard.as_ref()?.cmd_tx.clone()
    };
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    get_runtime().block_on(async {
        // A full command queue counts against the same bound as a slow answer.
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            cmd_tx.send(node::NodeCommand::GetOwnServerListings { reply: reply_tx }).await.ok()?;
            reply_rx.await.ok()
        })
        .await
        .ok()
        .flatten()
        .map(|listings| listings.into_iter().collect())
    })
}

/// [`OwnListing`] from the stored rows alone: the recovery (its shell) comes from its
/// `floor_pending` row and a join of ours from its pending row.
fn stored_own_listing(
    store: &crate::storage::MessageStore,
    server_id: &str,
    state: &mut crate::crdt::server_state::ServerState,
    local_master: &str,
    pending: &std::collections::HashSet<String>,
) -> OwnListing {
    state.recovery = store
        .floor_pending(server_id)
        .and_then(|j| crate::crdt::hold::Recovery::from_json(&j))
        .map(std::sync::Arc::new);
    let marks = crate::node::settled_out::stored_marks(store, server_id, state, local_master);
    crate::node::sync_handler::own_listing(server_id, state, local_master, pending.contains(server_id), marks)
}

fn joined_servers_in(
    store: &crate::storage::MessageStore,
    local_master: Option<String>,
    live: Option<HashMap<String, OwnListing>>,
) -> Result<Vec<ServerFfi>, String> {
    let servers = store.load_all_servers()?;
    let pending: std::collections::HashSet<String> = match &local_master {
        Some(_) => store.load_pending_joins()?.into_iter().map(|r| r.server_id).collect(),
        None => Default::default(),
    };
    let platform = crate::node::age_gate::Platform::current();
    let gate_open = crate::node::age_gate::allowed_here(store, platform);
    let mut result = Vec::new();
    for (server_id, state_json) in servers {
        if let Ok(mut state) =
            serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
        {
            // A phone keeps an age-restricted server (or one not caught up yet) off
            // every list; it stays joined.
            if !gate_open && crate::node::age_gate::hidden_when_closed(store, &server_id, &state) { continue; }
            // Hide tombstoned servers — the node retains the shell to serve the
            // deletion op to reconnecting peers, but the UI must not list it.
            if state.is_deleted() { continue; }
            // Without our identity (locked) nothing is judged rather than everything hidden.
            // A row the running loop no longer holds is a leave, kick or delete whose
            // row deletion has not committed yet.
            let listing = match (&local_master, &live) {
                (Some(_), Some(live)) => live.get(&server_id).copied().unwrap_or(OwnListing::Hidden),
                (Some(me), None) => stored_own_listing(store, &server_id, &mut state, me, &pending),
                (None, _) => OwnListing::Member,
            };
            if listing == OwnListing::Hidden { continue; }
            result.push(ServerFfi {
                server_id,
                name: state.name().to_string(),
                member_count: state.members.len() as u32,
                channel_count: (state.channels.len() - crate::node::age_gate::hidden_channels(store, platform, &state).len()) as u32,
                is_nsfw: state.is_nsfw(),
                held_out: listing == OwnListing::HeldOut,
                restoring: listing == OwnListing::Restoring,
            });
        }
    }
    Ok(result)
}

/// Every join still waiting for an answer, plus the ones a member rejected.
///
/// Reads the local DB like [get_joined_servers]: these rows are written by the node's
/// CrdtStore actor and only ever read here, so a snapshot on the FRB thread is
/// exactly the tile's data source.
#[frb]
pub fn list_pending_joins() -> Result<Vec<PendingJoinFfi>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    Ok(store
        .load_pending_joins()?
        .into_iter()
        .filter(|r| r.shows_tile())
        .map(|r| PendingJoinFfi {
            server_id: r.server_id,
            requested_at: r.requested_at,
            state: r.state,
            reason: r.reason,
            last_deposited_at: r.last_deposited_at,
        })
        .collect())
}

/// Drop a pending or rejected join. Deletes the row, forgets the in-memory
/// entry and leaves the server room, so a late admission can never complete a
/// join the user walked away from.
#[frb]
pub fn discard_pending_join(server_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    get_runtime()
        .block_on(cmd_tx.send(node::NodeCommand::DiscardPendingJoin { server_id }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Ask again, reusing the row's stored NSFW consent and Twitch proof under a
/// fresh nonce. Same code path as the original request.
#[frb]
pub fn retry_pending_join(server_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    get_runtime()
        .block_on(cmd_tx.send(node::NodeCommand::RequestPendingJoinAgain { server_id }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Get channels for a specific server.
///
/// Prefers a LIVE clone of the event loop's in-memory state, the copy that ENFORCES:
/// the CrdtStore flush is async fire-and-forget and `ServerUpdated` fires BEFORE it
/// lands, so a DB-snapshot read racing a fresh toggle returned the PREVIOUS value and
/// reverted optimistic UI. Falls back to the persisted snapshot when the node is not
/// running, so early-startup callers keep working.
#[frb]
pub fn get_server_channels(server_id: String) -> Result<Vec<ChannelFfi>, String> {
    let live = live_server_state(&server_id);
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state = match live {
        Some(state) => state,
        None => {
            let state_json = store
                .load_server_state(&server_id)?
                .ok_or(format!("Server {server_id} not found"))?;
            let mut state = serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
                .map_err(|e| format!("Failed to parse server state: {e}"))?;
            state.recovery = store.floor_pending(&server_id).and_then(|j| crate::crdt::hold::Recovery::from_json(&j)).map(std::sync::Arc::new);
            state
        }
    };
    // HOL-SEC-286: an owner's notice that the settling dropped us takes the composer away.
    let me = crate::identity::load_existing_identity().ok().flatten().map(|id| id.keypair.peer_id());
    let told = me.as_deref().is_some_and(|m| crate::node::settled_out::stored_marks(store, &server_id, &state, m).settled_out);
    let hidden = crate::node::age_gate::hidden_channels(store, crate::node::age_gate::Platform::current(), &state);
    drop(store_guard);
    Ok(channels_from_state(&state, told, &hidden))
}

/// Live in-memory `ServerState` clone from the running event loop, or `None`
/// when the node is down, the server is unknown, or the reply doesn't arrive
/// within 3s (a wedged loop must degrade to the DB read, not hang the UI).
pub(super) fn live_server_state(server_id: &str) -> Option<crate::crdt::server_state::ServerState> {
    let node = get_node();
    let cmd_tx = {
        let guard = node.lock().ok()?;
        guard.as_ref()?.cmd_tx.clone()
        // The guard is dropped before the blocking send: never hold the global node
        // mutex across block_on.
    };
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let rt = get_runtime();
    rt.block_on(async {
        cmd_tx
            .send(node::NodeCommand::GetServerStateSnapshot {
                server_id: server_id.to_string(),
                reply: reply_tx,
            })
            .await
            .ok()?;
        tokio::time::timeout(std::time::Duration::from_secs(3), reply_rx)
            .await
            .ok()?
            .ok()?
    })
}

/// Shared `ServerState` → `Vec<ChannelFfi>` mapping for the live and
/// DB-snapshot paths of [`get_server_channels`].
fn channels_from_state(state: &crate::crdt::server_state::ServerState, told_out: bool, hidden: &[String]) -> Vec<ChannelFfi> {
    // Local master for the me_can_see/me_can_post computation; no identity fails closed.
    let me = crate::identity::load_existing_identity()
        .ok()
        .flatten()
        .map(|id| id.keypair.peer_id());
    channels_for(state, me, told_out, hidden)
}

/// [`channels_from_state`] for the master `me`; `told_out` = an owner's notice says the
/// restore dropped us (HOL-SEC-286), so we post nowhere; `hidden` = the channels this device
/// hides as NSFW (`age_gate::hidden_channels`).
fn channels_for(state: &crate::crdt::server_state::ServerState, me: Option<String>, told_out: bool, hidden: &[String]) -> Vec<ChannelFfi> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    state
        .channels_list()
        .into_iter()
        .map(|ch| {
            use crate::crdt::server_state::{ChannelType, ChannelVisibility, ChannelPosting, VoiceChat};
            // A deleted label stays in a gate until an admin rewrites it, and
            // counts for nobody (#174): Dart is shown only labels that exist. A
            // gate left with none still REPLACES the tier ladder (Admin+ only),
            // so its tier reads "admin" whatever the stored stamp says.
            let live = |gate: &[String]| -> Vec<String> {
                gate.iter().filter(|id| state.labels.contains_key(*id)).cloned().collect()
            };
            let visibility_labels = live(&ch.visibility_labels);
            let posting_labels = live(&ch.posting_labels);
            let dead_vis_gate = visibility_labels.is_empty() && !ch.visibility_labels.is_empty();
            let dead_post_gate = posting_labels.is_empty() && !ch.posting_labels.is_empty();
            let hidden_here = hidden.contains(&ch.channel_id);
            let has_access = me.as_deref().is_some_and(|m| state.can_see_channel_at(m, &ch.channel_id, now_ms));
            ChannelFfi {
                channel_id: ch.channel_id.clone(),
                name: ch.name.clone(),
                category: ch.category.clone(),
                channel_type: match ch.channel_type {
                    ChannelType::Voice => "voice".to_string(),
                    _ => "text".to_string(),
                },
                visibility: match ch.visibility {
                    _ if dead_vis_gate => "admin".to_string(),
                    ChannelVisibility::Everyone => "everyone".to_string(),
                    ChannelVisibility::ModeratorPlus => "moderator".to_string(),
                    ChannelVisibility::AdminPlus => "admin".to_string(),
                },
                posting: match ch.posting {
                    _ if dead_post_gate => "admin".to_string(),
                    ChannelPosting::Everyone => "everyone".to_string(),
                    ChannelPosting::ModeratorPlus => "moderator".to_string(),
                    ChannelPosting::AdminPlus => "admin".to_string(),
                },
                slow_mode: ch.slow_mode,
                media_only: ch.media_only,
                visibility_labels,
                posting_labels,
                me_can_see: has_access && !hidden_here,
                me_can_post: !told_out
                    && !hidden_here
                    && me.as_deref()
                        .map(|m| state.can_post_in_channel_at(m, &ch.channel_id, now_ms))
                        .unwrap_or(false)
                    && state.channel_chat_open(&ch.channel_id),
                chat_open: state.channel_chat_open(&ch.channel_id),
                voice_chat: match ch.voice_chat {
                    VoiceChat::Server => "server",
                    VoiceChat::On => "on",
                    VoiceChat::Off => "off",
                }
                .to_string(),
                nsfw: state.is_channel_nsfw(&ch.channel_id),
                nsfw_hidden: has_access && hidden_here,
            }
        })
        .collect()
}

/// Get members for a specific server. Reads from the local DB.
#[frb]
pub fn get_server_members(server_id: String) -> Result<Vec<MemberFfi>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let members = state
        .members_list()
        .into_iter()
        .map(|m| MemberFfi {
            peer_id: m.peer_id.clone(),
            display_name: m.display_name.clone(),
            role: state.get_role(&m.peer_id).as_str().to_string(),
            nickname: state.get_nickname(&m.peer_id),
            twitch_username: state.get_twitch_username(&m.peer_id),
            labels: state.get_member_labels(&m.peer_id)
                .into_iter()
                .map(|l| LabelFfi {
                    label_id: l.label_id.clone(),
                    name: l.name.clone(),
                    color: l.color.clone(),
                    access: l.access,
                })
                .collect(),
        })
        .collect();

    Ok(members)
}

/// Get a server setting value by key. Returns empty string if not set.
#[frb]
pub fn get_server_setting(server_id: String, key: String) -> Result<String, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    Ok(state
        .settings
        .get(&key)
        .map(|reg| reg.read().clone())
        .unwrap_or_default())
}

/// How full a server is: its identities, the cap in force (the owner's limit or the
/// hard cap, whichever is lower) and the hard cap a limit cannot exceed.
pub struct ServerCapacityFfi {
    pub members: u32,
    pub limit: u32,
    pub hard_cap: u32,
}

/// The most members any server admits (`node::member_cap::MEMBER_CAP`): the bound a
/// member limit cannot exceed. Reads no server state.
#[frb(sync)]
pub fn server_member_hard_cap() -> u32 {
    crate::node::member_cap::hard_cap()
}

/// The member cap of `server_id` as join admission reads it (`node::member_cap`).
#[frb(sync)]
pub fn server_capacity(server_id: String) -> Result<ServerCapacityFfi, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;
    let state = serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
        .map_err(|e| format!("Failed to parse server state: {e}"))?;
    Ok(ServerCapacityFfi {
        members: state.members.len() as u32,
        limit: crate::node::member_cap::effective_cap(&state),
        hard_cap: crate::node::member_cap::hard_cap(),
    })
}

/// An invite link as the node's live state judges it now (HOL-SEC-235).
#[frb]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteLinkFfi {
    /// The server is ours (we are its anchored owner): a pause offers the reset.
    pub ours: bool,
    /// No link lets anyone in now (`ServerState::join_key_admits_nobody`): the key in
    /// force predates the owner's newest cut-off, a device the owner's roster no longer
    /// counts set it, or none is in force. Only the owner's reset lifts it.
    pub paused: bool,
    /// The key a link must carry (`key=`), from the same state as `paused`; `None` while
    /// paused, so no link is built from a key the read did not judge.
    pub key: Option<String>,
}

/// The invite dialog's and Access's read of a server's invite link, from the node's live
/// state (the stored state lags a commit). `None` (unknown) for a server the node does not
/// hold, or while the node is down or does not answer within 3 s. Refresh on `ServerUpdated`.
#[frb]
pub fn invite_link(server_id: String) -> Option<InviteLinkFfi> {
    let node = get_node();
    let cmd_tx = node.lock().ok().and_then(|g| g.as_ref().map(|n| n.cmd_tx.clone()))?;
    let (reply, rx) = tokio::sync::oneshot::channel();
    get_runtime().block_on(async {
        cmd_tx.send(node::NodeCommand::InviteLink { server_id, reply }).await.ok()?;
        tokio::time::timeout(std::time::Duration::from_secs(3), rx).await.ok()?.ok().flatten()
    })
}

/// [`invite_link`] on one replica, for `me` (our master): the swarm's answer.
pub(crate) fn invite_link_read(state: &crate::crdt::server_state::ServerState, me: &str) -> InviteLinkFfi {
    let paused = state.join_key_admits_nobody();
    InviteLinkFfi {
        ours: state.anchor_owner().as_deref() == Some(me),
        paused,
        key: state.join_public_text().filter(|_| !paused),
    }
}

/// Whether `me`'s own invite links are paused: the owner's notice, and what an invite
/// reset must lift before it says done.
pub(crate) fn invite_paused_for(state: &crate::crdt::server_state::ServerState, me: &str) -> bool {
    let read = invite_link_read(state, me);
    read.ours && read.paused
}

/// Rename a server.
#[frb]
pub fn rename_server(server_id: String, new_name: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::RenameServer {
            server_id,
            new_name,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// What an invite reset did (HOL-SEC-235).
#[frb]
pub struct InviteResetFfi {
    /// `None`: the new link stands. Otherwise when it starts working (ms since the epoch):
    /// the owner's cut-off is dated ahead of this device's clock, so the reset waits for
    /// the clock to pass it, in RAM only (a restart before then drops it).
    pub starts_at_ms: Option<i64>,
}

/// Reset a server's invite link (owner only): every invite link made before stops
/// working, and asks made with one are refused. Answers once the node has set the new
/// key (or held the reset, see [`InviteResetFfi`]); an error says why nothing changed.
#[frb]
pub fn reset_server_invite_link(server_id: String) -> Result<InviteResetFfi, String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let (reply, rx) = tokio::sync::oneshot::channel();
    let out = get_runtime().block_on(async {
        cmd_tx.send(node::NodeCommand::ResetInviteLink { server_id, reply: Some(reply) }).await.ok()?;
        tokio::time::timeout(std::time::Duration::from_secs(10), rx).await.ok()?.ok()
    });
    match out.ok_or("Couldn't reset the invite link. Try again.")? {
        Ok(node::sync_handler::InviteReset::Done) => Ok(InviteResetFfi { starts_at_ms: None }),
        Ok(node::sync_handler::InviteReset::Pending(at)) => Ok(InviteResetFfi { starts_at_ms: Some(i64::try_from(at).unwrap_or(i64::MAX)) }),
        Err(why) => Err(why.to_string()),
    }
}

/// Rename a channel in a server.
#[frb]
pub fn rename_channel(server_id: String, channel_id: String, new_name: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::RenameChannel {
            server_id,
            channel_id,
            new_name,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Update a server setting (key-value pair).
#[frb]
pub fn update_server_setting(server_id: String, key: String, value: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::UpdateServerSetting {
            server_id,
            key,
            value,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Set a server avatar. Processes the raw image to a still 128x128 WebP stored base64
/// in `settings["server_avatar"]`, which old clients and the public sync thumb read.
/// An ANIMATED source additionally produces a 128px animated WebP cached
/// content-addressed, with only its HASH in `settings["server_avatar_anim"]`.
#[frb]
pub fn set_server_avatar(server_id: String, raw_bytes: Vec<u8>) -> Result<(), String> {
    // SERVER_ICON_DIM, not a person's AVATAR_DIM: this still is base64 INSIDE the
    // CRDT, so it replicates to every member.
    let processed = crate::node::image_convert::process_still_avatar(
        &raw_bytes,
        crate::node::image_convert::SERVER_ICON_DIM,
    )?;

    let anim_hash = if crate::node::image_convert::is_animated_image(&raw_bytes) {
        let anim = crate::node::image_convert::process_server_avatar_anim(&raw_bytes)?;
        let hash = {
            use sha2::{Digest, Sha256};
            hex::encode(Sha256::digest(&anim))
        };
        let store = super::storage::get_store();
        let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let ms = guard.as_ref().ok_or("Message store is not open")?;
        ms.save_asset_blob(&hash, &anim, true, "avatar")?;
        hash
    } else {
        // A still upload replaces any previous animated icon.
        String::new()
    };

    // Anim hash first, so the still write that drives UI reloads lands with its
    // companion already in place.
    update_server_setting(server_id.clone(), "server_avatar_anim".into(), anim_hash)?;
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&processed);
    update_server_setting(server_id, "server_avatar".into(), b64)
}

/// Clear a server avatar (both the still base64 and any animated-icon hash).
#[frb]
pub fn clear_server_avatar(server_id: String) -> Result<(), String> {
    update_server_setting(server_id.clone(), "server_avatar_anim".into(), String::new())?;
    update_server_setting(server_id, "server_avatar".into(), String::new())
}

/// Get a server avatar as raw bytes. Returns None if no avatar set, or if the
/// image check refused it (an admin's bytes, painted with no tap).
#[frb]
pub fn get_server_avatar(server_id: String) -> Result<Option<Vec<u8>>, String> {
    let b64 = get_server_setting(server_id, "server_avatar".into())?;
    if b64.is_empty() {
        return Ok(None);
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&b64)
        .map_err(|e| format!("Invalid server avatar base64: {e}"))?;
    Ok(crate::node::image_gate::shown(Some(bytes)))
}

/// Animated server icon as seen locally. The CRDT carries only the hash; the bytes
/// live in the content-addressed asset store and replicate via the asset rail, never
/// through the CRDT. The still icon is separate.
pub struct ServerAvatarAnimData {
    /// 64-hex SHA-256 of the processed animated WebP bytes.
    pub hash: String,
    /// Cached blob bytes, if we hold them. `None` = pull via
    /// `request_assets(kind: "avatar")` and re-read on `EmoteAssetsReceived`.
    pub bytes: Option<Vec<u8>>,
}

/// Get the animated server icon. `None` = the server has no animated icon
/// (still-only, or cleared); `bytes` is `None` when the hash is known but
/// the blob hasn't been pulled yet.
#[frb]
pub fn get_server_avatar_anim(server_id: String) -> Result<Option<ServerAvatarAnimData>, String> {
    let hash = get_server_setting(server_id, "server_avatar_anim".into())?;
    // "" = still-only; anything non-hex is not a usable reference either way.
    if !crate::crdt::valid_emote_hash(&hash) {
        return Ok(None);
    }
    let bytes = crate::node::image_gate::rail_blob_shown(&hash)?;
    Ok(Some(ServerAvatarAnimData { hash, bytes }))
}

/// Server banner as seen locally. The CRDT carries only the hash; the bytes live in
/// the content-addressed asset store and replicate via the asset rail.
pub struct ServerBannerData {
    /// 64-hex SHA-256 of the processed WebP bytes.
    pub hash: String,
    pub animated: bool,
    /// Cached blob bytes, if we hold them. `None` = pull via
    /// `request_assets(kind: "banner")` and re-read on `EmoteAssetsReceived`.
    pub bytes: Option<Vec<u8>>,
}

/// Set a server banner (issue #25). Processes the raw image (3:1 center
/// crop → 960x320 WebP, animated allowed), caches the blob content-addressed
/// with kind='banner', and writes ONLY the hash into CRDT settings.
#[frb]
pub fn set_server_banner(server_id: String, raw_bytes: Vec<u8>) -> Result<(), String> {
    let (processed, animated) =
        crate::node::image_convert::process_server_banner_image(&raw_bytes)?;
    let hash = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(&processed))
    };
    {
        let store = super::storage::get_store();
        let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let ms = guard.as_ref().ok_or("Message store is not open")?;
        ms.save_asset_blob(&hash, &processed, animated, "banner")?;
    }
    // Animated flag first, so the hash write that drives UI reloads lands with its
    // companion already in place.
    update_server_setting(
        server_id.clone(),
        "server_banner_animated".into(),
        if animated { "1".into() } else { String::new() },
    )?;
    update_server_setting(server_id, "server_banner".into(), hash)
}

/// Clear a server banner. The blob stays cached until asset-cache eviction
/// collects it (it drops out of `referenced_asset_hashes`).
#[frb]
pub fn clear_server_banner(server_id: String) -> Result<(), String> {
    update_server_setting(server_id.clone(), "server_banner_animated".into(), String::new())?;
    update_server_setting(server_id, "server_banner".into(), String::new())
}

/// Get the server banner. `None` = no banner set (or cleared); `bytes` is
/// `None` when the hash is known but the blob hasn't been pulled yet.
#[frb]
pub fn get_server_banner(server_id: String) -> Result<Option<ServerBannerData>, String> {
    let hash = get_server_setting(server_id.clone(), "server_banner".into())?;
    // "" = cleared; anything non-hex is not a usable reference either way.
    if !crate::crdt::valid_emote_hash(&hash) {
        return Ok(None);
    }
    let animated = get_server_setting(server_id, "server_banner_animated".into())? == "1";
    let bytes = crate::node::image_gate::rail_blob_shown(&hash)?;
    Ok(Some(ServerBannerData { hash, animated, bytes }))
}

/// What a join or a browse answers for an id that cannot name a server.
const NOT_A_SERVER_ID: &str = "That link does not name a server.";

/// Join a server via invite link. Connects to the server's signaling room and
/// requests membership from existing members. `owner_pin` is the `owner=` a link to
/// a pre-0.12 server carries: the only owner the joiner will accept its state from.
#[frb]
pub fn join_server(
    server_id: String,
    twitch_proof_json: Option<String>,
    nsfw_confirmed: bool,
    owner_pin: Option<String>,
    join_key: Option<String>,
) -> Result<(), String> {
    if !crate::crdt::anchor::valid_server_id(&server_id) {
        return Err(NOT_A_SERVER_ID.into());
    }
    // The person answered the 18+ question here: this device keeps the yes, so its next
    // rejoin of this server does not ask again.
    if nsfw_confirmed {
        if let Ok(guard) = super::storage::get_store().lock() {
            if let Some(store) = guard.as_ref() {
                node::age_gate::note_consent(store, node::age_gate::Platform::current(), &server_id);
            }
        }
    }
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let state = guard.as_ref().ok_or("Node is not running")?;

    let rt = get_runtime();
    rt.block_on(
        state
            .cmd_tx
            .send(node::NodeCommand::JoinServer { server_id, twitch_proof_json, nsfw_confirmed, owner_pin, join_key }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get the local user's role in a server.
/// Returns "owner", "admin", "moderator", or "member".
#[frb]
pub fn get_my_role(server_id: String) -> Result<String, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let peer_id = super::storage::get_peer_id()?;
    Ok(state.get_role(peer_id).as_str().to_string())
}

/// The owner an invite link to this server must carry (`owner=`), so a joiner can
/// refuse a state anyone else hands it. `None` for a self-certifying id, which pins
/// its owner by itself, and for a server we know no owner of.
#[frb(sync)]
pub fn server_invite_owner(server_id: String) -> Option<String> {
    if crate::crdt::anchor::is_genesis_id(&server_id) {
        return None;
    }
    let store_guard = super::storage::get_store().lock().ok()?;
    let store = store_guard.as_ref()?;
    if let Some(json) = store.load_server_state(&server_id).ok().flatten() {
        return serde_json::from_str::<crate::crdt::server_state::ServerState>(&json)
            .ok()
            .and_then(|state| state.anchor_owner());
    }
    store
        .load_pending_joins()
        .ok()?
        .into_iter()
        .find(|row| row.server_id == server_id)
        .and_then(|row| row.owner_pin)
}

/// The relay this server's owner says it lives on, which an invite to it names. `None`
/// for a server whose owner has not said yet: the invite names our own relay.
#[frb(sync)]
pub fn server_home_relay(server_id: String) -> Option<String> {
    let store_guard = super::storage::get_store().lock().ok()?;
    let store = store_guard.as_ref()?;
    let json = store.load_server_state(&server_id).ok().flatten()?;
    serde_json::from_str::<crate::crdt::server_state::ServerState>(&json).ok()?.home_relay()
}

/// How many live servers this identity owns: a relay switch leaves them on the relay
/// they live on (HOL-SEC-211), which the person is told before switching.
#[frb(sync)]
pub fn owned_server_count() -> u32 {
    let Some(me) = super::network::get_local_peer_id() else { return 0 };
    let Ok(store_guard) = super::storage::get_store().lock() else { return 0 };
    let Some(store) = store_guard.as_ref() else { return 0 };
    store
        .load_all_servers()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, json)| serde_json::from_str::<crate::crdt::server_state::ServerState>(&json).ok())
        .filter(|s| !s.is_deleted() && s.current_owner().as_deref() == Some(me.as_str()))
        .count() as u32
}

/// The join key an invite link to this server must carry (`key=`): the public half
/// of the key every request to join is sealed to. `None` until the owner has set one.
#[frb(sync)]
pub fn server_invite_key(server_id: String) -> Option<String> {
    let store_guard = super::storage::get_store().lock().ok()?;
    let store = store_guard.as_ref()?;
    if let Some(json) = store.load_server_state(&server_id).ok().flatten() {
        return serde_json::from_str::<crate::crdt::server_state::ServerState>(&json)
            .ok()
            .and_then(|state| state.join_public_text());
    }
    store
        .load_pending_joins()
        .ok()?
        .into_iter()
        .find(|row| row.server_id == server_id)
        .and_then(|row| row.join_key)
}

/// Get the local user's permissions bitmask in a server.
#[frb]
pub fn get_my_permissions(server_id: String) -> Result<u32, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let peer_id = super::storage::get_peer_id()?;
    Ok(state.get_permissions(peer_id))
}

/// Change a member's role in a server.
/// Requires MANAGE_ROLES permission and must outrank the target.
#[frb]
pub fn change_member_role(server_id: String, peer_id: String, new_role: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::ChangeRole {
            server_id,
            peer_id,
            new_role,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Kick a member from a server.
/// Requires KICK_MEMBERS permission and must outrank the target.
#[frb]
pub fn kick_member(server_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::KickMember {
            server_id,
            peer_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Set a member's server nickname. Pass an empty string to clear.
#[frb]
pub fn set_nickname(server_id: String, peer_id: String, nickname: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetNickname {
            server_id,
            peer_id,
            nickname,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

#[frb]
pub fn set_twitch_username(server_id: String, peer_id: String, twitch_username: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetTwitchUsername {
            server_id,
            peer_id,
            twitch_username,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Update the channel layout (ordering/categories) for a server.
/// layout_json is a JSON array of ChannelLayoutItem objects.
#[frb]
pub fn update_channel_layout(server_id: String, layout_json: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::UpdateChannelLayout {
            server_id,
            layout_json,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get the channel layout for a server. Returns a JSON array of ChannelLayoutItem.
#[frb]
pub fn get_channel_layout(server_id: String) -> Result<String, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let layout_json = serde_json::to_string(&state.channel_layout)
        .map_err(|e| format!("Failed to serialize layout: {e}"))?;
    hollow_log!("[HOLLOW-LAYOUT] get_channel_layout({server_id}): {} items", state.channel_layout.len());
    Ok(layout_json)
}

/// Pin a message in a channel. Requires MANAGE_CHANNELS permission.
#[frb]
pub fn pin_message(server_id: String, channel_id: String, message_id: String) -> Result<(), String> {
    use crate::crdt::server_state::MAX_PINS_PER_CHANNEL;
    // Every replica refuses a pin past the cap without a word, so say why before sending.
    let pins = get_pinned_messages(server_id.clone(), channel_id.clone()).unwrap_or_default();
    if pins.len() >= MAX_PINS_PER_CHANNEL && !pins.contains(&message_id) {
        return Err(format!("A channel holds up to {MAX_PINS_PER_CHANNEL} pinned messages. Unpin one to pin another."));
    }
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::PinMessage {
            server_id,
            channel_id,
            message_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Unpin a message from a channel. Requires MANAGE_CHANNELS permission.
#[frb]
pub fn unpin_message(server_id: String, channel_id: String, message_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::UnpinMessage {
            server_id,
            channel_id,
            message_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get pinned message IDs for a channel.
#[frb]
pub fn get_pinned_messages(server_id: String, channel_id: String) -> Result<Vec<String>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    Ok(state.get_pinned_messages(&channel_id))
}

/// Delete a server entirely (removes from local DB and memory).
#[frb]
pub fn delete_server(server_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::DeleteServer {
            server_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Create a new label in a server. `access: true` makes it an access label
/// (gates channels, never self-assignable).
#[frb]
pub fn create_label(server_id: String, name: String, color: String, access: bool) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::CreateLabel { server_id, name, color, access }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Delete a label from a server.
#[frb]
pub fn delete_label(server_id: String, label_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::DeleteLabel { server_id, label_id }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Update a label's name, color and access flag.
#[frb]
pub fn update_label(server_id: String, label_id: String, name: String, color: String, access: bool) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::UpdateLabel { server_id, label_id, name, color, access }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Assign a label to a member.
#[frb]
pub fn assign_label(server_id: String, label_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::AssignLabel { server_id, label_id, peer_id }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Remove a label from a member.
#[frb]
pub fn unassign_label(server_id: String, label_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::UnassignLabel { server_id, label_id, peer_id }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Get all labels defined in a server.
#[frb]
pub fn get_server_labels(server_id: String) -> Result<Vec<LabelFfi>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store.load_server_state(&server_id)?.ok_or(format!("Server {server_id} not found"))?;
    let state = serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
        .map_err(|e| format!("Failed to parse server state: {e}"))?;

    Ok(state.labels_list().into_iter().map(|l| LabelFfi {
        label_id: l.label_id.clone(),
        name: l.name.clone(),
        color: l.color.clone(),
        access: l.access,
    }).collect())
}

/// Set (or clear, empty vec) the visibility label gate for a channel. The
/// Rust handler also stamps the legacy tier to Admin+ when the gate turns
/// on (old-client fail-closed fallback).
#[frb]
pub fn set_channel_visibility_labels(server_id: String, channel_id: String, labels: Vec<String>) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::SetChannelVisibilityLabels { server_id, channel_id, labels }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Set (or clear, empty vec) the posting label gate for a channel.
#[frb]
pub fn set_channel_posting_labels(server_id: String, channel_id: String, labels: Vec<String>) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::SetChannelPostingLabels { server_id, channel_id, labels }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Grant a member temporary access to a channel. `duration_secs <= 0` =
/// until revoked (same convention as mute_member).
#[frb]
pub fn grant_channel_access(server_id: String, channel_id: String, peer_id: String, duration_secs: i64) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let expires_at: u64 = if duration_secs <= 0 {
        u64::MAX
    } else {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        now_ms.saturating_add((duration_secs as u64).saturating_mul(1000))
    };

    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::GrantChannelAccess { server_id, channel_id, peer_id, expires_at }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Revoke a member's temporary channel access.
#[frb]
pub fn revoke_channel_access(server_id: String, channel_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::RevokeChannelAccess { server_id, channel_id, peer_id }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Active temporary grants for a channel (expired entries filtered out).
#[frb]
pub fn get_channel_grants(server_id: String, channel_id: String) -> Result<Vec<ChannelGrantFfi>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store.load_server_state(&server_id)?.ok_or(format!("Server {server_id} not found"))?;
    let state = serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
        .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    Ok(state
        .channel_grants_list(&channel_id, now_ms)
        .into_iter()
        .map(|(peer_id, expires_at)| {
            let permanent = expires_at == u64::MAX;
            ChannelGrantFfi {
                peer_id,
                expires_at_ms: if permanent { 0 } else { expires_at as i64 },
                permanent,
            }
        })
        .collect())
}

/// Set the visibility mode for a channel (everyone/moderator/admin).
#[frb]
pub fn set_channel_visibility(server_id: String, channel_id: String, visibility: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetChannelVisibility {
            server_id,
            channel_id,
            visibility,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Set the posting mode for a channel (everyone/moderator/admin).
#[frb]
pub fn set_channel_posting(server_id: String, channel_id: String, posting: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetChannelPosting {
            server_id,
            channel_id,
            posting,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Ban a member from the server. Prevents rejoin.
#[frb]
pub fn ban_member(server_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::BanMember {
            server_id,
            peer_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Unban a member, allowing them to rejoin.
#[frb]
pub fn unban_member(server_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::UnbanMember {
            server_id,
            peer_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get the list of banned peer IDs for a server.
#[frb]
pub fn get_banned_members(server_id: String) -> Result<Vec<String>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    Ok(state.banned_list())
}

/// Mute a member server-wide (read-only: they can't post in any channel).
/// `duration_secs <= 0` = permanent mute; otherwise the mute expires
/// `duration_secs` from now.
#[frb]
pub fn mute_member(server_id: String, peer_id: String, duration_secs: i64) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let expires_at = if duration_secs <= 0 {
        u64::MAX
    } else {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        now_ms.saturating_add(duration_secs as u64 * 1000)
    };

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::MuteMember {
            server_id,
            peer_id,
            expires_at,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Unmute a member.
#[frb]
pub fn unmute_member(server_id: String, peer_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::UnmuteMember {
            server_id,
            peer_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get the currently active mutes for a server.
#[frb]
pub fn get_muted_members(server_id: String) -> Result<Vec<MutedMemberFfi>, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    Ok(state
        .muted_list(now_ms)
        .into_iter()
        .map(|(peer_id, expires_at)| MutedMemberFfi {
            peer_id,
            permanent: expires_at == u64::MAX,
            expires_at_ms: if expires_at == u64::MAX { 0 } else { expires_at as i64 },
        })
        .collect())
}

/// Set a channel's slow-mode interval in seconds (0 = off). Moderator+ exempt.
#[frb]
pub fn set_channel_slow_mode(server_id: String, channel_id: String, seconds: u32) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetChannelSlowMode {
            server_id,
            channel_id,
            seconds,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Toggle a channel's media-only mode (only images/GIFs/videos may be posted).
#[frb]
pub fn set_channel_media_only(server_id: String, channel_id: String, media_only: bool) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetChannelMediaOnly {
            server_id,
            channel_id,
            media_only,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Mark a channel NSFW, or lift the mark (#137): every member's devices hide it until
/// that person turns on "Show NSFW channels" there. MANAGE_CHANNELS, as media-only.
#[frb]
pub fn set_channel_nsfw(server_id: String, channel_id: String, nsfw: bool) -> Result<(), String> {
    super::network::send_node_command(node::NodeCommand::SetChannelNsfw { server_id, channel_id, nsfw })
}

/// The held state of `server_id`, read from the store; `None` for one we do not hold.
fn stored_state(server_id: &str) -> Result<Option<crate::crdt::server_state::ServerState>, String> {
    let store = super::storage::get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let json = guard.as_ref().ok_or("Message store is not open")?.load_server_state(server_id)?;
    json.map(|j| serde_json::from_str(&j).map_err(|e| format!("Failed to read the server: {e}"))).transpose()
}

/// The server's AFK voice room (#109): whoever is away `minutes` in another voice room of
/// the server goes there by its own app.
#[derive(Debug, Clone, PartialEq)]
pub struct AfkVoiceFfi {
    pub channel_id: String,
    pub minutes: u32,
}

/// Name the server's AFK voice room, or none with an empty `channel_id` and 0 minutes.
/// MANAGE_CHANNELS; 5, 15, 30 or 60 minutes.
#[frb]
pub fn set_server_afk_voice(server_id: String, channel_id: String, minutes: u32) -> Result<(), String> {
    super::network::send_node_command(node::NodeCommand::SetServerAfkVoice { server_id, channel_id, minutes })
}

#[frb]
pub fn server_afk_voice(server_id: String) -> Result<Option<AfkVoiceFfi>, String> {
    Ok(stored_state(&server_id)?.and_then(|s| s.afk_voice()).map(|(channel_id, minutes)| AfkVoiceFfi { channel_id, minutes }))
}

/// The voice rooms we may move `device`, seated in `from`, to: none when we may not move
/// its person at all. A room this device hides is not named.
#[frb]
pub fn voice_move_rooms(server_id: String, from: String, device: String) -> Result<Vec<String>, String> {
    let Some(state) = stored_state(&server_id)? else { return Ok(Vec::new()) };
    let Some(me) = crate::identity::load_existing_identity().ok().flatten().map(|id| id.keypair.peer_id()) else { return Ok(Vec::new()) };
    let hidden = super::age_gate::nsfw_hidden_channels(Some(server_id))?;
    let mut rooms: Vec<String> = state
        .channels
        .keys()
        .filter(|to| !hidden.contains(to))
        .filter(|to| crate::node::voice_move::offer_refusal(&state, &me, &device, &from, to).is_none())
        .cloned()
        .collect();
    rooms.sort_unstable();
    Ok(rooms)
}

/// Set a voice channel's text chat (#107): `mode` is "server" (follow the
/// server's setting), "on" or "off".
#[frb]
pub fn set_channel_voice_chat(server_id: String, channel_id: String, mode: String) -> Result<(), String> {
    use crate::crdt::server_state::VoiceChat;
    let mode = match mode.as_str() {
        "server" => VoiceChat::Server,
        "on" => VoiceChat::On,
        "off" => VoiceChat::Off,
        _ => return Err(format!("Unknown voice chat mode {mode}")),
    };
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetChannelVoiceChat { server_id, channel_id, mode }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Change the permissions bitmask for a role. Owner-only.
#[frb]
pub fn change_role_permissions(server_id: String, role: String, permissions: u32) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::ChangeRolePermissions {
            server_id,
            role,
            permissions,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get the permissions bitmask for a role (custom or default).
#[frb]
pub fn get_role_permissions(server_id: String, role: String) -> Result<u32, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    Ok(state.get_role_permissions(&role))
}

/// Default permissions bitmask for a role name, the single source of truth for the
/// Dart Roles UIs. Pure function: "owner" gets ALL, unknown strings fall back to
/// Member.
#[frb(sync)]
pub fn default_role_permissions(role: String) -> u32 {
    crate::crdt::operations::MemberRole::from_str(&role).default_permissions()
}

/// Leave a server. The local user is removed from the server.
/// The owner cannot leave, only delete the server.
#[frb]
pub fn leave_server(server_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::LeaveServer {
            server_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Set the local user's storage pledge for a server (in bytes).
#[frb]
pub fn set_storage_pledge(server_id: String, pledge_bytes: u64) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::SetStoragePledge {
            server_id,
            pledge_bytes,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Get storage stats for a server (pledges from CRDT state, usage from vault_shards table).
#[frb]
pub fn get_storage_stats(server_id: String) -> Result<StorageStatsFfi, String> {
    let store_guard = super::storage::get_store().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let store = store_guard.as_ref().ok_or("Message store is not open")?;
    let state_json = store
        .load_server_state(&server_id)?
        .ok_or(format!("Server {server_id} not found"))?;

    let state =
        serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
            .map_err(|e| format!("Failed to parse server state: {e}"))?;

    let peer_id = super::storage::get_peer_id()?;
    let total_pledged_bytes = state.total_pledged_bytes();
    let my_pledge_bytes = state.get_storage_pledge(peer_id);
    let member_count = state.members.len() as u32;
    let min_pledge_mb = state.min_pledge_mb();

    let hollow_dir = crate::identity::data_dir()?;
    let db_path = hollow_dir.join("messages.db").to_str().ok_or("Invalid path")?.to_string();
    let passphrase = super::storage::derive_db_key_public()?;
    let vault_dir = hollow_dir.join("vault");
    let (server_total, my_local) = if let Ok(content_store) =
        crate::vault::content_store::ContentStore::open(&db_path, &passphrase, &vault_dir)
    {
        let manifest_total = content_store.total_manifest_size(&server_id).unwrap_or(0);
        let local_shards = content_store.total_storage_used(&server_id).unwrap_or(0);
        (manifest_total, local_shards)
    } else {
        (0, 0)
    };

    let file_used = store.total_file_storage_for_server(&server_id).unwrap_or(0);
    let msg_used = store.total_message_storage_for_server(&server_id).unwrap_or(0);

    // Manifest total when the vault has data, otherwise the P2P file total, so nothing
    // is double-counted. Message text is always added on top.
    let files_total = if server_total > 0 { server_total } else { file_used };
    let total_server = files_total.saturating_add(msg_used);

    Ok(StorageStatsFfi {
        total_pledged_bytes,
        total_used_bytes: total_server,
        my_pledge_bytes,
        my_used_bytes: my_local + file_used + msg_used,
        member_count,
        min_pledge_mb,
    })
}

/// Get vault file statuses for a server — shows which erasure-coded files
/// exist, how many shards are held locally, and whether each is reconstructable.
/// Used by the Archive tab's shard status indicator (Evidence Recovery).
#[frb]
pub fn get_vault_file_statuses(server_id: String) -> Result<Vec<VaultFileStatusFfi>, String> {
    let hollow_dir = crate::identity::data_dir()?;
    let db_path = hollow_dir.join("messages.db").to_str().ok_or("Invalid path")?.to_string();
    let passphrase = super::storage::derive_db_key_public()?;
    let vault_dir = hollow_dir.join("vault");
    let content_store =
        crate::vault::content_store::ContentStore::open(&db_path, &passphrase, &vault_dir)
            .map_err(|e| format!("Failed to open content store: {e}"))?;

    let manifests = content_store
        .list_manifests(&server_id)
        .unwrap_or_default();

    let mut result = Vec::new();
    for manifest in manifests {
        // Skip full-replication files (k=0, m=0) — those are fully P2P replicated.
        if manifest.k == 0 && manifest.m == 0 {
            continue;
        }
        let local_shards = content_store
            .list_content_shards(&server_id, &manifest.content_id)
            .unwrap_or_default();
        let local_count = local_shards.len() as u16;

        result.push(VaultFileStatusFfi {
            content_id: manifest.content_id,
            file_name: manifest.file_name,
            original_size: manifest.original_size,
            k: manifest.k,
            m: manifest.m,
            local_shard_count: local_count,
            is_reconstructable: local_count >= manifest.k,
            channel_id: manifest.channel_id,
            created_at: manifest.created_at,
        });
    }

    Ok(result)
}

// ── Recovery pool commands (Evidence Recovery) ──────────────────

/// Initiate a recovery pool for a server. Generates a random token,
/// joins the WSS relay room, and returns the invite link.
#[frb]
pub fn initiate_recovery_pool(server_id: String) -> Result<String, String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    // The token is the pool's key and the relay sees a hash of it, so it must not
    // be guessable offline.
    let mut token_bytes = [0u8; 32];
    getrandom::fill(&mut token_bytes)
        .map_err(|e| format!("Failed to generate token: {e}"))?;
    let token = hex::encode(token_bytes);

    let invite_link = format!("hollow://recovery?server={}&token={}", server_id, token);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::InitiateRecoveryPool {
            server_id,
            token,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(invite_link)
}

/// Join an existing recovery pool via invite link.
/// Link format: `hollow://recovery?server={server_id}&token={token}`
#[frb]
pub fn join_recovery_pool(invite_link: String) -> Result<(), String> {
    let server_id = invite_link
        .split("server=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .ok_or("Invalid invite link: missing server")?
        .to_string();
    let token = invite_link
        .split("token=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .ok_or("Invalid invite link: missing token")?
        .to_string();

    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::JoinRecoveryPool {
            server_id,
            token,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Stop an active recovery pool.
#[frb]
pub fn stop_recovery_pool(server_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::StopRecoveryPool {
            server_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// Delete vault content from a server (admin-only, requires MANAGE_SERVER).
/// Broadcasts ShardDelete to all connected members and removes local shards.
#[frb]
pub fn delete_vault_content(server_id: String, content_id: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::DeleteVaultContent {
            server_id,
            content_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(())
}

/// How long a caller waits to hear how its upload ended.
const VAULT_UPLOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Upload a file to the vault. Encrypts with AES-256-GCM, computes content_id,
/// then sends to swarm for erasure coding + distribution + manifest broadcast.
/// Returns the content_id once the upload left this device: a video's post, which
/// names it, goes out only after that.
#[frb]
pub fn vault_upload_file(
    server_id: String,
    channel_id: String,
    file_path: String,
    message_id: String,
) -> Result<String, String> {
    // Nothing carries a file past the send limit, so one is never read (HOL-SEC-270).
    let limit = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE;
    if let Some(len) = crate::node::file_handler::file_over_limit(std::path::Path::new(&file_path), limit) {
        return Err(format!("File too large ({len} bytes, {}MB limit)", limit / 1024 / 1024));
    }
    // The vault keeps the ORIGINAL photo, not the converted one, so it is
    // cleaned of its metadata here (C-FILES-03).
    let file_data = crate::node::media_strip::read_for_send(std::path::Path::new(&file_path))?;
    let original_size = file_data.len() as u64;
    if original_size > limit {
        return Err(format!("File too large ({}MB limit)", limit / 1024 / 1024));
    }

    let path = std::path::Path::new(&file_path);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mime_type = crate::vault::pipeline::mime_from_ext(&ext);

    let encrypted = crate::vault::pipeline::aes_encrypt(&file_data)
        .map_err(|e| format!("Encryption failed: {e}"))?;

    let content_id = crate::vault::content_store::content_id(&encrypted.ciphertext);

    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let (ended, end) = tokio::sync::oneshot::channel();
    let rt = get_runtime();
    rt.block_on(
        cmd_tx
            .send(node::NodeCommand::VaultUploadFile(Box::new(node::VaultUploadFilePayload {
                server_id,
                channel_id,
                file_name,
                mime_type,
                message_id,
                ciphertext: encrypted.ciphertext,
                aes_key: encrypted.key.to_vec(),
                aes_nonce: encrypted.nonce.to_vec(),
                original_size,
                content_id: content_id.clone(),
                ended: Some(ended),
            }))),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    rt.block_on(async move { tokio::time::timeout(VAULT_UPLOAD_WAIT, end).await })
        .map_err(|_| "The upload took too long".to_string())?
        .map_err(|_| "Node is not running".to_string())??;
    Ok(content_id)
}

/// Download a vault file. Checks local cache first, then attempts local reconstruction.
/// Returns the disk path if the file is available locally (cache hit or reconstructable
/// from local shards). Returns empty string if async network fetch is needed (Dart
/// watches VaultDownloadComplete event for the disk_path).
#[frb]
pub fn vault_download_file(server_id: String, content_id: String) -> Result<String, String> {
    let hollow_dir = crate::identity::data_dir()?;
    let db_path = hollow_dir.join("messages.db").to_str().ok_or("Invalid path")?.to_string();
    let passphrase = super::storage::derive_db_key_public()?;
    let vault_dir = hollow_dir.join("vault");

    // What we sent plays from the copy we keep.
    if let Some(path) = own_file_kept(&content_id) {
        return Ok(path.to_string_lossy().to_string());
    }
    if let Ok(cs) = crate::vault::content_store::ContentStore::open(&db_path, &passphrase, &vault_dir) {
        if let Ok(Some(manifest)) = cs.load_manifest(&content_id) {
            let ext = crate::vault::pipeline::ext_from_filename(&manifest.file_name);
            // The cache is keyed by content alone: it stands only while every card linked
            // to the content commits to it, else the node judges (and unlinks) first.
            if let Some(cached_path) = crate::vault::pipeline::check_cache(&content_id, &ext) {
                if cache_stands(&content_id, &cached_path) {
                    crate::node::media_budget::note_view(&cached_path);
                    return Ok(cached_path.to_string_lossy().to_string());
                }
            }
        }
    }

    // Not in cache: the swarm reconstructs it.
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);

    let rt = get_runtime();
    rt.block_on(
        cmd_tx.send(node::NodeCommand::VaultDownloadFile {
            server_id,
            content_id,
        }),
    )
    .map_err(|e| format!("Failed to send command: {e}"))?;

    Ok(String::new()) // Async — Dart watches VaultDownloadComplete event
}

fn own_file_kept(content_id: &str) -> Option<std::path::PathBuf> {
    let us = super::network::get_local_peer_id()?;
    let store = super::storage::get_store();
    let guard = store.lock().ok()?;
    crate::node::vault_ops::own_whole_file(guard.as_ref()?, content_id, &us)
}

fn cache_stands(content_id: &str, path: &std::path::Path) -> bool {
    let Ok(plaintext) = crate::node::at_rest::read_all(path) else { return false };
    let store = super::storage::get_store();
    let Ok(guard) = store.lock() else { return false };
    guard.as_ref().is_some_and(|ms| cached_vault_file_stands(ms, content_id, &plaintext))
}

/// Whether every card linked to vault content `content_id` accepts its cached `plaintext`
/// (judged without unlinking: the node does that on the slow path).
pub(crate) fn cached_vault_file_stands(store: &crate::storage::MessageStore, content_id: &str, plaintext: &[u8]) -> bool {
    crate::node::file_commit::vault_plaintext_judged(store, content_id, plaintext, None, false) == Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #174: a deleted access label no longer counts on the channel. The gate
    /// keeps the dead id (access unchanged: Admin+ only), so Dart is told the
    /// live labels and, with none left, the Admin+ tier the gate falls back to.
    #[test]
    fn i174_a_deleted_label_leaves_the_channels_label_count() {
        use crate::crdt::server_state::{ChannelPosting, ChannelVisibility, LabelInfo, ServerState};
        let mut st = ServerState::new("s174".into(), "S".into(), "owner".into());
        st.labels.insert(
            "live".into(),
            LabelInfo { label_id: "live".into(), name: "Live".into(), color: String::new(), access: true },
        );
        let ch_id = st.channels.keys().next().expect("the seeded channel").clone();
        {
            let ch = st.channels.get_mut(&ch_id).unwrap();
            ch.visibility = ChannelVisibility::AdminPlus;
            ch.visibility_labels = vec!["gone".into(), "live".into()];
            ch.posting = ChannelPosting::Everyone;
            ch.posting_labels = vec!["gone".into()];
        }
        let ffi = channels_from_state(&st, false, &[]);
        let ch = ffi.iter().find(|c| c.channel_id == ch_id).unwrap();
        assert_eq!(ch.visibility_labels, vec!["live".to_string()], "only the label that exists counts");
        assert_eq!(ch.visibility, "admin");
        assert!(ch.posting_labels.is_empty(), "a gate of deleted labels counts none");
        assert_eq!(ch.posting, "admin", "and reads as the Admin+ gate it still is, never Everyone");
        // Access itself is untouched: the stored gate keeps the dead id.
        assert_eq!(st.channels[&ch_id].posting_labels, vec!["gone".to_string()]);
    }

    /// #174 (review F7): a gate of deleted labels reads "admin" even when the tier
    /// stamp under it says Everyone (a concurrent tier op from another admin): the
    /// gate, not the stamp, is what the predicate enforces.
    #[test]
    fn i174_a_dead_gate_over_an_everyone_stamp_reads_admin() {
        use crate::crdt::server_state::{ChannelPosting, ChannelVisibility, ServerState};
        let mut st = ServerState::new("s174b".into(), "S".into(), "owner".into());
        let ch_id = st.channels.keys().next().expect("the seeded channel").clone();
        {
            let ch = st.channels.get_mut(&ch_id).unwrap();
            ch.visibility = ChannelVisibility::Everyone;
            ch.visibility_labels = vec!["gone".into()];
            ch.posting = ChannelPosting::Everyone;
        }
        let ffi = channels_from_state(&st, false, &[]);
        let ch = ffi.iter().find(|c| c.channel_id == ch_id).unwrap();
        assert!(ch.visibility_labels.is_empty());
        assert_eq!(ch.visibility, "admin", "a dead visibility gate is Admin+ only, never Everyone");
        assert_eq!(ch.posting, "everyone", "an axis with no gate keeps its stamp");
    }

    /// HOL-SEC-286: an owner's notice that the restore dropped us closes every composer,
    /// whatever our role says.
    #[test]
    fn a_notice_that_we_were_dropped_posts_nowhere() {
        let owner = "12D3KooWOwnerOwnerOwnerOwnerOwnerOwnerOwnerOwnerOwn".to_string();
        let st = crate::crdt::server_state::ServerState::new("a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d0".into(), "s".into(), owner.clone());
        assert!(channels_for(&st, Some(owner.clone()), false, &[]).iter().any(|c| c.me_can_post), "precondition: the owner posts");
        assert!(channels_for(&st, Some(owner), true, &[]).iter().all(|c| !c.me_can_post), "told we were dropped, we still post");
    }

    /// #137: a channel this device hides is neither seen nor posted in, and says so only to
    /// somebody with access to it. `hidden` is the device's verdict, never the mark alone.
    #[test]
    fn nsfwch_a_hidden_channel_is_not_seen_and_only_counted_with_access() {
        use crate::crdt::server_state::{ChannelVisibility, MemberInfo, ServerState};
        let mut st = ServerState::new("a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d0".into(), "s".into(), "owner".into());
        st.members.insert("me".into(), MemberInfo { peer_id: "me".into(), display_name: "me".into() });
        let base = st.channels.values().next().unwrap().clone();
        for (c, visibility) in [("adult", ChannelVisibility::Everyone), ("staff", ChannelVisibility::AdminPlus)] {
            st.channels.insert(c.into(), crate::crdt::server_state::ChannelInfo { channel_id: c.into(), visibility, ..base.clone() });
            let mark = crate::crdt::admin_lww::AdminLwwReg::new("true".into(), crate::crdt::hlc::HlcTimestamp::zero(""), 0);
            st.settings.insert(crate::crdt::limits::nsfw_key(c), mark);
        }
        let flags = |hidden: &[String], id: &str| {
            let c = channels_for(&st, Some("me".into()), false, hidden).into_iter().find(|c| c.channel_id == id).unwrap();
            (c.me_can_see, c.me_can_post, c.nsfw, c.nsfw_hidden)
        };
        let all = ["adult".to_string(), "staff".to_string()];
        assert_eq!(flags(&all, "adult"), (false, false, true, true));
        assert_eq!(flags(&all, "staff"), (false, false, true, false), "a hidden count gave away a channel we may not see");
        assert_eq!(flags(&all, &base.channel_id), (true, true, false, false), "control");
        assert_eq!(flags(&[], "adult"), (true, true, true, false), "shown here: seen, and still marked");
    }

    /// The invite card of a joined server counts only the channels this device shows.
    #[test]
    fn nsfwch_the_card_counts_no_hidden_channel() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = crate::storage::MessageStore::open(tmp.path().join("srv.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let (mut st, me) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        for payload in [
            crate::crdt::operations::CrdtPayload::ChannelAdded { channel_id: "adult".into(), name: "adult".into(), category: None, channel_type: "text".into() },
            crate::crdt::operations::CrdtPayload::ChannelNsfwChanged { channel_id: "adult".into(), nsfw: true },
        ] {
            let op = st.create_op(payload);
            st.apply_op(&op).unwrap();
        }
        store.save_server_state("srv", &serde_json::to_string(&st).unwrap()).unwrap();
        let count = || joined_servers_in(&store, Some(me.clone()), None).unwrap()[0].channel_count;
        assert_eq!(count(), 1);
        store.save_setting(crate::node::age_gate::SHOW_CHANNELS_KEY, "true").unwrap();
        assert_eq!(count(), 2);
    }

    /// A phone with the gate closed lists no age-restricted server and none it has not
    /// caught up on; Archive and every other Dart reader see the same list.
    #[test]
    fn agegate_server_ffi_marks_hidden_only_where_closed() {
        use crate::node::age_gate::{set_test_platform, Platform};
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("srv.db").to_string_lossy().into_owned();
        let store = crate::storage::MessageStore::open(&path, &"ab".repeat(32)).unwrap();
        store.save_setting("age_settled_init", "1").unwrap();
        store.save_setting("age_settled:clean", "1").unwrap();
        store.save_setting("age_settled:adult", "1").unwrap();
        for (sid, nsfw) in [("clean", false), ("adult", true), ("unknown", false)] {
            let mut st = crate::crdt::server_state::ServerState::new(sid.into(), sid.into(), "me".into());
            if nsfw {
                st.settings.insert(
                    "is_nsfw".into(),
                    crate::crdt::admin_lww::AdminLwwReg::new("true".into(), crate::crdt::hlc::HlcTimestamp::zero(""), 0),
                );
            }
            store.save_server_state(sid, &serde_json::to_string(&st).unwrap()).unwrap();
        }
        let ids = |p: Platform| {
            set_test_platform(Some(p));
            let mut v: Vec<(String, bool)> =
                joined_servers_in(&store, None, None).unwrap().into_iter().map(|s| (s.server_id, s.is_nsfw)).collect();
            set_test_platform(None);
            v.sort();
            v
        };
        assert_eq!(ids(Platform::Ios), vec![("clean".to_string(), false)]);
        assert_eq!(ids(Platform::Android), vec![("clean".to_string(), false)]);
        assert_eq!(ids(Platform::Desktop).len(), 3);
        assert!(ids(Platform::Desktop).contains(&("adult".to_string(), true)));
    }

    /// R-CR-19 residual, the stored read (startup, node down): a member the settling
    /// dropped is listed held out while its stored hold shows it held a seat; a pending join of ours hides it as before, a removal
    /// the recovery may undo keeps it an ordinary member, and the node's live verdict wins.
    #[test]
    fn the_stored_list_marks_only_a_settled_drop_held_out() {
        use crate::crdt::hold::tests::{hears_of_recovery, member_of, world, MEMBER, MEMBER_PHONE};
        use crate::crdt::testkeys::keys;
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("held.db").to_string_lossy().into_owned();
        let store = crate::storage::MessageStore::open(&path, &"ab".repeat(32)).unwrap();
        let mut holding = member_of(&world(), MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut holding);
        let mut shell = (**holding.recovery.as_ref().expect("the hold")).clone();
        shell.shell = Some(keys(crate::crdt::hold::tests::OWNER).1);
        let row = shell.to_json().expect("the floor_pending row");
        let hold_row = holding.recovery.as_ref().and_then(|r| r.to_json()).expect("the open hold's row");
        let sid = holding.server_id.clone();
        store.save_server_state(&sid, &serde_json::to_string(&holding).unwrap()).unwrap();
        let me = Some(keys(MEMBER).1);
        let listed = |live: Option<HashMap<String, OwnListing>>| -> Vec<(String, bool)> {
            joined_servers_in(&store, me.clone(), live).unwrap().into_iter().map(|s| (s.server_id, s.held_out)).collect()
        };
        assert_eq!(listed(None), Vec::new(), "no stored row says we held a seat here");
        let delta = |recovery| crate::crdt::fold::OpDelta {
            server_id: sid.clone(), rows: Vec::new(), dropped: Vec::new(), base: None,
            seen_keep: None, own_since: Vec::new(), recovery,
        };
        store.persist_op_delta(&delta(Some(Some(hold_row.clone())))).unwrap();
        assert_eq!(listed(None), vec![(sid.clone(), false)], "the settled drop, its hold open: named");
        let restoring = |store: &crate::storage::MessageStore| joined_servers_in(store, me.clone(), None).unwrap().into_iter().map(|s| s.restoring).collect::<Vec<_>>();
        assert_eq!(restoring(&store), vec![true], "HOL-SEC-286: it waits as restoring until the owner says");
        let trigger = holding.recovery.as_ref().map(|r| r.trigger_ms).unwrap();
        crate::node::settled_out::store_row_for_test(&store, &sid, trigger + 1);
        assert_eq!(listed(None), vec![(sid.clone(), false)], "a notice bound to another hold marks nothing");
        crate::node::settled_out::store_row_for_test(&store, &sid, trigger);
        assert_eq!(listed(None), vec![(sid.clone(), true)], "the owner's notice for this hold: held out");
        crate::node::settled_out::store_row_for_test(&store, &sid, trigger + 1);
        store.persist_op_delta(&delta(Some(Some(row)))).unwrap();
        assert_eq!(listed(None), vec![(sid.clone(), false)], "a removal the recovery may undo keeps its own banner");
        store.persist_op_delta(&delta(Some(None))).unwrap();
        let live = |l| Some([(sid.clone(), l)].into_iter().collect());
        assert_eq!(listed(live(OwnListing::Member)), vec![(sid.clone(), false)], "the live fold decides");
        assert_eq!(listed(live(OwnListing::Hidden)), Vec::new());
        assert_eq!(listed(live(OwnListing::HeldOut)), vec![(sid.clone(), true)]);
        assert_eq!(listed(Some(HashMap::new())), Vec::new(), "a row the running loop dropped (its delete not committed yet)");
        store.persist_op_delta(&delta(Some(Some(hold_row)))).unwrap();
        store.upsert_pending_join(&crate::storage::messages::PendingJoinRow {
            server_id: sid.clone(), requested_at: 1, nsfw_confirmed: false, twitch_proof_json: None,
            state: "pending".into(), reason: String::new(), last_deposited_at: 0, created_at: 1,
            key_package: None, owner_pin: None, join_key: None, reply_secret: None, left_at: 0,
            next_ask_at: 0, wait_step: 0,
        }).unwrap();
        assert_eq!(listed(None), Vec::new(), "a join of ours pending: its tile stands in");
        assert_eq!(joined_servers_in(&store, None, None).unwrap().len(), 1, "a locked identity judges nothing");
    }

    /// A join refuses an id no server has before it reaches the node.
    #[test]
    fn a_join_needs_a_server_id() {
        let sid = "ab".repeat(20);
        let refused = Err(NOT_A_SERVER_ID.to_string());
        for bad in [format!("{sid}#c"), format!("conf:{sid}"), sid.to_uppercase()] {
            assert_eq!(join_server(bad.clone(), None, false, None, None), refused, "{bad}");
        }
        assert_ne!(join_server(sid.clone(), None, false, None, None), refused, "a server id gets past it");
    }

    /// HOL-SEC-270: the vault takes nothing over the send limit, judged before the file
    /// is read (an unreadable file over it says "too large", never a read error).
    #[test]
    fn vault_upload_refuses_a_file_over_the_send_limit() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let limit = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE;
        let big = tmp.path().join("big.bin");
        std::fs::File::create(&big).unwrap().set_len(limit + 1).unwrap();
        let upload = |p: &std::path::Path| vault_upload_file("srv".into(), "ch".into(), p.to_string_lossy().into_owned(), "mid".into());
        let refused = upload(&big).expect_err("a file over the limit was taken");
        assert!(refused.contains("too large"), "{refused}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o000)).unwrap();
            let refused = upload(&big).expect_err("an unreadable file over the limit was taken");
            std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(refused.contains("too large"), "the file was read before its size was judged: {refused}");
        }
    }
}
