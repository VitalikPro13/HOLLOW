use std::collections::HashMap;

use base64::Engine;
use tokio::sync::mpsc;

use crate::crdt::server_state::ServerState;
use crate::crypto::MlsManager;
use super::crypto_handler::{
    persist_crypto_state, send_encrypted_text_to_peer, send_mls_broadcast,
    send_message_to_peer, send_message_to_peer_in_room,
};
use super::types::*;

// -- Async friending (a stranger who is offline, requested by someone who may
//    also be offline) ------------------------------------------------------

/// Plaintext of the ONE Olm pre-key message the accepter sends so the requester
/// ends up with an inbound session having never been online at the same moment.
/// A leading NUL keeps it out of anything a person can type, and the `Encrypted`
/// receive arm matches it BEFORE the `MessageEnvelope` parse, so it never reaches
/// the legacy raw-text fallback that would render it as a bubble.
pub(crate) const FRIEND_HANDSHAKE_SENTINEL: &str = "\u{0}hollow-friend-handshake";

/// Ceiling on outstanding pending-OUTGOING friend requests.
///
/// Each one holds a minted one-time key whose private half lives in the Olm
/// account, and that account keeps a bounded number of them. Minting without a
/// ceiling silently rotates the oldest out from under bundles already sitting in
/// a relay mailbox, so a carried bundle would verify and then build a session the
/// requester could not decrypt. Refusing at the cap is the honest failure.
pub(crate) const MAX_OUTSTANDING_FRIEND_REQUESTS: usize = 32;

/// Incoming friend requests awaiting an answer, every requester together (HOL-SEC-192).
pub(crate) const MAX_INCOMING_FRIEND_REQUESTS: usize = 64;

/// The share of [`MAX_INCOMING_FRIEND_REQUESTS`] that requesters sharing no server with
/// us may hold: identities are free, so a flood of minted strangers never crowds out a
/// co-member's request.
pub(crate) const MAX_STRANGER_FRIEND_REQUESTS: usize = 32;

/// Whether a friend request from `master`, sent by `device` and made at `requested_at`,
/// may leave anything behind: its roster, bundle, card or row. A requester we already
/// hold a row for (our own request to them included) always may, but asking again past
/// our decline is a new request; a new one only while its share of the pending incoming
/// requests has room. A full share refuses the newcomer: every requester weighs one row,
/// and the relay's mailbox hands the request back on our next inbox join.
pub(crate) fn incoming_request_room(
    store: &crate::storage::MessageStore,
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    master: &str,
    device: &str,
    requested_at: i64,
) -> RequestRoom {
    for id in [master, device] {
        match store.get_friend_row(id) {
            Ok(Some((status, _, stored))) if status != "declined" || requested_at <= stored => return RequestRoom::Held,
            Ok(_) => {}
            Err(_) => return RequestRoom::Unread,
        }
    }
    let Ok(pending) = store.load_friends(Some("pending")) else { return RequestRoom::Unread };
    let incoming: Vec<String> = pending
        .into_iter()
        .filter(|(_, _, direction, _, _)| direction == "incoming")
        .map(|(peer, ..)| peer)
        .collect();
    if incoming.len() >= MAX_INCOMING_FRIEND_REQUESTS {
        return RequestRoom::Full(RoomRefusal { incoming, strangers: None });
    }
    let shares = |id: &str| shares_a_server(server_states, local_master, id);
    let stranger = !shares(master);
    if !stranger {
        return RequestRoom::Room { stranger };
    }
    let mut strangers: Vec<String> = incoming.iter().filter(|id| !shares(id)).cloned().collect();
    if strangers.len() < MAX_STRANGER_FRIEND_REQUESTS {
        return RequestRoom::Room { stranger };
    }
    // Rows we already hold, never the requester refused: it has none (else `Held`).
    strangers.retain(|id| id != master && id != device);
    strangers.truncate(MAX_STRANGER_FRIEND_REQUESTS);
    RequestRoom::Full(RoomRefusal { incoming, strangers: Some(strangers) })
}

/// The verdict of [`incoming_request_room`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequestRoom {
    /// A requester we hold a row for asks again.
    Held,
    /// A new request fits its share; `stranger`: the strangers' share.
    Room { stranger: bool },
    /// The requester's share is full.
    Full(RoomRefusal),
    /// The store could not be read: refused, and not counted as waiting.
    Unread,
}

/// What a full share looked like when it refused a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomRefusal {
    /// The pending incoming requests held.
    pub(crate) incoming: Vec<String>,
    /// When only the strangers' share refused: the strangers among them (at most the share).
    pub(crate) strangers: Option<Vec<String>>,
}

/// Requests a full share refused since it last had room. RAM only, and never who: the
/// Requests list says more are waiting, and nothing a flood sends is kept.
struct WaitingForRoom {
    /// Refused by the total; they wait while `pending_at` incoming requests are held.
    total: u32,
    pending_at: usize,
    /// Refused by the strangers' share; they wait while every one of `strangers` (our
    /// own rows, at most the share) is still a pending incoming request.
    stranger: u32,
    strangers: Vec<String>,
    /// Bumped by every refusal and never reset: a reader judging a store it read before
    /// a refusal leaves that refusal alone.
    generation: u64,
    /// The latest refusal, unix ms: the relay's mailbox copy lasts [`MAILBOX_KEEP_MS`].
    latest_ms: i64,
}

impl WaitingForRoom {
    const NONE: WaitingForRoom =
        WaitingForRoom { total: 0, pending_at: 0, stranger: 0, strangers: Vec::new(), generation: 0, latest_ms: 0 };

    fn count(&self) -> u32 {
        self.total.saturating_add(self.stranger).min(MAX_WAITING_COUNT)
    }

    fn forget(&mut self) {
        *self = WaitingForRoom { generation: self.generation, ..WaitingForRoom::NONE };
    }

    fn forget_total(&mut self) {
        self.total = 0;
        self.pending_at = 0;
    }

    fn forget_strangers(&mut self) {
        self.stranger = 0;
        self.strangers.clear();
    }

    /// Forgets what a share that drained since refused, and everything once the relay's
    /// mailbox copy of the latest refusal has expired: those requests were handed back,
    /// are still to come or are gone, and count again when refused again.
    fn settle(&mut self, incoming: &[String], now_ms: i64) {
        if now_ms.saturating_sub(self.latest_ms) >= MAILBOX_KEEP_MS {
            self.forget();
        }
        if incoming.len() < self.pending_at {
            self.forget_total();
        }
        if self.strangers.iter().any(|id| !incoming.contains(id)) {
            self.forget_strangers();
        }
    }
}

/// Where the count stops: the list only says whether any wait.
const MAX_WAITING_COUNT: u32 = 9_999;

/// How long the relay keeps a deposit in an identity's mailbox: mirrors
/// `OFFLINE_BUFFER_TTL_SECS` (relay-uws/src/state.h), which master-keyed deposits ride.
const MAILBOX_KEEP_MS: i64 = 86_400_000;

fn waiting_for_room() -> std::sync::MutexGuard<'static, WaitingForRoom> {
    static WAITING: std::sync::Mutex<WaitingForRoom> = std::sync::Mutex::new(WaitingForRoom::NONE);
    WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Counts a request a full share refused at `now_ms`. True when none waited before, so
/// the list is told once.
pub(crate) fn note_refused_for_room(refusal: &RoomRefusal, now_ms: i64) -> bool {
    let mut w = waiting_for_room();
    w.settle(&refusal.incoming, now_ms);
    let before = w.count();
    w.generation = w.generation.wrapping_add(1);
    w.latest_ms = now_ms;
    match &refusal.strangers {
        Some(strangers) => {
            w.stranger = w.stranger.saturating_add(1);
            w.strangers.clone_from(strangers);
        }
        None => {
            w.total = w.total.saturating_add(1);
            w.pending_at = refusal.incoming.len();
        }
    }
    before == 0
}

/// A new request landed, so its share had room: what that share refused before was
/// handed back or counts again when refused again. A co-member's request says nothing
/// of the strangers' share.
fn note_admitted_by_room(stranger: bool) {
    let mut w = waiting_for_room();
    if stranger {
        w.forget();
    } else {
        w.forget_total();
    }
}

/// [`incoming_request_room`] with the waiting count kept to match: a request that lands
/// shows its share had room, one a full share refuses is counted. The flag: the list
/// should hear that requests now wait.
pub(crate) fn judge_incoming_request(
    store: &crate::storage::MessageStore,
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    master: &str,
    device: &str,
    requested_at: i64,
    now_ms: i64,
) -> (RequestRoom, bool) {
    let room = incoming_request_room(store, server_states, local_master, master, device, requested_at);
    let tell = match &room {
        RequestRoom::Room { stranger } => {
            note_admitted_by_room(*stranger);
            false
        }
        RequestRoom::Full(refusal) => note_refused_for_room(refusal, now_ms),
        RequestRoom::Held | RequestRoom::Unread => false,
    };
    (room, tell)
}

/// Where the refusals stand, noted before a reader looks at the store.
pub(crate) fn waiting_generation() -> u64 {
    waiting_for_room().generation
}

/// The requests refused for room that still wait, judged against `incoming` (the pending
/// incoming requests a store read showed) at `now_ms`. A refusal since `generation` was
/// noted is newer than that read, so the read judges nothing.
pub(crate) fn waiting_for_room_seen(generation: u64, incoming: &[String], now_ms: i64) -> u32 {
    let mut w = waiting_for_room();
    if w.generation == generation {
        w.settle(incoming, now_ms);
    }
    w.count()
}

/// [`waiting_for_room_seen`] against the pending incoming requests `store` holds now.
pub(crate) fn waiting_for_room_in(store: &crate::storage::MessageStore) -> Result<u32, String> {
    let generation = waiting_generation();
    let incoming: Vec<String> = store
        .load_friends(Some("pending"))?
        .into_iter()
        .filter(|(_, _, direction, _, _)| direction == "incoming")
        .map(|(peer, ..)| peer)
        .collect();
    Ok(waiting_for_room_seen(generation, &incoming, super::types::now_ms()))
}

/// Serializes the tests that read the process-wide count.
#[cfg(test)]
pub(crate) fn waiting_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Forgets the count: a fresh relay session hands the mailbox back from its start, and a
/// node starting judges its own store. True when it held any, so the list is told.
pub(crate) fn forget_waiting_for_room() -> bool {
    let mut w = waiting_for_room();
    let held = w.count() > 0;
    w.forget();
    held
}

/// Whether `master` is a member of a server we are a member of, unbanned there.
fn shares_a_server(server_states: &HashMap<String, ServerState>, local_master: &str, master: &str) -> bool {
    server_states.iter().any(|(sid, s)| {
        !super::conference::is_conference_sid(sid)
            && !s.is_deleted()
            && s.members.contains_key(local_master)
            && s.members.contains_key(master)
            && !s.is_banned(master)
    })
}

/// Whether a friend's answer (accept or decline), sent by `device` with its identity's
/// `roster`, meets a request of ours or a friendship. One that meets neither leaves
/// nothing behind, its roster included. A request sent while our resolver was cold is
/// filed under the device we asked, so a device whose own consent the roster carries
/// is looked up too; the roster's ingest after this judges it whole.
pub(crate) fn answer_meets_our_row(
    store: &crate::storage::MessageStore,
    roster: &crate::identity::roster::Roster,
    device: &str,
) -> bool {
    let meets = |id: &str| {
        store.get_friend_row(id).ok().flatten().is_some_and(|(status, direction, _)| {
            (status == "pending" && direction == "outgoing") || status == "accepted"
        })
    };
    if meets(&roster.master) || meets(device) {
        return true;
    }
    let consents = |c: &crate::identity::roster::Consent| {
        let mut one = crate::identity::roster::Roster::new(&roster.master);
        one.add_consent(c.clone());
        !one.verified(super::roster_book::now_ms()).consents.is_empty()
    };
    roster.consents.iter().take(crate::identity::roster::MAX_KEEP).any(|c| c.device != device && meets(&c.device) && consents(c))
}

/// The carried bundle plus the roster that authenticates it, persisted
/// between "the request arrived" and "the human clicked Accept" (which may be a
/// reboot apart), and between "we sent a request" and the next re-deposit.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub(crate) struct CarriedRequestRecord {
    #[serde(default)]
    pub bundle: CarriedBundle,
    #[serde(default)]
    pub device_list: crate::identity::roster::Roster,
    /// True when the request reached us while the requester was actually in a
    /// room with us, rather than out of the relay mailbox.
    ///
    /// The glare gate, and load-bearing. Bootstrapping a session from the carried
    /// bundle is a THIRD way to establish Olm, and running it while a live path is
    /// also running leaves the two sides holding halves of two different sessions.
    /// So the carried path serves only the case the live path CANNOT.
    #[serde(default)]
    pub live_at_receipt: bool,
    /// The seal of the request frame that carried it (its sender's clock); 0 when stored by an older build.
    #[serde(default)]
    pub sealed_ms: i64,
}

/// `app_settings` key for the bundle WE minted for `target_master`. Reused for
/// every re-send and mailbox re-deposit: minting per send would burn a one-time
/// key and hand the target a bundle whose private half we had already rotated.
fn out_bundle_key(target_master: &str) -> String {
    format!("friendreq_out:{target_master}")
}

/// `app_settings` key for the VERIFIED bundle a requester sent US, read at accept
/// time and never deleted, so a second idempotent accept still finds it. The
/// `has_session` guard stops it building a session on an already-spent key.
pub(crate) fn in_bundle_key(requester_master: &str) -> String {
    format!("friendreq_in:{requester_master}")
}

/// KV key prefix of the removal tombstones.
const REMOVED_PREFIX: &str = "friend_removed:";

/// KV key of the removal tombstone for `master`: when a friendship with them last
/// ended, in ms. Never cleared; a re-add is newer than it. A legacy "1" bounds nothing.
fn removed_key(master: &str) -> String {
    format!("{REMOVED_PREFIX}{master}")
}

/// When a friendship with `master` last ended, 0 if never.
fn removed_at(store: &crate::storage::MessageStore, master: &str) -> i64 {
    store.load_setting(&removed_key(master)).ok().flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

/// KV key prefix of the stamps our own accepts gave friendships whose request alone
/// would sort before a removal we hold.
const ACCEPTED_HERE_PREFIX: &str = "friend_accepted_here:";

/// KV value of such a stamp: `{request stamp}:{accept stamp}`, so it weighs only the row
/// it was made for and a later friendship's row ignores it.
fn accept_mark(value: &str) -> Option<(i64, i64)> {
    let (row, at) = value.split_once(':')?;
    Some((row.parse().ok()?, at.parse().ok()?))
}

/// Record that our accept, stamped `accepted_at`, made the friendship whose request was
/// stamped `since`, when that request sits at or before the removal we hold: a request
/// inside the clock window before a removal is taken as newer, and our devices must
/// weigh the friendship by our consent, or a strict sibling ends it again.
fn note_accept(store: &crate::storage::MessageStore, master: &str, since: i64, accepted_at: i64) {
    let ended = removed_at(store, master);
    if ended > 1 && since <= ended && accepted_at > since {
        let _ = store.save_setting(&format!("{ACCEPTED_HERE_PREFIX}{master}"), &format!("{since}:{accepted_at}"));
    }
}

/// The mark [`note_accept`] made on a sibling, which told us its accept `accepted_at`, for
/// the row we hold for `master`: that device held the removal, which may reach us later.
pub(crate) fn note_sibling_accept(store: &crate::storage::MessageStore, master: &str, accepted_at: i64) {
    if let Ok(Some((_, _, since))) = store.get_friend_row(master)
        && accepted_at > since
    {
        let _ = store.save_setting(&format!("{ACCEPTED_HERE_PREFIX}{master}"), &format!("{since}:{accepted_at}"));
    }
}

/// Every accept stamp [`note_accept`] holds, by master.
fn accept_marks(store: &crate::storage::MessageStore) -> HashMap<String, (i64, i64)> {
    store
        .load_settings_with_prefix(ACCEPTED_HERE_PREFIX)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, value)| Some((key.strip_prefix(ACCEPTED_HERE_PREFIX)?.to_string(), accept_mark(&value)?)))
        .collect()
}

fn accept_of(mark: Option<(i64, i64)>, since: i64) -> Option<i64> {
    mark.filter(|(row, at)| *row == since && *at > since).map(|(_, at)| at)
}

fn weigh(mark: Option<(i64, i64)>, since: i64) -> i64 {
    accept_of(mark, since).unwrap_or(since)
}

/// Our accept of the friendship with `master` whose row is stamped `since`, where it
/// sorts after the request ([`note_accept`]).
pub(crate) fn accepted_here(store: &crate::storage::MessageStore, master: &str, since: i64) -> Option<i64> {
    let mark = store.load_setting(&format!("{ACCEPTED_HERE_PREFIX}{master}")).ok().flatten();
    accept_of(mark.as_deref().and_then(accept_mark), since)
}

/// [`accepted_here`] for any number of rows, the marks read once.
pub(crate) fn accepts_here(store: &crate::storage::MessageStore) -> impl Fn(&str, i64) -> Option<i64> {
    let marks = accept_marks(store);
    move |master, since| accept_of(marks.get(master).copied(), since)
}

/// When our identity's friendship with `master`, whose row is stamped `since`, began:
/// the row's stamp, or our accept of it where that sorts later.
pub(crate) fn friendship_since(store: &crate::storage::MessageStore, master: &str, since: i64) -> i64 {
    accepted_here(store, master, since).unwrap_or(since)
}

/// [`friendship_since`] for any number of rows, the marks read once.
pub(crate) fn friendships_since(store: &crate::storage::MessageStore) -> impl Fn(&str, i64) -> i64 {
    let marks = accept_marks(store);
    move |master, since| weigh(marks.get(master).copied(), since)
}

/// KV key prefix of the ends the friends' own removals named.
const THEIR_REMOVAL_PREFIX: &str = "friend_removed_by_them:";

/// The newest end `master`'s own removal of us named: every friendship stamped before it
/// ended, whatever our accept of it.
fn their_end(store: &crate::storage::MessageStore, master: &str) -> Option<i64> {
    store.load_setting(&format!("{THEIR_REMOVAL_PREFIX}{master}")).ok().flatten().and_then(|v| v.parse().ok())
}

fn note_their_end(store: &crate::storage::MessageStore, master: &str, end: i64) {
    let end = their_end(store, master).map_or(end, |held| held.max(end));
    let _ = store.save_setting(&format!("{THEIR_REMOVAL_PREFIX}{master}"), &end.to_string());
}

/// The end a friend's removal sealed at `sealed_ms` names, held to the frame and to our
/// clock at `now_ms`: a seal may already sit the skew ahead of us.
pub(crate) fn named_end(sealed_ms: i64, at: Option<i64>, now_ms: i64) -> Option<i64> {
    at.map(|at| at.min(super::frame_auth::stamp_ceiling(sealed_ms.min(now_ms))))
}

/// The mark a friend's removal leaves: its seal, or the end it names where later.
pub(crate) fn removal_mark(sealed_ms: i64, at: Option<i64>, now_ms: i64) -> i64 {
    named_end(sealed_ms, at, now_ms).map_or(sealed_ms, |at| sealed_ms.max(at))
}

/// Record a friend's removal of us: the mark it leaves and the end it names, both
/// returned for our siblings.
pub(crate) fn note_friend_removal(
    store: &crate::storage::MessageStore,
    master: &str,
    sealed_ms: i64,
    at: Option<i64>,
) -> (i64, Option<i64>) {
    let now = super::frame_auth::now_ms();
    let ended = removal_mark(sealed_ms, at, now);
    note_removal(store, master, ended);
    let theirs = named_end(sealed_ms, at, now);
    if let Some(end) = theirs {
        note_their_end(store, master, end);
    }
    (ended, theirs)
}

/// Whether a friend's removal that ended its friendship at `at` ended one before ours,
/// stamped `since`: a removal of ours is past our stamp on all their devices, so this is a
/// late copy of an earlier one, held back by the relay or left in our mailbox.
pub(crate) fn removal_predates_friendship(at: Option<i64>, since: i64) -> bool {
    at.is_some_and(|at| at <= since)
}

/// When a removal of `master` we make at `now_ms` ends the friendship: past it, even one
/// stamped by a clock ahead of ours or by our accept, so every device of ours and of
/// theirs counts that friendship as ended.
fn removal_stamp(store: &crate::storage::MessageStore, master: &str, now_ms: i64) -> i64 {
    match store.get_friend_row(master) {
        Ok(Some((_, _, since))) => now_ms.max(friendship_since(store, master, since).saturating_add(1)),
        _ => now_ms,
    }
}

/// The removal a queued drain sends `master`: when we ended the friendship.
pub(crate) fn queued_friend_remove(store: &crate::storage::MessageStore, master: &str) -> HavenMessage {
    HavenMessage::FriendRemove { at: Some(removed_at(store, master)).filter(|at| *at > 1) }
}

/// Record that a friendship with `master` ended at `at_ms`; a late older removal
/// never moves the mark back.
pub(crate) fn note_removal(store: &crate::storage::MessageStore, master: &str, at_ms: i64) {
    let at = at_ms.max(removed_at(store, master));
    let _ = store.save_setting(&removed_key(master), &at.to_string());
}

/// Whether a request or friendship with `master` stamped `requested_at` was made
/// before the friendship last ended, so it belongs to the one that ended.
pub(crate) fn older_than_removal(store: &crate::storage::MessageStore, master: &str, requested_at: i64) -> bool {
    requested_at.saturating_add(super::frame_auth::LIVE_SKEW_MS) < removed_at(store, master)
        || ended_by_them(store, master, requested_at)
}

/// Whether the friend's own removal of us ended a friendship or request stamped `since`.
fn ended_by_them(store: &crate::storage::MessageStore, master: &str, since: i64) -> bool {
    their_end(store, master).is_some_and(|end| since < end)
}

/// The stamp for a request or friendship we make with `master` now: past the removal we
/// hold for them, which may carry the remover's clock, so no late copy of it ends the
/// re-add, yet never past the ceiling a receiver holds our stamp to.
pub(crate) fn readd_stamp(master: &str, db_path: &str, db_passphrase: &str) -> i64 {
    let now = super::frame_auth::change_stamp_ms();
    let ended = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .map(|store| removed_at(&store, master))
        .unwrap_or(0);
    now.max(ended.saturating_add(1).min(super::frame_auth::stamp_ceiling(now)))
}

/// KV key of when THIS device removed `master` itself: a stamp from our own clock,
/// unlike a removal a frame carried, which may sit up to the frame's skew ahead.
fn removed_here_key(master: &str) -> String {
    format!("friend_removed_here:{master}")
}

/// Whether a friendship our own device lists, stamped `since` and accepted at `accepted`,
/// is one that ended. A removal made on this device judges strictly (it is stamped past
/// the friendship it ends); with only the skew slack, a friendship removed minutes after
/// it was made came back from a sibling's older list, and the two devices then undid
/// each other's removal for good. Our removals weigh our accept, the friend's the request.
pub(crate) fn ended_by_removal(store: &crate::storage::MessageStore, master: &str, since: i64, accepted: Option<i64>) -> bool {
    let judged = accepted.map_or(since, |at| since.max(at));
    let here = store.load_setting(&removed_here_key(master)).ok().flatten().and_then(|v| v.parse::<i64>().ok());
    judged.saturating_add(super::frame_auth::LIVE_SKEW_MS) < removed_at(store, master)
        || here.is_some_and(|at| judged < at)
        || ended_by_them(store, master, since)
}

/// [`older_than_removal`] for a friend request from `sender`, logged. Out of line so
/// the swarm's request handler, near the worker stack's limit, holds no store.
pub(crate) fn request_predates_removal(
    sender: &str,
    master: &str,
    requested_at: i64,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return false };
    let stale = older_than_removal(&store, master, requested_at);
    if stale {
        hollow_log!("[HOLLOW-SECURITY] Ignoring a FriendRequest from {sender} made before the last removal");
    }
    stale
}

/// Most removals one sibling list carries or is read for: the newest, the ones a device
/// that was away can still be behind on.
const MAX_SHARED_REMOVALS: usize = 256;

/// The friendships we ended, newest first, as our own devices tell each other. A legacy
/// tombstone holds no time and is left out. One a friendship or request of ours here
/// outlived is told just below it, so it still ends the friendship an away device holds
/// (a pending request is in no shared list) and never the re-add, though it may sit
/// ahead of the clock.
pub(crate) fn friend_removals(store: &crate::storage::MessageStore) -> Vec<FriendRemoval> {
    let since_of = friendships_since(store);
    let outlived: HashMap<String, (i64, i64)> = store
        .load_friends(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, status, direction, ..)| status == "accepted" || (status == "pending" && direction == "outgoing"))
        .map(|(peer_id, _, _, row, _)| {
            let since = since_of(&peer_id, row);
            (peer_id, (row, since))
        })
        .collect();
    let theirs: HashMap<String, i64> = store
        .load_settings_with_prefix(THEIR_REMOVAL_PREFIX)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, end)| Some((key.strip_prefix(THEIR_REMOVAL_PREFIX)?.to_string(), end.parse().ok()?)))
        .collect();
    let mut out: Vec<FriendRemoval> = store
        .load_settings_with_prefix(REMOVED_PREFIX)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, at)| {
            let peer_id = key.strip_prefix(REMOVED_PREFIX)?.to_string();
            let at = at.parse::<i64>().ok()?;
            let row = outlived.get(&peer_id);
            let at = row.map_or(at, |(_, since)| at.min(since.saturating_sub(1)));
            let theirs = theirs.get(&peer_id).map(|end| row.map_or(*end, |(row, _)| (*end).min(*row)));
            (at > 1).then_some(FriendRemoval { peer_id, at, theirs })
        })
        .collect();
    out.sort_unstable_by_key(|r| std::cmp::Reverse(r.at));
    out.truncate(MAX_SHARED_REMOVALS);
    out
}

/// Tell our own online devices that the friendship with `master` ended at `at`. One that
/// is away hears it in our friend list once it is back.
pub(crate) fn share_removal_with_siblings(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
    master: &str,
    at: i64,
    theirs: Option<i64>,
) {
    let msg = HavenMessage::FriendListSync {
        friends: Vec::new(),
        removed: vec![FriendRemoval { peer_id: master.to_string(), at, theirs }],
        blocks: Vec::new(),
    };
    super::olm_lane::carry_to_own_siblings(
        ws_cmd_tx, ws_room_peers, local_peer_str, device_peer_id, &msg, super::olm_lane::NoSession::Queue,
    );
}

/// Take the removals one of our own devices shared, each held to `ceiling`: it raises our
/// removal mark and ends a friendship or request of ours made before it, so a re-add
/// since outlives a late copy. Returns the friends dropped. Out of line so the swarm's
/// request handler holds no store.
pub(crate) fn take_sibling_removals(
    removed: &[FriendRemoval],
    ceiling: i64,
    db_path: &str,
    db_passphrase: &str,
) -> Vec<String> {
    let mut dropped = Vec::new();
    if removed.is_empty() {
        return dropped;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return dropped };
    for removal in removed.iter().take(MAX_SHARED_REMOVALS) {
        if removal.at <= 1 {
            continue;
        }
        let master = super::resolver::resolve(&removal.peer_id);
        let at = removal.at.min(ceiling);
        note_removal(&store, &master, at);
        let theirs = removal.theirs.map(|end| end.min(ceiling));
        if let Some(end) = theirs {
            note_their_end(&store, &master, end);
        }
        match store.get_friend_row(&master) {
            Ok(Some((status, _, since))) if status == "accepted" || status == "pending" => {
                let outlived = match theirs {
                    Some(end) => since >= end,
                    None => friendship_since(&store, &master, since) >= at,
                };
                if outlived {
                    hollow_log!("[HOLLOW-FRIENDS] Kept {master}: the friendship is newer than a sibling's removal");
                    continue;
                }
                if store.remove_friend(&master).is_ok() {
                    hollow_log!("[HOLLOW-FRIENDS] Friendship with {master} ended on a sibling");
                    dropped.push(master);
                }
            }
            _ => {}
        }
    }
    dropped
}

/// Build the `FriendRequest` for `target_master`, carrying the Olm prekey bundle
/// that lets the target establish a session at ACCEPT time with no co-presence.
/// The bundle is minted ONCE per target and cached, so every later send reuses
/// it, the target dedups on its friends row and the one-time key stays valid.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_friend_request(
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    target_master: &str,
    requested_at: i64,
    db_path: &str,
    db_passphrase: &str,
) -> HavenMessage {
    let device_list = super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase);
    let key = out_bundle_key(target_master);
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();

    // Reuse a cached bundle while it is still inside the carried freshness rule.
    let cached: Option<CarriedBundle> = store
        .as_ref()
        .and_then(|st| st.load_setting(&key).ok().flatten())
        .and_then(|json| serde_json::from_str::<CarriedRequestRecord>(&json).ok())
        .map(|rec| rec.bundle)
        .filter(|b| {
            let age = super::crypto_handler::key_exchange_now() - b.ts;
            !b.one_time_key.is_empty()
                && b.to_master == target_master
                && age <= super::crypto_handler::MAX_CARRIED_BUNDLE_AGE_SECS
        });

    let bundle = match cached {
        Some(b) => b,
        None => {
            let one_time_key = olm.generate_one_time_key();
            let identity_key = olm.identity_key_base64();
            // The PRIVATE half of that one-time key lives in the account pickle.
            // Persist before the bundle can leave, or a restart between mint and
            // accept strands the target with a key we can no longer answer.
            persist_crypto_state(olm, crypto_store, target_master);
            let b = super::crypto_handler::signed_carried_bundle(
                device_keypair, device_peer_id, target_master, identity_key, one_time_key,
            );
            if let (Some(st), Some(dl)) = (store.as_ref(), device_list.as_ref()) {
                let rec = CarriedRequestRecord {
                    bundle: b.clone(),
                    device_list: dl.clone(),
                    live_at_receipt: false,
                    sealed_ms: 0,
                };
                if let Ok(json) = serde_json::to_string(&rec) {
                    let _ = st.save_setting(&key, &json);
                }
            }
            b
        }
    };

    // Our name and avatar sealed to the target, so its incoming card shows who is
    // asking while the relay carrying the request cannot read it (A28).
    let sealed_card = super::profile_card::sealed_own_card(master_keypair, target_master, requested_at, db_path, db_passphrase);

    HavenMessage::FriendRequest {
        requested_at,
        carried_bundle: Some(bundle),
        device_list,
        sealed_card,
    }
}

/// How many pending-OUTGOING friend requests are on the books right now.
fn outstanding_outgoing_requests(db_path: &str, db_passphrase: &str) -> usize {
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|st| st.load_friends(Some("pending")).ok())
        .map(|rows| {
            rows.iter()
                .filter(|(_, _, direction, _, _)| direction == "outgoing")
                .count()
        })
        .unwrap_or(0)
}

/// Deposit a friend request into `inbox:{target_master}` so the relay buffers it
/// under the MASTER, where only a device that PROVES it owns that inbox can
/// collect it. This is the leg that makes a request survive both people being
/// offline: a plain targeted send to a master reaches no socket and is dropped.
///
/// Joins the inbox first (the relay gates every frame on SENDER room membership)
/// and STAYS while the request is pending, because the target's device appearing
/// in that room is what drains the live queue.
pub(crate) fn deposit_friend_request_to_inbox(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    target_master: &str,
    msg: &HavenMessage,
) {
    let inbox_room = format!("inbox:{target_master}");
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: inbox_room.clone(),
    });
    send_message_to_peer_in_room(ws_cmd_tx, &inbox_room, target_master, msg.clone());
}

/// Our card sealed to a requester and left in its mailbox: what a pending requester
/// sees of us (A28) while we share no room with it.
pub(crate) fn deposit_own_card(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    requester_master: &str,
    requested_at: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let Some(sealed_card) =
        super::profile_card::sealed_own_card(master_keypair, requester_master, requested_at, db_path, db_passphrase)
    else {
        return;
    };
    let inbox_room = format!("inbox:{requester_master}");
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom { room_code: inbox_room.clone() });
    send_message_to_peer_in_room(
        ws_cmd_tx, &inbox_room, requester_master, HavenMessage::FriendCard { requested_at, sealed_card },
    );
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: inbox_room });
}

/// Keep the card and avatar thumbnail a target sealed back to a request of ours. Only
/// the pair key of a pending outgoing row stamped `requested_at` opens it, so it speaks
/// for that target alone. Out of line so the swarm's request handler holds no store.
pub(crate) async fn take_friend_card(
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_master: &str,
    requested_at: i64,
    sealed_card: &super::types::SealedCard,
    ceiling: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let rows = store.load_friends(Some("pending")).unwrap_or_default();
    let Some(opened) = rows
        .iter()
        .filter(|(_, _, direction, stamp, _)| direction == "outgoing" && *stamp == requested_at)
        .find_map(|(master, ..)| super::profile_card::open_from(sealed_card, local_master, master, requested_at))
    else {
        return;
    };
    let card_written = super::profile_card::store_card(&opened.card, None, ceiling, db_path, db_passphrase);
    let thumb_written =
        super::profile_card::keep_thumb(&store, &opened.card.master, "outgoing", requested_at, opened.thumb.as_deref());
    drop(store);
    if card_written || thumb_written {
        let _ = event_tx.send(NetworkEvent::ProfileUpdated { peer_id: opened.card.master }).await;
    }
}

/// Deliver a decline to the requester by every leg that can reach it: the live
/// fan to its ONLINE devices, AND a deposit into the requester's own master-keyed
/// mailbox `inbox:{requester_master}`, which the relay replays (TTL-only) to
/// every device that proves it owns that master on its next boot.
///
/// The live fan alone was the whole bug: a decline of an ASYNC request answers
/// somebody who is by definition not here, so the reject reached nobody, the
/// requester's row stayed "pending outgoing" forever, and it re-deposited the
/// same request on every reconnect. The decline travels the road the request did.
///
/// Deposit ALWAYS, even when a live device target exists: a live send can race
/// the target's disconnect, and the mailbox copy is a no-op on a requester that
/// has already cleaned up.
///
/// CARRIES OUR OWN master-signed device list, for the same reason the request
/// does: the requester has never been online with us, so `resolve()` yields our
/// raw DEVICE id while its friend row is MASTER-keyed, and the reject is dropped
/// with `row None`. The list makes attribution cryptographic instead.
///
/// Join, send, then LEAVE: we are a SENDER in their inbox, not an owner, and the
/// three WS commands are ordered on one channel, so the leave lands last.
pub(crate) fn send_friend_reject(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_id_str: &str,
    master: &str,
    requested_at: i64,
    device_list: Option<crate::identity::roster::Roster>,
) {
    let msg = HavenMessage::FriendReject { requested_at, device_list };

    // Live leg: the row (and often the UI key) is the MASTER, which no socket
    // authenticates as, so a raw send to it is silently dropped — fan to the
    // requester's concrete online DEVICES.
    for t in &friend_device_targets(ws_room_peers, peer_id_str, master) {
        send_message_to_peer(ws_cmd_tx, ws_room_peers, t, msg.clone());
    }

    // Mailbox leg: the one that reaches a requester who is simply not here.
    let inbox_room = format!("inbox:{master}");
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: inbox_room.clone(),
    });
    send_message_to_peer_in_room(ws_cmd_tx, &inbox_room, master, msg);
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom {
        room_code: inbox_room,
    });
    hollow_log!("[HOLLOW-FRIENDS] Sent friend reject for request {requested_at} to {master} (live devices + inbox:{master})");
}

/// Builds the accept for the request stamped `requested_at` (0 = no row, sent bare),
/// carrying our own signed device list.
pub(crate) fn friend_accept_msg(requested_at: i64, device_list: Option<crate::identity::roster::Roster>) -> HavenMessage {
    HavenMessage::FriendAccept {
        requested_at: (requested_at > 0).then_some(requested_at),
        device_list,
    }
}

/// Answers to a settled friend request already re-sent on this connection, per
/// requesting DEVICE (design D7): a mailbox replay of one device's request must never use
/// up the answer another device of the same identity (a phrase-restored one) needs. Each
/// device is answered once per connection whatever `requested_at` it claims (a requester
/// stepping it never draws an answer per frame); the stamp that answer carried says which
/// frames it covers (the requester drops an accept older than its row). Cleared on reconnect.
#[derive(Default)]
pub(crate) struct AnswerResent(HashMap<(String, String), i64>);

/// Requesting devices remembered per connection; only accepted or declined friends'
/// devices reach it, and at the cap it starts over.
const ANSWER_RESENT_MAX: usize = 4096;

impl AnswerResent {
    /// Whether to answer `device` of `master` again on this connection, with an answer
    /// stamped `requested_at`.
    pub(crate) fn take(&mut self, master: &str, device: &str, requested_at: i64) -> bool {
        let key = (master.to_string(), device.to_string());
        if self.0.contains_key(&key) {
            return false;
        }
        if self.0.len() >= ANSWER_RESENT_MAX {
            self.0.clear();
        }
        self.0.insert(key, requested_at);
        true
    }

    /// Whether the answer sent to `device` on this connection covers a request that needs
    /// one stamped `requested_at`; a frame it does not cover is answered on a later one.
    pub(crate) fn covers(&self, master: &str, device: &str, requested_at: i64) -> bool {
        self.0.get(&(master.to_string(), device.to_string())).is_some_and(|sent| *sent >= requested_at)
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// `app_settings` key of the request frames, per requesting device of `master`, whose
/// settled answer (accept or decline) has gone out from this device.
fn answered_key(master: &str) -> String {
    format!("friend_answered:{master}")
}

/// Requesting devices remembered per identity, and answered seals per device; past either
/// the oldest goes, which costs at most one more answer.
const ANSWERED_DEVICES_MAX: usize = 16;
const ANSWERED_SEALS_MAX: usize = 32;

/// One requesting device's answered request frames, by seal (its own clock).
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Answered {
    /// Every frame sealed at or before it counts as answered.
    #[serde(default)]
    floor: i64,
    #[serde(default)]
    seals: Vec<i64>,
}

impl Answered {
    fn holds(&self, sealed_ms: i64) -> bool {
        sealed_ms <= self.floor || self.seals.contains(&sealed_ms)
    }

    fn newest(&self) -> i64 {
        self.seals.iter().copied().max().unwrap_or(0).max(self.floor)
    }
}

fn answered_marks(store: &crate::storage::MessageStore, master: &str) -> HashMap<String, Answered> {
    store
        .load_setting(&answered_key(master))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn save_answered(store: &crate::storage::MessageStore, master: &str, device: &str, mut marks: HashMap<String, Answered>) {
    while marks.len() > ANSWERED_DEVICES_MAX {
        let Some(oldest) = marks.iter().filter(|(d, _)| *d != device).min_by_key(|(_, a)| a.newest()).map(|(d, _)| d.clone()) else { break };
        marks.remove(&oldest);
    }
    if let Ok(json) = serde_json::to_string(&marks) {
        let _ = store.save_setting(&answered_key(master), &json);
    }
}

/// Whether a mailbox replay of a request we already settled, from `device` of `master`
/// and sealed at `sealed_ms`, was already answered from here. Each answer parks at the
/// relay and wakes the requester's phone, and the TTL mailbox hands the same frame to
/// every connect, so a frame is answered once. Never by seal order: an answer to a newer
/// frame may have been lost where an older frame's would not. A requester still waiting
/// re-deposits its request, newly sealed, on every fresh relay session. A frame without
/// a seal is always answered.
pub(crate) fn settled_request_answered(
    store: &crate::storage::MessageStore,
    master: &str,
    device: &str,
    sealed_ms: i64,
) -> bool {
    sealed_ms > 0 && answered_marks(store, master).get(device).is_some_and(|mark| mark.holds(sealed_ms))
}

/// Records that an answer covering the frame sealed at `sealed_ms` went out. Past the
/// cap the oldest seal moves into the floor: every frame older than all kept seals was
/// answered, and an evicted seal left out would be answered again on every connect.
pub(crate) fn mark_settled_request_answered(
    store: &crate::storage::MessageStore,
    master: &str,
    device: &str,
    sealed_ms: i64,
) {
    if sealed_ms <= 0 {
        return;
    }
    let mut marks = answered_marks(store, master);
    let mark = marks.entry(device.to_string()).or_default();
    if mark.holds(sealed_ms) {
        return;
    }
    mark.seals.push(sealed_ms);
    if mark.seals.len() > ANSWERED_SEALS_MAX {
        mark.seals.sort_unstable();
        let evicted = mark.seals.remove(0);
        mark.floor = mark.floor.max(evicted);
    }
    save_answered(store, master, device, marks);
}

/// A friendship our sibling settled for `master`: the request we hold from it, and any
/// older one from that device, was answered there, and that device answers again any
/// replay its own answer may have lost.
pub(crate) fn note_settled_by_sibling(store: &crate::storage::MessageStore, master: &str) {
    let Some(rec) = store
        .load_setting(&in_bundle_key(master))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<CarriedRequestRecord>(&json).ok())
    else {
        return;
    };
    let Some(device) = super::crypto_handler::carried_bundle_sender_device(&rec.bundle) else { return };
    if rec.sealed_ms <= 0 {
        return;
    }
    let mut marks = answered_marks(store, master);
    let mark = marks.entry(device.clone()).or_default();
    if mark.floor >= rec.sealed_ms {
        return;
    }
    mark.floor = rec.sealed_ms;
    save_answered(store, master, &device, marks);
}

/// Sends an accept to `device` inside the deterministic DM room. A copy for a device
/// that is not there yet parks under that room at the relay, never under a room the
/// device already left, where it would replay on an unrelated later join.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_friend_accept(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    master: &str,
    device: &str,
    requested_at: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let dm_room = dm_room_code(local_peer_str, master);
    let list = super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase);
    send_message_to_peer_in_room(ws_cmd_tx, &dm_room, device, friend_accept_msg(requested_at, list));
}

/// Tell our own online devices that `master` is now an accepted friend. An accept
/// reaches only the device that sent the request, and a sibling no longer takes a
/// row-less accept on its own (L1).
pub(crate) fn share_friend_with_siblings(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
    master: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let Some((status, direction, requested_at)) = store.get_friend_row(master).ok().flatten() else { return };
    let accepted_at = accepted_here(&store, master, requested_at);
    let roster = super::roster_book::load(&store, master);
    drop(store);
    let msg = HavenMessage::FriendListSync {
        friends: vec![FriendListEntry { peer_id: master.to_string(), status, direction, requested_at, accepted_at, roster }],
        removed: Vec::new(),
        blocks: Vec::new(),
    };
    super::olm_lane::carry_to_own_siblings(
        ws_cmd_tx, ws_room_peers, local_peer_str, device_peer_id, &msg, super::olm_lane::NoSession::Queue,
    );
}

/// Whether a friend row keeps us in the DM room with `master`: an accepted friendship
/// we have not blocked, or our own request waiting for its answer. The relay shows a
/// room's members to each other, so a request we have not accepted, a decline or a
/// removal would show our devices coming and going to the other side.
pub(crate) fn holds_dm_room(master: &str, status: &str, direction: &str) -> bool {
    !super::blocklist::is_blocked(master)
        && (status == "accepted" || (status == "pending" && direction == "outgoing"))
}

/// Every master whose DM room [`holds_dm_room`] keeps us in.
pub(crate) fn dm_room_masters(store: &crate::storage::MessageStore) -> Vec<String> {
    store
        .load_friends(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|(master, status, direction, ..)| holds_dm_room(master, status, direction))
        .map(|(master, ..)| master)
        .collect()
}

/// Leave the DM room with `master` once nothing keeps us there.
pub(crate) fn leave_dm_room(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_master: &str,
    master: &str,
) {
    // Our own pair room is the roster room every device of ours sits in.
    if super::resolver::same_identity(local_master, master) {
        return;
    }
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom {
        room_code: dm_room_code(local_master, master),
    });
}

/// Act on a block or unblock of `master` the FFI just stored: leave the DM room and
/// drop the DMs still waiting to be resent, or rejoin a room the row holds again.
/// The friend row is read on a blocking thread, never on the event loop.
pub(crate) async fn handle_block_changed(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    local_master: &str,
    master: &str,
    blocked: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    let master = super::resolver::resolve(master);
    if blocked {
        leave_dm_room(ws_cmd_tx, local_master, &master);
        super::message_ops::drop_blocked_queues(pending_messages);
        return;
    }
    let (m, db, pass) = (master.clone(), db_path.to_string(), db_passphrase.to_string());
    let holds = tokio::task::spawn_blocking(move || {
        crate::storage::MessageStore::lease(&db, &pass)
            .ok()
            .and_then(|st| st.get_friend_row(&m).ok().flatten())
            .is_some_and(|(status, direction, _)| holds_dm_room(&m, &status, &direction))
    })
    .await
    .unwrap_or(false);
    if holds && !super::resolver::same_identity(local_master, &master) {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
            room_code: dm_room_code(local_master, &master),
        });
    }
}

/// Every block and lifted block we hold, newest first, as our own devices share them.
pub(crate) fn block_entries(store: &crate::storage::MessageStore) -> Vec<BlockEntry> {
    let blocked = store.blocked_rows().unwrap_or_default().into_iter().map(|(peer_id, at)| BlockEntry { peer_id, blocked: true, at });
    let lifted = store.lifted_blocks().into_iter().map(|(peer_id, at)| BlockEntry { peer_id, blocked: false, at });
    let mut out: Vec<BlockEntry> = blocked.chain(lifted).filter(|e| e.at > 0).collect();
    out.sort_unstable_by_key(|e| std::cmp::Reverse(e.at));
    out.truncate(MAX_SHARED_REMOVALS);
    out
}

/// The newest word we hold on `master`, its block or its lifting. Opens the store, so
/// the event loop calls it through `spawn_blocking`.
pub(crate) fn own_block_entry(master: &str, db_path: &str, db_passphrase: &str) -> Option<BlockEntry> {
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok()?;
    block_entries(&store).into_iter().find(|e| e.peer_id == master)
}

/// Our block or unblock, as [`own_block_entry`] read it, to our own online devices; one
/// that is away hears it in our friend list once it is back.
pub(crate) fn share_block_with_siblings(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
    entry: BlockEntry,
) {
    let msg = HavenMessage::FriendListSync { friends: Vec::new(), removed: Vec::new(), blocks: vec![entry] };
    super::olm_lane::carry_to_own_siblings(
        ws_cmd_tx, ws_room_peers, local_peer_str, device_peer_id, &msg, super::olm_lane::NoSession::Queue,
    );
}

/// Take the blocks one of our own devices shared, each held to `ceiling`: for each
/// master the newest of its block and its lifting wins. Returns the masters whose
/// block changed here, with the new state.
pub(crate) fn take_sibling_blocks(
    blocks: &[BlockEntry],
    ceiling: i64,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Vec<(String, bool)> {
    let mut changed = Vec::new();
    if blocks.is_empty() {
        return changed;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return changed };
    let held: HashMap<String, i64> = store.blocked_rows().unwrap_or_default().into_iter().collect();
    // A list names a block and its lifting both when the person was blocked again.
    let mut newest: HashMap<String, (bool, i64)> = HashMap::new();
    for entry in blocks.iter().take(MAX_SHARED_REMOVALS) {
        let master = super::resolver::resolve(&entry.peer_id);
        if entry.at <= 0 || master.is_empty() || super::resolver::same_identity(&master, local_master) {
            continue;
        }
        let at = entry.at.min(ceiling);
        // Two devices can block and unblock one person at one stamp: the block wins the
        // tie everywhere, here and against a lifting we hold.
        if newest.get(&master).is_none_or(|(_, seen)| *seen < at || (*seen == at && entry.blocked)) {
            newest.insert(master, (entry.blocked, at));
        }
    }
    for (master, (blocked, at)) in newest {
        let blocked_since = held.get(&master).copied();
        if blocked {
            if blocked_since.is_none() && at >= store.block_lifted_at(&master) && store.block_peer_at(&master, at).is_ok() {
                hollow_log!("[HOLLOW-MULTIDEV] Blocked {master}, as our other device did");
                super::overlay::forget_blocked(&store, &master);
                changed.push((master, true));
            }
        } else if blocked_since.is_none_or(|since| since < at) && store.unblock_peer_at(&master, at).is_ok() && blocked_since.is_some() {
            hollow_log!("[HOLLOW-MULTIDEV] Unblocked {master}, as our other device did");
            changed.push((master, false));
        }
    }
    changed
}

/// Put the in-memory block of `master` where the store has it ([`super::blocklist::settle`])
/// and return it. `change` is what our other device sent: a store that will not read keeps
/// a block of theirs and lifts nothing.
pub(crate) fn settle_block(master: &str, change: bool, db_path: &str, db_passphrase: &str) -> bool {
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();
    let stored = super::blocklist::settle(master, || {
        Some(store.as_ref()?.load_blocked_peers().ok()?.iter().any(|m| m == master))
    });
    stored.unwrap_or_else(|| {
        if change {
            super::blocklist::block(master);
        }
        change
    })
}

/// True when `master` is an accepted friend on disk. A queued accept for anyone else
/// outlived a removal (a sibling removed them, or the queue was seeded before it).
pub(crate) fn holds_accepted_friend(db_path: &str, db_passphrase: &str, master: &str) -> bool {
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|st| st.get_friend_status(master).ok().flatten())
        .as_deref()
        == Some("accepted")
}

/// The concrete, ONLINE device peer_ids to target when we want to reach a friend
/// identity: a bare master id authenticates as no socket, so a send addressed to
/// it is dropped. Sources, deduped: the literal `original` id, every
/// resolver-known device of `master`, and every peer in a SHARED ROOM that
/// resolves to `master` (load-bearing before we hold their device list). Only
/// ids actually reachable in a room we know are returned.
pub(crate) fn friend_device_targets(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    original: &str,
    master: &str,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // EXACT room membership, not identity-wide `peer_is_reachable`: this returns
    // socket-addressable DEVICE ids for a raw SendDirect, and an identity-wide
    // check would admit the bare MASTER, whose sends are silently dropped.
    let mut push = |id: String, out: &mut Vec<String>| {
        if !out.contains(&id)
            && ws_room_peers.values().any(|peers| peers.contains(&id))
        {
            out.push(id);
        }
    };
    push(original.to_string(), &mut out);
    for d in super::resolver::devices_for(master) {
        push(d, &mut out);
    }
    // Any room peer that resolves to the friend's master is a live device of theirs.
    for peers in ws_room_peers.values() {
        for p in peers {
            if super::resolver::resolve(p) == master {
                push(p.clone(), &mut out);
            }
        }
    }
    out
}

/// Handle `NodeCommand::SendFriendRequest`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_send_friend_request(
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    pending_friend_requests: &mut HashMap<String, i64>,
    pending_friend_removals: &mut std::collections::HashSet<String>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    db_path: &str,
    db_passphrase: &str,
) {
    if super::resolver::same_identity(&peer_id_str, local_peer_str) {
        hollow_log!("[HOLLOW-FRIENDS] Rejected self-friend request");
        let _ = event_tx.send(NetworkEvent::Error {
            message: "Cannot send a friend request to yourself".into(),
        }).await;
        return;
    }

    // Outstanding-request ceiling. Every pending outgoing request holds a minted
    // one-time key from a bounded supply, and past the cap minting rotates keys out
    // from under bundles already sitting in a relay mailbox. An already-pending
    // target is exempt: re-requesting reuses its cached bundle and mints nothing.
    {
        let already_pending = crate::storage::MessageStore::lease(db_path, db_passphrase)
            .ok()
            .and_then(|st| {
                st.get_friend_status_direction(&super::resolver::resolve(&peer_id_str))
                    .ok()
                    .flatten()
            })
            .map(|(status, dir)| status == "pending" && dir == "outgoing")
            .unwrap_or(false);
        if !already_pending
            && outstanding_outgoing_requests(db_path, db_passphrase)
                >= MAX_OUTSTANDING_FRIEND_REQUESTS
        {
            hollow_log!(
                "[HOLLOW-FRIENDS] Refused friend request to {peer_id_str}: {} outstanding (cap {MAX_OUTSTANDING_FRIEND_REQUESTS})",
                outstanding_outgoing_requests(db_path, db_passphrase)
            );
            let _ = event_tx.send(NetworkEvent::Error {
                message: format!(
                    "You have {MAX_OUTSTANDING_FRIEND_REQUESTS} friend requests still waiting for a reply. Cancel one before sending another."
                ),
            }).await;
            return;
        }
    }

    hollow_log!("[HOLLOW-FRIENDS] Sending friend request to {peer_id_str}");

    let now = readd_stamp(&super::resolver::resolve(&peer_id_str), db_path, db_passphrase);

    // CANCEL any pending REMOVAL for this person: re-adding a friend you just
    // removed must not also fire the queued FriendRemove, or both drains fire on
    // the target's reconnect and the friendship ping-pongs.
    let cancel_master = super::resolver::resolve(&peer_id_str);
    pending_friend_removals.remove(&cancel_master);
    pending_friend_removals.remove(&peer_id_str);

    // Save as pending outgoing, keyed by the target's MASTER (the swarm already
    // resolved a nickname-result device→master before calling us; a pasted peer-ID is
    // the master; resolving here is idempotent and covers any remaining device id).
    let master = super::resolver::resolve(&peer_id_str);
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            // Fold any pre-existing row stranded under the device id (parity with
            // the accept path) so re-adding never leaves a stale device-keyed dup.
            if master != peer_id_str {
                let _ = store.migrate_friend_to_master(&peer_id_str, &master);
            }
            // A request to someone already a friend keeps the friendship: they answer a
            // repeat once per connection, so a row put back to pending stayed "Sent".
            // The request still goes out, for a friend whose side lost us.
            let accepted = store.get_friend_status_direction(&master).ok().flatten().is_some_and(|(status, _)| status == "accepted");
            if !accepted {
                let _ = store.save_friend(&master, "pending", "outgoing", now);
            }
        }
    }

    // Register the DM room code immediately so signaling can help discover the peer
    // before they accept. Use the target's MASTER so we join the SAME pure room the
    // target will; a nickname-resolved device id would diverge the room.
    let local_peer = local_peer_str.to_string();
    let room = dm_room_code(&local_peer, &master);
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: room,
    });

    // Join the target's inbox temporarily, to deliver the request.
    let inbox_room = format!("inbox:{}", peer_id_str);
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: inbox_room.clone(),
    });

    // Try to send immediately if the peer has an online DEVICE. The send must
    // target concrete devices: `peer_id_str` may resolve to a bare MASTER, which no
    // socket authenticates as, so a direct send is silently dropped AND would skip
    // the queue below, losing the request. ONE message serves every leg (live send,
    // mailbox deposit, later re-sends): it carries our Olm prekey bundle and
    // master-signed device list, which is what lets the target accept while we are gone.
    let request_msg = build_friend_request(
        olm, crypto_store, master_keypair, device_keypair, device_peer_id,
        &master, now, db_path, db_passphrase,
    );

    let targets = friend_device_targets(&ws_room_peers, &peer_id_str, &master);
    for t in &targets {
        send_message_to_peer(ws_cmd_tx, ws_room_peers, t, request_msg.clone());
    }
    // The mailbox copy, always: the devices we see live are only some of theirs (one
    // may be away, or our view of a room stale), and it reaches every one that proves
    // it owns the inbox, now or on its next boot. A device that took the live copy
    // drops this one as a repeat.
    deposit_friend_request_to_inbox(ws_cmd_tx, &master, &request_msg);
    if targets.is_empty() {
        // The queue re-sends live once one of their devices shows up in a room we share.
        pending_friend_requests.insert(peer_id_str.clone(), now);
        hollow_log!("[HOLLOW-FRIENDS] Peer {peer_id_str} not reachable yet, deposited friend request in inbox:{master} and queued it");
    } else {
        // We joined their inbox only to deliver, so leave it; commands are ordered on
        // one channel, so the leaves land after the sends, and the accept comes back
        // through the DM room.
        let master_inbox = format!("inbox:{master}");
        if master_inbox != inbox_room {
            let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: master_inbox });
        }
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: inbox_room.clone() });
    }

    let _ = event_tx.send(NetworkEvent::FriendRequestReceived {
        peer_id: peer_id_str,
    }).await;
}

/// Handle `NodeCommand::AcceptFriendRequest`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_accept_friend_request(
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    is_invisible: bool,
    peer_id_str: String,
    pending_friend_accepts: &mut HashMap<String, i64>,
    pending_friend_removals: &mut std::collections::HashSet<String>,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-FRIENDS] Accepting friend request from {peer_id_str}");

    // Update to accepted, keyed by the friend's MASTER. The incoming peer_id may be
    // a DEVICE id, but friendships key on the master like presence, DMs and
    // profiles, so resolve here: otherwise the row stays stranded under the device
    // id until a device-list ingest re-keys it, which never happens if that ingest
    // already ran. Also migrate a pre-existing pending row under the device id.
    let master = super::resolver::resolve(&peer_id_str);

    // CANCEL any pending REMOVAL for this person — accepting a (re)friend supersedes a
    // not-yet-delivered removal. Otherwise the removal drain would fire alongside the
    // accept and the peer would remove us back.
    pending_friend_removals.remove(&master);
    pending_friend_removals.remove(&peer_id_str);
    let now = readd_stamp(&master, db_path, db_passphrase);
    // The accept names the request it answers; `save_friend` freezes that stamp on
    // the row, so it is read back after the write.
    let mut answered_at = 0i64;
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            if master != peer_id_str {
                let _ = store.migrate_friend_to_master(&peer_id_str, &master);
            }
            let _ = store.save_friend(&master, "accepted", "", now);
            answered_at = store
                .get_friend_row(&master)
                .ok()
                .flatten()
                .map(|(_, _, t)| t)
                .unwrap_or(0);
            note_accept(&store, &master, answered_at, now);
        }
    }
    share_friend_with_siblings(
        ws_cmd_tx, ws_room_peers, local_peer_str, device_peer_id, &master, db_path, db_passphrase,
    );

    // Send acceptance. The send must target a DEVICE, since the bare master
    // authenticates as no socket. The target set comes from the original id, every
    // resolver-known device of the master, AND every peer CURRENTLY IN A SHARED
    // ROOM that resolves to it; that last source is what works when we do not yet
    // hold the friend's device list. Join the shared DM room BEFORE anything is
    // addressed into it: the relay gates every frame on SENDER room membership, so
    // an accept sent from outside the room is dropped rather than buffered.
    let dm_room = dm_room_code(local_peer_str, &master);
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: dm_room.clone(),
    });
    let own_list = super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase);

    // -- Async friending: establish the Olm session from the CARRIED bundle. --
    //
    // The leg that makes acceptance work with zero overlap. The requester shipped a
    // prekey bundle inside the request; we build the outbound half now and send ONE
    // pre-key establisher, which the relay buffers, so the requester wakes with an
    // inbound session. Failure is never fatal: it falls back to lazy co-presence.
    {
        let stored: Option<CarriedRequestRecord> =
            crate::storage::MessageStore::lease(db_path, db_passphrase)
                .ok()
                .and_then(|st| st.load_setting(&in_bundle_key(&master)).ok().flatten())
                .and_then(|json| serde_json::from_str::<CarriedRequestRecord>(&json).ok());

        if let Some(rec) = stored {
            let requester_device =
                super::crypto_handler::carried_bundle_sender_device(&rec.bundle);
            // Re-verify at USE time, not just at receive time: the row has been on
            // disk since the request arrived, and the freshness window may have
            // lapsed while it sat there.
            let ok = super::crypto_handler::verify_carried_bundle(
                local_peer_str, &rec.device_list, &rec.bundle, db_path, db_passphrase,
            );
            match (ok, requester_device) {
                (true, Some(device)) => {
                    // ONLY when the live path cannot serve this: the request came
                    // out of the mailbox, the requester is in no room with us now,
                    // and we hold no session with it. Any of those being false means
                    // the live key exchange is already running, and a second session
                    // from the carried bundle is Olm glare: two halves, no decrypts.
                    let reachable = super::crypto_handler::ws_room_for_peer(
                        ws_room_peers, &device,
                    ).is_some();
                    if reachable || rec.live_at_receipt {
                        hollow_log!("[HOLLOW-FRIENDS] Requester {device} is present — leaving the session to the live key exchange");
                        // Here when it asked but gone since (a phone put away): the live
                        // sends below miss it, so the relay parks this copy for its return.
                        if !reachable {
                            send_message_to_peer_in_room(
                                ws_cmd_tx, &dm_room, &device, friend_accept_msg(answered_at, own_list.clone()),
                            );
                        }
                    } else {
                        // Teach the requester OUR device -> master mapping FIRST,
                        // over the same buffered room. It learned nothing about us
                        // from its own request, and without this it wakes holding a
                        // session with a device id it cannot attribute, so its own
                        // reply targets nobody.
                        send_own_profile_to_peer_in_room(
                            ws_cmd_tx, ws_room_peers, server_states, local_peer_str, master_keypair, &device, &dm_room, is_invisible,
                            db_path, db_passphrase,
                        );
                        // The accept itself, addressed into the DETERMINISTIC DM
                        // room so the relay buffers it for an absent requester (a
                        // first-match room lookup finds nothing when they are gone).
                        send_message_to_peer_in_room(
                            ws_cmd_tx, &dm_room, &device, friend_accept_msg(answered_at, own_list.clone()),
                        );
                        if olm.has_session(&device) {
                            hollow_log!("[HOLLOW-FRIENDS] Carried bundle from {device}: session already exists, skipping bootstrap");
                        } else {
                            match olm.create_outbound_session(
                                &device, &rec.bundle.identity_key, &rec.bundle.one_time_key,
                            ) {
                                Ok(()) => {
                                    persist_crypto_state(olm, crypto_store, &device);
                                    hollow_log!("[HOLLOW-FRIENDS] Built outbound Olm session with {device} from the carried bundle");
                                    // ONE pre-key establisher. Control-only: the
                                    // sentinel is matched before the envelope parse
                                    // on the far side, so it never becomes a bubble.
                                    send_encrypted_text_to_peer(
                                        olm, crypto_store, &device, dm_room.clone(),
                                        FRIEND_HANDSHAKE_SENTINEL, event_tx, ws_cmd_tx,
                                    ).await;
                                }
                                Err(e) => {
                                    hollow_log!("[HOLLOW-FRIENDS] Carried bundle from {device} unusable ({e}) — falling back to lazy key exchange");
                                }
                            }
                        }
                    }
                }
                _ => {
                    hollow_log!("[HOLLOW-SECURITY] REJECTED carried bundle from {master} at accept time — falling back to lazy key exchange");
                }
            }
        }
    }

    // Into the DM room, never the first room the device is listed in: a copy sent to
    // a room the device already left parks at the relay until its next join of THAT
    // room, which can be a re-add long after a removal.
    let targets = friend_device_targets(&ws_room_peers, &peer_id_str, &master);
    for t in &targets {
        send_message_to_peer_in_room(ws_cmd_tx, &dm_room, t, friend_accept_msg(answered_at, own_list.clone()));
    }
    // ALWAYS queue the acceptance for redelivery, keyed by the requester's MASTER.
    // The requester's device can race the accept: it delivers the request, leaves
    // our inbox, and its DM-room join may not have populated `ws_room_peers` yet,
    // so `friend_device_targets` can be EMPTY here. Without a queue the accept is
    // lost and their row stays "pending outgoing" forever; the re-send is idempotent.
    pending_friend_accepts.insert(master.clone(), answered_at);
    hollow_log!(
        "[HOLLOW-FRIENDS] Accepted {master}: sent FriendAccept to {} device(s) now, queued for redelivery",
        targets.len()
    );

    // The DM room (`dm_room_code`, pure f(masters) so both sides compute the same
    // one) was joined above, before anything was addressed into it.

    // Push OUR profile and device list to the friend now, over the inbox or DM room
    // where they are reachable, so they learn our device-to-master mapping. We are
    // the ACCEPTER: if we never sent our own request, no FriendRequest handler on
    // their side pushed our list, so this is the path that delivers it.
    for t in &friend_device_targets(&ws_room_peers, &peer_id_str, &master) {
        send_own_profile_to_peer(
            &ws_cmd_tx, &ws_room_peers, server_states,
            local_peer_str, master_keypair, t,
            is_invisible,
            db_path, db_passphrase,
        );
    }

    let _ = event_tx.send(NetworkEvent::FriendRequestAccepted {
        peer_id: peer_id_str,
    }).await;
}

/// Handle `NodeCommand::RejectFriendRequest`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_reject_friend_request(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    peer_id_str: String,
    pending_friend_requests: &mut HashMap<String, i64>,
    pending_friend_accepts: &mut HashMap<String, i64>,
    db_path: &str,
    db_passphrase: &str,
) {
    // The UI may pass a DEVICE id (a pending incoming request is keyed under the
    // sender's device id until the device-list ingest re-keys it) or a master. Fold
    // any device-stranded row up to the master, then tombstone the master row as
    // "declined", so the decline sticks whichever key the request lives under.
    let master = super::resolver::resolve(&peer_id_str);
    hollow_log!("[HOLLOW-FRIENDS] Rejecting friend request from {peer_id_str} (master {master})");

    // CANCEL any pending outgoing REQUEST and queued ACCEPT for this person, since
    // rejecting supersedes them. In the MUTUAL case our own outgoing request was
    // still queued, and without this the request drain re-sends it after the reject,
    // the peer accepts, and the pair becomes friends behind the user's back.
    pending_friend_requests.remove(&master);
    pending_friend_requests.remove(&peer_id_str);
    pending_friend_accepts.remove(&master);
    pending_friend_accepts.remove(&peer_id_str);

    // Write a STICKY "declined" tombstone instead of deleting the row. The relay
    // inbox mailbox is TTL-only, so a DELETED row let the buffered request
    // re-deliver on every reboot and resurface in Incoming for the whole TTL. The
    // tombstone is what the anti-downgrade guard reads, and it PRESERVES the
    // original `requested_at` so that guard's freshness check works: a genuinely
    // NEWER request is strictly greater and still shows, and a re-add overwrites.
    let mut original_requested_at: i64 = 0;
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            // Fold any device-stranded row up to the master first (parity with the
            // accept/removal paths) so the tombstone lands on the one master key.
            if master != peer_id_str {
                let _ = store.migrate_friend_to_master(&peer_id_str, &master);
            }
            original_requested_at = store
                .get_friend_row(&master)
                .ok()
                .flatten()
                .map(|(_, _, requested_at)| requested_at)
                .unwrap_or(0);
            let _ = store.save_friend(&master, "declined", "", original_requested_at);
        }
    }

    // Answer the requester on EVERY leg that can reach it: the live fan to its
    // online devices AND a deposit into its own master-keyed mailbox. A
    // best-effort live send left an offline requester "pending outgoing" forever,
    // re-depositing the same request on every reconnect. The reject carries the
    // ORIGINAL requested_at, so a replay cannot delete a newer request.
    send_friend_reject(
        ws_cmd_tx, ws_room_peers, &peer_id_str, &master, original_requested_at,
        super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase),
    );
    leave_dm_room(ws_cmd_tx, &master_keypair.peer_id(), &master);

    let _ = event_tx.send(NetworkEvent::FriendRequestRejected {
        peer_id: peer_id_str,
    }).await;
}

/// Handle `NodeCommand::RemoveFriend`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_remove_friend(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
    peer_id_str: String,
    pending_friend_removals: &mut std::collections::HashSet<String>,
    pending_friend_requests: &mut HashMap<String, i64>,
    pending_friend_accepts: &mut HashMap<String, i64>,
    db_path: &str,
    db_passphrase: &str,
) {
    // The UI passes the friend's MASTER id, and the friend row is master-keyed, so
    // resolve here too and always delete the MASTER row: a raw device-id delete
    // silently no-ops against a master-keyed row. `resolve` is idempotent for a
    // single-device friend.
    let master = super::resolver::resolve(&peer_id_str);
    hollow_log!("[HOLLOW-FRIENDS] Removing friend {peer_id_str} (master {master})");

    // CANCEL any pending outgoing REQUEST and queued ACCEPT, since removing
    // supersedes them. Otherwise a queued request or accept re-fires on the peer's
    // next appearance, contradicts the removal, and the friendship flaps.
    pending_friend_requests.remove(&master);
    pending_friend_requests.remove(&peer_id_str);
    pending_friend_accepts.remove(&master);
    pending_friend_accepts.remove(&peer_id_str);

    // Delete the local row up-front, unconditionally: removal is a local-first
    // action and must take effect whether or not the peer is online to hear about
    // it. Also clean up any legacy device-stranded row so no duplicate survives.
    let mut ended_at = super::frame_auth::now_ms();
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        ended_at = removal_stamp(&store, &master, ended_at);
        note_removal(&store, &master, ended_at);
        let _ = store.save_setting(&removed_here_key(&master), &ended_at.to_string());
        let _ = store.remove_friend(&master);
        if master != peer_id_str {
            let _ = store.remove_friend(&peer_id_str);
        }
    }
    share_removal_with_siblings(ws_cmd_tx, ws_room_peers, local_peer_str, device_peer_id, &master, ended_at, None);

    // Notify the friend. The bare master authenticates as NO socket, so fan the
    // FriendRemove to every online device of theirs. If none are reachable, queue
    // a tombstone keyed by the MASTER plus a pending entry; the drain resolves a
    // reconnecting device to its master to match it.
    let targets = friend_device_targets(&ws_room_peers, &peer_id_str, &master);
    if targets.is_empty() {
        pending_friend_removals.insert(master.clone());
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            let _ = store.save_friend(&master, "removed", "outgoing", 0);
        }
        // A removed row never rejoins the DM room where the queue would meet them,
        // so the removal also waits in their mailbox for their next boot.
        let inbox_room = format!("inbox:{master}");
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom { room_code: inbox_room.clone() });
        send_message_to_peer_in_room(ws_cmd_tx, &inbox_room, &master, HavenMessage::FriendRemove { at: Some(ended_at) });
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: inbox_room });
        hollow_log!("[HOLLOW-FRIENDS] Friend {master} not reachable, queued removal and deposited it in inbox:{master}");
    } else {
        for t in &targets {
            send_message_to_peer(
                &ws_cmd_tx, &ws_room_peers,
                t, HavenMessage::FriendRemove { at: Some(ended_at) },
            );
        }
        hollow_log!("[HOLLOW-FRIENDS] Sent FriendRemove for {master} to {} device(s)", targets.len());
    }

    // After the sends: the sealer keeps our commands in order, so the relay forwards
    // the removal before it drops us from the room.
    leave_dm_room(ws_cmd_tx, local_peer_str, &master);

    let _ = event_tx.send(NetworkEvent::FriendRemoved {
        peer_id: master,
    }).await;
}

/// Handle `NodeCommand::SendTypingIndicator`.
pub(crate) fn handle_send_typing_indicator(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    mls: &mut Option<MlsManager>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    crypto_store: &crate::crypto::CryptoStore,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
) {
    let msg = HavenMessage::TypingIndicator {
        server_id: server_id.clone(),
        channel_id: channel_id.clone(),
    };

    if server_id.is_empty() {
        // DM typing: `channel_id` is the recipient's MASTER id, and a master
        // authenticates as NO socket, so `send_message_to_peer(master)` finds no room
        // and silently drops. Fan out to the recipient's DEVICES exactly like a DM: the
        // set is `devices_for(master)` UNION every peer in the DM room resolving to
        // that master, since live presence is authoritative and robust to a stale
        // stored list. For a single-device recipient the set is just the master id.
        let recipient_master = super::resolver::resolve(&channel_id);
        let dm_room = super::types::dm_room_code(local_peer_str, &recipient_master);
        let mut targets: std::collections::HashSet<String> =
            super::resolver::devices_for(&recipient_master).into_iter().collect();
        if let Some(peers) = ws_room_peers.get(&dm_room) {
            for p in peers {
                if super::resolver::resolve(p) == recipient_master {
                    targets.insert(p.clone());
                }
            }
        }
        // Fallback for a single-device recipient (no device links): send to the
        // master id as-is — it IS the device that authenticates.
        if targets.is_empty() {
            targets.insert(recipient_master.clone());
        }
        let mut sent_to = 0u32;
        for target in &targets {
            // Skip the bare master only when we also have real device ids (it
            // authenticates as nothing); keep it in the single-device fallback.
            if target == &recipient_master && targets.len() > 1 {
                continue;
            }
            // Route into the deterministic DM room (not a first-match lookup):
            // the target may be co-present in several rooms and the first match
            // could be one it has since left, silently losing the typing frame.
            if super::crypto_handler::ws_room_for_peer(ws_room_peers, target).is_some() {
                super::olm_lane::carry(
                    ws_cmd_tx, target, Some(&dm_room), &msg, super::olm_lane::NoSession::Drop,
                );
                sent_to += 1;
            }
        }
        hollow_log!(
            "[HOLLOW-TYPING] DM typing → master {recipient_master}: sent to {sent_to} device(s)"
        );
    } else {
        // Channel typing: an MLS broadcast to the group, PLUS an Olm copy to exactly
        // the online member devices that hold no leaf in our group.
        //
        // COMPLEMENT rule, not `if !mls_ok`: our own encrypt succeeding says nothing
        // about whether a given member can DECRYPT, and a member with no leaf would
        // never see "typing" as long as anybody else's leaf existed. A fully formed
        // group costs zero extra frames, because the leaf-less set is then empty.
        let mls_ok = mls.as_ref().is_some_and(|m| m.has_group(&server_id));
        hollow_log!("[HOLLOW-TYPING] Channel typing send for {server_id}/{channel_id} (mls={mls_ok})");
        if mls_ok {
            let envelope = MessageEnvelope::Typing { sid: server_id.clone(), cid: channel_id.clone() };
            if let Err(e) = send_mls_broadcast(mls.as_mut().unwrap(), ws_cmd_tx, &server_id, &envelope, crypto_store, server_states.get(&server_id)) {
                hollow_log!("[HOLLOW-MLS] Typing broadcast failed: {e}");
            }
        }
        if let Some(server) = server_states.get(&server_id) {
            let leafless = super::crypto_handler::leafless_member_devices(
                mls, &server_id, server, ws_room_peers, local_peer_str,
            );
            if let Some(json) = super::olm_lane::carried_json(&msg).filter(|_| !leafless.is_empty()) {
                hollow_log!("[HOLLOW-TYPING] Olm typing copy to {} leaf-less device(s)", leafless.len());
                for dev in &leafless {
                    super::olm_lane::carry_json(ws_cmd_tx, dev, None, json.clone(), super::olm_lane::NoSession::Drop);
                }
            }
        }
    }
}

/// Handle `NodeCommand::SetInvisible`: tell every connected device of a friend or
/// a co-member, the people who show our presence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_set_invisible(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    local_peer_str: &str,
    invisible: bool,
    is_invisible: &mut bool,
    db_path: &str,
    db_passphrase: &str,
) {
    *is_invisible = invisible;
    let status = if invisible { "invisible" } else { "online" };
    hollow_log!("[HOLLOW-STATUS] Setting invisible={invisible}, broadcasting status={status}");
    let Some(json) = super::olm_lane::carried_json(&HavenMessage::StatusUpdate { status: status.to_string() }) else {
        return;
    };
    let friends: std::collections::HashSet<String> = super::crypto_handler::accepted_friend_entries(db_path, db_passphrase)
        .into_iter()
        .map(|f| super::resolver::resolve(&f.peer_id))
        .collect();
    let mut sent_to = std::collections::HashSet::new();
    for peers in ws_room_peers.values() {
        for peer in peers {
            if super::resolver::same_identity(peer, local_peer_str) || !sent_to.insert(peer.clone()) {
                continue;
            }
            let master = super::resolver::resolve(peer);
            if friends.contains(&master) || server_states.values().any(|s| s.is_member(&master)) {
                super::olm_lane::carry_json(ws_cmd_tx, peer, None, json.clone(), super::olm_lane::NoSession::Drop);
            }
        }
    }
}

/// Handle `NodeCommand::UpdateProfile`.
pub(crate) async fn handle_update_profile(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    mls: &mut Option<MlsManager>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    crypto_store: &crate::crypto::CryptoStore,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    display_name: String,
    status: String,
    about_me: String,
    avatar_bytes: Option<Vec<u8>>,
    banner_bytes: Option<Vec<u8>>,
    is_invisible: bool,
    twitch_username: String,
    showcase_board: Option<String>,
    showcase_assets: Option<Vec<u8>>,
    avatar_frame: Option<String>,
    avatar_anim: Option<String>,
    banner_anim: Option<String>,
    support_creds: Option<String>,
    name_color: Option<String>,
    background: Option<String>,
    db_path: &str,
    db_passphrase: &str,
) {
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    // An edit outranks every copy this device holds, even one a sibling with a clock
    // ahead of ours stamped: a stored row never yields to an older stamp. A planted
    // stamp past any honest one is replaced instead of outranked.
    let now = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|db| db.load_profile_light(local_peer_str).ok().flatten())
        .map(|p| p.updated_at)
        .filter(|at| *at <= crate::storage::messages::stored_profile_stamp_limit())
        .map_or(wall, |at| wall.max(at.saturating_add(1)));

    // None = no change → empty string. Some(empty) = clear → "CLEAR". Some(data) = base64.
    let avatar_b64 = match &avatar_bytes {
        None => String::new(),
        Some(b) if b.is_empty() => "CLEAR".to_string(),
        Some(b) => base64::engine::general_purpose::STANDARD.encode(b),
    };
    let banner_b64 = match &banner_bytes {
        None => String::new(),
        Some(b) if b.is_empty() => "CLEAR".to_string(),
        Some(b) => base64::engine::general_purpose::STANDARD.encode(b),
    };
    let showcase_assets_b64 = match &showcase_assets {
        None => String::new(),
        Some(b) if b.is_empty() => "CLEAR".to_string(),
        Some(b) => base64::engine::general_purpose::STANDARD.encode(b),
    };

    // Save our own profile to DB, then hash the STORED blobs — the params may be
    // None = "unchanged", so the advertised hashes must describe what's persisted.
    // Same for the showcase board: broadcast the STORED value so receivers
    // converge even when this update didn't touch the board.
    let (
        avatar_hash, banner_hash, stored_showcase, stored_assets_hash, stored_frame,
        stored_avatar_anim, stored_banner_anim, stored_support_creds, stored_name_color, stored_background,
    ) = {
        let mut stored = (
            String::new(), String::new(), String::new(), String::new(), String::new(),
            String::new(), String::new(), String::new(), String::new(), None,
        );
        if let Ok(db) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            if let Err(e) = db.save_profile(
                &local_peer_str, &display_name, &status, &about_me, now,
                avatar_bytes.as_deref(), banner_bytes.as_deref(), &twitch_username,
                showcase_board.as_deref(), showcase_assets.as_deref(),
                None, // proof written below, once the stored blob's hash is known
                avatar_frame.as_deref(), avatar_anim.as_deref(), banner_anim.as_deref(),
                support_creds.as_deref(),
            ) {
                hollow_log!("[HOLLOW-SWARM] Failed to save own profile: {e}");
            }
            // Onto the row just stamped `now`; `None` keeps what the row holds.
            if let Some(color) = name_color.as_deref() {
                if super::name_color::valid_own(color) {
                    let _ = db.set_name_color(local_peer_str, color, None, now);
                } else {
                    hollow_log!("[HOLLOW-PROFILE] Ignored a malformed name colour from our own UI");
                }
            }
            if let Some(value) = background.as_deref() {
                if super::profile_background::may_publish(&db, value) {
                    let _ = db.set_background(local_peer_str, value, None, now);
                    super::profile_background::pin_own(&db, value);
                } else {
                    hollow_log!("[HOLLOW-PROFILE] Ignored a background from our own UI: malformed, or its pictures are not here");
                }
            }
            if let Ok(Some(p)) = db.load_profile(local_peer_str) {
                let background = p.background_to_announce().map(|(value, at)| (value.to_string(), at));
                stored = (
                    profile_blob_hash(p.avatar_bytes.as_deref()),
                    profile_blob_hash(p.banner_bytes.as_deref()),
                    p.showcase_board,
                    profile_blob_hash(p.showcase_assets.as_deref()),
                    p.avatar_frame,
                    p.avatar_anim,
                    p.banner_anim,
                    p.support_creds,
                    p.name_color,
                    background,
                );
            }
        }
        stored
    };

    // Every field signed, AFTER the save and reload: an unchanged blob arrives as
    // None, so only the STORED blobs' hashes describe what receivers check against.
    let (profile_sig, profile_pk) = super::crypto_handler::sign_profile(
        master_keypair, local_peer_str, now,
        &super::crypto_handler::ProfileFields {
            display_name: &display_name,
            status: &status,
            about_me: &about_me,
            twitch_username: &twitch_username,
            avatar_hash: &avatar_hash,
            banner_hash: &banner_hash,
            showcase_board: &stored_showcase,
            showcase_assets_hash: &stored_assets_hash,
            avatar_frame: &stored_frame,
            avatar_anim: &stored_avatar_anim,
            banner_anim: &stored_banner_anim,
        },
    );

    // Build our master-signed device list so friends learn (tamper-proof) which
    // device peer_ids resolve to us (multi-device, Phase 6).
    let device_list = super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase);

    // The credentials field carries its OWN master signature, over the field we are
    // about to send and the timestamp we send it with (see `verify_support_creds_sig`).
    let support_creds_sig = super::crypto_handler::sign_support_creds(
        master_keypair, local_peer_str, now, Some(&stored_support_creds),
    );
    // The name colour too, under its own signature for exactly this profile.
    let name_color_sig = super::name_color::sign(
        master_keypair, local_peer_str, now, profile_sig.as_deref(), Some(&stored_name_color),
    );

    let background = stored_background.and_then(|(value, at)| {
        super::profile_background::own_field(master_keypair, local_peer_str, now, profile_sig.as_deref(), &value, at)
    });

    // Our card rides along (D6).
    let card = super::profile_card::own_card(master_keypair, db_path, db_passphrase);
    let stream_overlay = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|st| super::overlay::own_field(&st, local_peer_str));
    // Over MLS to each server we share, then over Olm to everyone MLS did not reach.
    let envelope = MessageEnvelope::ProfileUpdate {
        display_name: display_name.clone(),
        status: status.clone(),
        about_me: about_me.clone(),
        updated_at: now,
        avatar_b64: avatar_b64.clone(),
        banner_b64: banner_b64.clone(),
        is_invisible,
        twitch_username: twitch_username.clone(),
        device_list: device_list.clone(),
        avatar_hash: avatar_hash.clone(),
        banner_hash: banner_hash.clone(),
        showcase_board: Some(stored_showcase.clone()),
        showcase_assets_b64: showcase_assets_b64.clone(),
        showcase_assets_hash: stored_assets_hash.clone(),
        avatar_frame: Some(stored_frame.clone()),
        avatar_anim: Some(stored_avatar_anim.clone()),
        banner_anim: Some(stored_banner_anim.clone()),
        support_creds: Some(stored_support_creds.clone()),
        support_creds_sig: support_creds_sig.clone(),
        name_color: Some(stored_name_color.clone()),
        name_color_sig: name_color_sig.clone(),
        background: background.clone(),
        profile_sig: profile_sig.clone(),
        profile_pk: profile_pk.clone(),
        card: card.clone().map(Box::new),
        stream_overlay: stream_overlay.clone().map(Box::new),
    };
    let mut mls_reached: std::collections::HashSet<String> = std::collections::HashSet::new();
    for sid in server_states.keys() {
        let mls_ok = mls.as_ref().is_some_and(|m| m.has_group(sid));
        if mls_ok {
            if let Err(e) = send_mls_broadcast(mls.as_mut().unwrap(), ws_cmd_tx, sid, &envelope, crypto_store, server_states.get(sid)) {
                hollow_log!("[HOLLOW-MLS] Profile broadcast to server {sid} failed: {e}");
            } else {
                // Track members ACTUALLY reached via MLS so we skip them in
                // plaintext. "Reached" = holds at least one LEAF in this group,
                // not "is listed in `state.members`": our encrypt succeeding says
                // nothing about whether a member can decrypt, and marking every
                // member reached is how a leaf-less member never got the plaintext
                // copy either. Leaf ids are DEVICE ids; `mls_reached` is master-keyed.
                if let Some(m) = mls.as_ref() {
                    for dev in m.group_members(sid) {
                        mls_reached.insert(super::resolver::resolve(&dev));
                    }
                }
            }
        }
    }
    let card_list = device_list.clone();
    let msg = HavenMessage::ProfileUpdate {
        display_name: display_name.clone(),
        status: status.clone(),
        about_me: about_me.clone(),
        updated_at: now,
        avatar_b64: avatar_b64.clone(),
        banner_b64: banner_b64.clone(),
        is_invisible,
        twitch_username: twitch_username.clone(),
        device_list,
        avatar_hash,
        banner_hash,
        showcase_board: Some(stored_showcase),
        showcase_assets_b64,
        showcase_assets_hash: stored_assets_hash,
        avatar_frame: Some(stored_frame),
        avatar_anim: Some(stored_avatar_anim),
        banner_anim: Some(stored_banner_anim),
        support_creds: Some(stored_support_creds),
        support_creds_sig,
        name_color: Some(stored_name_color),
        name_color_sig,
        background,
        profile_sig,
        profile_pk,
        card: card.clone().map(Box::new),
        stream_overlay: stream_overlay.map(Box::new),
    };
    // The whole update to our own devices, friends and co-members, the card to either
    // side of a pending friend request, nothing to anyone else.
    let room_peers: std::collections::HashSet<String> =
        ws_room_peers.values().flat_map(|peers| peers.iter().cloned()).collect();
    let mut carried = 0usize;
    for peer in &room_peers {
        // `mls_reached` holds MASTER member keys and `peer` is a room DEVICE id. Our
        // own master is always in it, so our own devices take the carried copy: one
        // without a leaf, or an epoch behind, would never hear the edit.
        let own = super::resolver::same_identity(peer, local_peer_str);
        if peer == local_peer_str
            || peer == device_peer_id
            || (!own && (mls_reached.contains(peer) || mls_reached.contains(&super::resolver::resolve(peer))))
            || send_tombstone_if_revoked(ws_cmd_tx, ws_room_peers, local_peer_str, peer, db_path, db_passphrase)
        {
            continue;
        }
        let out = match profile_audience(server_states, local_peer_str, peer, db_path, db_passphrase) {
            Audience::Full => Some((msg.clone(), super::olm_lane::NoSession::Queue)),
            Audience::Card => card.clone().and_then(|card| {
                let lane = crate::storage::MessageStore::lease(db_path, db_passphrase).ok().map(|st| card_lane_for(&st, peer))?;
                Some((HavenMessage::ProfileCard { card, avatar_b64: String::new(), device_list: card_list.clone() }, lane))
            }),
            Audience::None => None,
        };
        if let Some((out, lane)) = out {
            super::olm_lane::carry(ws_cmd_tx, peer, None, &out, lane);
            carried += 1;
        }
    }
    hollow_log!("[HOLLOW-PROFILE] Profile update carried to {carried} peer(s), MLS reached {}", mls_reached.len());

    let _ = event_tx.send(NetworkEvent::ProfileUpdated {
        peer_id: local_peer_str.to_string(),
    }).await;
}

/// Persist an incoming profile under the sender's MASTER identity.
///
/// Profiles must be keyed by the master, not the raw sender DEVICE id: presence
/// and the UI collapse an identity to its master, so a device-keyed profile
/// would never be read for the collapsed person, and a second device would write
/// a SEPARATE row.
///
/// EMPTY-PROFILE GUARD: a freshly-imported device holds the master KEY but none
/// of its profile CONTENT, so it broadcasts a blank profile. An empty incoming
/// `display_name` against a populated stored profile SKIPS the write. Returns the
/// master key it was (or would be) stored under, plus whether a save happened.
#[allow(clippy::too_many_arguments)]
/// Byte ceilings for the signed profile text: four bytes for each character of the
/// UI's 32/48/128-character limits, so every name the editor allows fits. The
/// same numbers live in Dart (`message_limits.dart`).
pub(crate) const PROFILE_NAME_MAX_BYTES: usize = 128;
pub(crate) const PROFILE_STATUS_MAX_BYTES: usize = 192;
pub(crate) const PROFILE_ABOUT_MAX_BYTES: usize = 512;
pub(crate) const PROFILE_TWITCH_MAX_BYTES: usize = 64;

/// True when any signed profile field is over its ceiling. The whole profile is
/// then refused on every path, never cut: a cut field no longer matches its
/// signature, so every copy relayed from it fails too (N3).
pub(crate) fn profile_text_oversized(display_name: &str, status: &str, about_me: &str, twitch_username: &str) -> bool {
    display_name.len() > PROFILE_NAME_MAX_BYTES
        || status.len() > PROFILE_STATUS_MAX_BYTES
        || about_me.len() > PROFILE_ABOUT_MAX_BYTES
        || twitch_username.len() > PROFILE_TWITCH_MAX_BYTES
}

/// Receive gate for a peer's profile still (PROFILE-1). The ONE validator, on
/// every path that stores avatar or banner bytes somebody else sent us.
///
/// `None` in means nothing was offered and `None` out means PRESERVE what we
/// hold, so a refusal and an absence land in the same place on purpose: a blob
/// we will not accept must never blank the one already stored. `Some(&[])` is
/// the owner's explicit CLEAR and is not an image, so it goes straight through.
///
/// SECURITY: these bytes are decoded later, so unchecked they let a peer park
/// arbitrary bytes in our database and pick the moment we decode a bomb out of them.
pub(crate) fn gated_profile_image<'a>(
    master: &str,
    what: &str,
    max_bytes: usize,
    bytes: Option<&'a [u8]>,
) -> Option<&'a [u8]> {
    let raw = bytes?;
    if raw.is_empty() {
        return Some(raw);
    }
    if raw.len() > max_bytes {
        hollow_log!(
            "[HOLLOW-SECURITY] REJECTED profile image from {master}: {what} is {} bytes, over the {max_bytes} cap",
            raw.len()
        );
        return None;
    }
    match super::image_convert::validate_remote_image_header(raw) {
        Ok(_) => Some(raw),
        Err(why) => {
            hollow_log!("[HOLLOW-SECURITY] REJECTED profile image from {master}: {what} {why}");
            None
        }
    }
}

pub(crate) fn save_incoming_profile(
    sender_peer_id: &str,
    display_name: &str,
    status: &str,
    about_me: &str,
    updated_at: i64,
    avatar_bytes: Option<&[u8]>,
    banner_bytes: Option<&[u8]>,
    twitch_username: &str,
    showcase_board: Option<&str>,
    showcase_assets: Option<&[u8]>,
    proof: Option<crate::storage::ProfileProof<'_>>,
    avatar_frame: Option<&str>,
    avatar_anim: Option<&str>,
    banner_anim: Option<&str>,
    // RAW: sanitized HERE, against the resolved master, because the
    // credential's signature binds the master peer id and this is the one
    // place every ingest path already has it.
    support_creds: Option<&str>,
    // The MASTER's signature over that raw field. See [`gated_support_creds`].
    support_creds_sig: Option<&str>,
    // The RAW name colour and its master signature; see [`super::name_color::gated`].
    (name_color, name_color_sig): (Option<&str>, Option<&str>),
    // The RAW background field; see [`super::profile_background::gated`].
    background: Option<&super::types::BackgroundField>,
    // The stream overlay field, signed on its own; see [`super::overlay::ingest_field`].
    stream_overlay: Option<&super::types::OverlayField>,
    // The frame's [`super::frame_auth::stamp_ceiling`].
    ceiling: i64,
    db_path: &str,
    db_passphrase: &str,
) -> (String, bool) {
    let master = super::resolver::resolve(sender_peer_id);
    // SECURITY: no verified owner proof, no stored profile. The plaintext
    // ProfileUpdate fallback is a JSON body the relay can rewrite in flight. The
    // caller has already ingested the sender's device list, which is separately
    // master-signed, so presence collapse is unaffected by this refusal.
    let Some(proof) = proof else {
        return (master, false);
    };
    if profile_from_the_future(&master, updated_at, ceiling) {
        return (master, false);
    }
    let Ok(db) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return (master, false);
    };
    // Before the empty-profile guard: the field stands on its own signature, and a
    // profile-less sibling's toggles are still ours.
    let field_kept = super::overlay::ingest_field(&db, &master, stream_overlay, ceiling, Some(sender_peer_id));
    // Don't blank a populated identity profile with an empty one from a
    // profile-less sibling device.
    if display_name.trim().is_empty() {
        if let Ok(Some(existing)) = db.load_profile(&master) {
            if !existing.display_name.trim().is_empty() {
                hollow_log!(
                    "[HOLLOW-PROFILE] Skipped empty profile from {sender_peer_id} — keeping populated profile for master {master}"
                );
                return (master, false);
            }
        }
    }
    // The ONE gate for the support credential field (wiki
    // `security_write_gates.md`): the field's own master signature first, then
    // the entry validator, which verifies every entry against the pinned root
    // and THIS master and drops the rest in silence.
    let support_creds = gated_support_creds(
        &db, &master, updated_at, support_creds, support_creds_sig, Some(proof.pk),
    );
    // The ONE gate for the name colour: its own master signature for THIS profile.
    let name_color = super::name_color::gated(&master, updated_at, proof.sig, name_color, name_color_sig, Some(proof.pk));
    let background = super::profile_background::gated(&master, updated_at, proof.sig, proof.pk, background);
    // PROFILE-1: the stills are the one part of an incoming profile that is
    // raw remote BYTES rather than a bounded string or a hash. A refused blob
    // preserves whatever we already stored.
    let avatar_bytes = gated_profile_image(
        &master, "avatar", super::image_convert::PROFILE_AVATAR_RECV_MAX_BYTES, avatar_bytes,
    );
    let banner_bytes = gated_profile_image(
        &master, "banner", super::image_convert::PROFILE_BANNER_RECV_MAX_BYTES, banner_bytes,
    );
    // Every blob is signed by hash. Bytes that do not hash to it are not the
    // owner's, so they are dropped and what we stored is kept (N1).
    let avatar_bytes = signed_blob(&master, "avatar", avatar_bytes, proof.avatar_hash);
    let banner_bytes = signed_blob(&master, "banner", banner_bytes, proof.banner_hash);
    let showcase_assets = signed_blob(&master, "showcase assets", showcase_assets, proof.assets_hash);
    match db.save_profile(
        &master, display_name, status, about_me, updated_at,
        avatar_bytes, banner_bytes, twitch_username, showcase_board,
        showcase_assets, Some(proof), avatar_frame, avatar_anim, banner_anim,
        support_creds.as_deref(),
    ) {
        // A profile older than the stored one is not saved, and nothing downstream
        // (the member display names) may act on it as if it were (N2).
        Ok(written) => {
            // Only onto a row holding this very profile (`set_name_color` checks the
            // stamp and the profile signature), so an older or a sibling profile's
            // colour never lands.
            if let (Some(color), Some(sig)) = (name_color.as_ref(), name_color_sig) {
                let signed = crate::storage::SignedField { sig, value: color.signed.as_deref(), profile_sig: proof.sig };
                let _ = db.set_name_color(&master, &color.shown, Some(signed), updated_at);
            }
            if let Some(bg) = background {
                let signed = crate::storage::SignedField { sig: bg.sig, value: bg.signed, profile_sig: proof.sig };
                let _ = db.set_background(&master, bg.shown, Some((signed, bg.at)), updated_at);
            }
            // A first profile made the row the field lives on.
            if written && !field_kept {
                super::overlay::ingest_field(&db, &master, stream_overlay, ceiling, Some(sender_peer_id));
            }
            (master, written)
        }
        Err(e) => {
            hollow_log!("[HOLLOW-PROFILE] Failed to save incoming profile for {master}: {e}");
            (master, false)
        }
    }
}

/// Whether a profile or card of `master` is stamped past what its frame can honestly
/// carry: stored, it would outrank every edit its owner makes after it.
pub(crate) fn profile_from_the_future(master: &str, updated_at: i64, ceiling: i64) -> bool {
    let ahead = updated_at > ceiling;
    if ahead {
        hollow_log!("[HOLLOW-SECURITY] REJECTED a profile of {master} stamped past its frame (updated_at={updated_at})");
    }
    ahead
}

/// `bytes` when they are the blob the owner signed by `signed_hash` (or a clear).
fn signed_blob<'a>(master: &str, what: &str, bytes: Option<&'a [u8]>, signed_hash: &str) -> Option<&'a [u8]> {
    bytes.filter(|b| {
        let matches = b.is_empty() || profile_blob_hash(Some(b)) == signed_hash;
        if !matches {
            hollow_log!("[HOLLOW-SECURITY] DROPPED {what} for {master}: the bytes do not match the signed hash");
        }
        matches
    })
}

/// Masters we have already complained about once, so a stripped field on a
/// reconnect storm is one line in the log rather than hundreds.
fn creds_sig_complaints() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Receive-side gate for `support_creds` and its signature: the ONE place the
/// field is decided (wiki `security_write_gates.md`).
///
/// Returns the value to store; `None` = PRESERVE whatever we already hold.
/// Refusing and clearing are opposite outcomes here, and every refusal below
/// preserves.
///
/// * `None` in -> `None` out. An update that did not touch the field at all.
/// * an announce OLDER than the row we hold -> `None` out, signature or not,
///   so a relay cannot replay a genuine older announce (from before the holder
///   redeemed anything) to clear the marks. The profile row's own freshness
///   guard tolerates 24 hours of backdating, so this field needs its own rule.
/// * no VALID signature -> `None` out. The field is accepted ONLY under a
///   signature by the master it claims to describe, `Some("")` included: the
///   explicit clear is the single most useful thing for a relay to forge.
/// * a VALID signature -> the field, through the entry validator.
///
/// Trust-on-first-use was tried and rejected: a per-master pin could never be
/// set on a master whose FIRST announce was stripped, so an attacker present
/// for the first use kept that master on the unsigned branch permanently.
fn gated_support_creds(
    db: &crate::storage::MessageStore,
    master: &str,
    updated_at: i64,
    raw: Option<&str>,
    support_creds_sig: Option<&str>,
    profile_pk: Option<&str>,
) -> Option<String> {
    let raw = raw?;
    if let Ok(Some(stored)) = db.load_profile(master) {
        if updated_at < stored.updated_at && stored.updated_at <= crate::storage::messages::stored_profile_stamp_limit() {
            return None;
        }
    }
    if !super::crypto_handler::verify_support_creds_sig(
        master, updated_at, raw, support_creds_sig, profile_pk,
    ) {
        if let Ok(mut seen) = creds_sig_complaints().lock() {
            if seen.insert(master.to_string()) {
                hollow_log!(
                    "[HOLLOW-SECURITY] REFUSED the support credential field from {master} — no valid signature over it; keeping what we stored"
                );
            }
        }
        return None;
    }
    super::support_creds::sanitize_incoming_support_creds(Some(raw), master)
}

/// Receive-side backstop for the showcase board JSON (UI cap is 8 KB; this is
/// "slightly above" per the profile-field cap pattern). Truncating JSON would
/// corrupt it, so an oversized board is treated as ABSENT — the receiver keeps
/// whatever it already stored.
pub(crate) fn sanitize_incoming_showcase(showcase_board: Option<&str>) -> Option<&str> {
    match showcase_board {
        Some(s) if s.len() > 16 * 1024 => None,
        other => other,
    }
}

/// Receive-side gate for an avatar frame ID (issue #54). A frame ID is one of
/// exactly three shapes and nothing else ever reaches the DB:
///   * `""`         — cleared,
///   * `b:<hue>`    — a built-in procedural frame, hue 0-359,
///   * 64-hex       — an asset-rail blob hash.
///
/// Anything else is treated as ABSENT (`None` = preserve what we stored),
/// which is also what an old client sends. This is the only place the value
/// is validated, so the renderer can trust the three shapes: it keys a network
/// PULL, and the profile signature proves only who chose the string, so an
/// unvalidated one is a request-anything primitive.
pub(crate) fn sanitize_incoming_frame(avatar_frame: Option<&str>) -> Option<&str> {
    match avatar_frame {
        Some("") => Some(""),
        Some(s) if valid_avatar_frame_id(s) => Some(s),
        _ => None,
    }
}

/// Receive-side gate for an ANIMATED avatar/banner reference. Exactly two
/// shapes reach the DB:
///   * `""`   - no animated variant (or cleared),
///   * 64-hex - an asset-rail blob hash.
///
/// Anything else is ABSENT (`None` = preserve what we stored), which is also
/// what an old client sends. Same reasoning as [`sanitize_incoming_frame`]:
/// this value keys a network PULL, so an unvalidated string would be a
/// request-anything primitive. Signed like every profile field (`hollow-profile2`).
pub(crate) fn sanitize_incoming_anim(anim: Option<&str>) -> Option<&str> {
    match anim {
        Some("") => Some(""),
        Some(s) if crate::crdt::valid_emote_hash(s) => Some(s),
        _ => None,
    }
}

/// Whether `id` is a usable avatar frame reference (never `""`).
pub(crate) fn valid_avatar_frame_id(id: &str) -> bool {
    if let Some(hue) = id.strip_prefix("b:") {
        // Canonical decimal only: no leading zeros, so one frame has exactly
        // one ID and "b:12" can never sit beside "b:012" as a second entry.
        return !hue.is_empty()
            && hue.len() <= 3
            && hue.bytes().all(|b| b.is_ascii_digit())
            && (hue == "0" || !hue.starts_with('0'))
            && hue.parse::<u32>().is_ok_and(|h| h < 360);
    }
    crate::crdt::valid_emote_hash(id)
}

/// Verify the owner proof on a profile arriving via `ProfileUpdate` (MLS or Olm).
/// `None` = the PROFILE FIELDS must not be stored.
///
/// REQUIRED, not tolerated, over every field a receiver stores (N1): a stored proof
/// is what makes the profile relayable, so it may never cover less than the row.
///
/// **This gates the profile fields ONLY.** The caller ingests the sender's signed
/// DEVICE LIST first and independently: that list stands on its own two gates, and it
/// must run first because this verifies against `resolve(sender_peer_id)`. A node with
/// no profile row still announces a device list, and that announce is what collapses
/// its devices into one online identity, so gating it here would break presence.
pub(crate) fn verified_profile_proof(
    sender_peer_id: &str,
    updated_at: i64,
    fields: &super::crypto_handler::ProfileFields,
    profile_sig: Option<&str>,
    profile_pk: Option<&str>,
) -> Option<(String, String)> {
    let master = super::resolver::resolve(sender_peer_id);
    let (Some(sig), Some(pk)) = (profile_sig, profile_pk) else {
        hollow_log!("[HOLLOW-SECURITY] REJECTED profile fields from {sender_peer_id} (master {master}) — NO owner signature (device list, if any, still ingested)");
        return None;
    };
    if !super::crypto_handler::verify_profile_signature(&master, updated_at, fields, Some(sig), Some(pk)) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED profile fields from {sender_peer_id} (master {master}) — owner signature INVALID");
        return None;
    }
    Some((sig.to_string(), pk.to_string()))
}

/// Hex SHA-256 of a profile blob; empty string when there is no blob.
pub(crate) fn profile_blob_hash(bytes: Option<&[u8]>) -> String {
    match bytes {
        Some(b) if !b.is_empty() => {
            use sha2::{Digest, Sha256};
            hex::encode(Sha256::digest(b))
        }
        _ => String::new(),
    }
}

//// How much of our profile a peer may see (A28).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Audience {
    /// Our own devices, friends and the members of a server we share.
    Full,
    /// Either side of a pending friend request: the card, name and avatar only.
    Card,
    /// Anyone else.
    None,
}

/// How our card reaches a pending friend's device: a request of ours may start the key
/// exchange; a stranger's request to us never does (HOL-SEC-236), so the card rides only
/// a session the requester built. Its mailbox copy (`deposit_own_card`) needs none.
pub(crate) fn card_lane(ours: bool) -> super::olm_lane::NoSession {
    if ours { super::olm_lane::NoSession::Queue } else { super::olm_lane::NoSession::Drop }
}

/// [`card_lane`] for `peer` by its friend row.
fn card_lane_for(store: &crate::storage::MessageStore, peer: &str) -> super::olm_lane::NoSession {
    let row = store.get_friend_status_direction(&super::resolver::resolve(peer)).ok().flatten();
    card_lane(row.is_some_and(|(status, direction)| status == "pending" && direction == "outgoing"))
}

/// What the device `peer` may see of our profile.
pub(crate) fn profile_audience(
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    peer: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Audience {
    profile_audience_known(server_states, local_master, peer).unwrap_or_else(|| {
        let status = crate::storage::MessageStore::lease(db_path, db_passphrase)
            .ok()
            .and_then(|st| st.get_friend_status(&super::resolver::resolve(peer)).ok().flatten());
        audience_by_friend_status(status.as_deref())
    })
}

/// [`profile_audience`] for a caller that already holds `store` open.
pub(crate) fn profile_audience_in(
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    peer: &str,
    store: &crate::storage::MessageStore,
) -> Audience {
    profile_audience_known(server_states, local_master, peer).unwrap_or_else(|| {
        audience_by_friend_status(store.get_friend_status(&super::resolver::resolve(peer)).ok().flatten().as_deref())
    })
}

/// [`profile_audience`] as far as the in-memory state decides it; `None` when only
/// the friend row can tell.
pub(crate) fn profile_audience_known(
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    peer: &str,
) -> Option<Audience> {
    if super::resolver::is_revoked(peer) {
        return Some(Audience::None);
    }
    super::voice_handler::data_channel_peer_known(server_states, local_master, peer)
        .map(|allowed| if allowed { Audience::Full } else { Audience::None })
}

/// The audience the friend row gives a peer the in-memory state could not place.
pub(crate) fn audience_by_friend_status(status: Option<&str>) -> Audience {
    match status {
        Some("accepted") => Audience::Full,
        Some("pending") => Audience::Card,
        _ => Audience::None,
    }
}

/// Send our own profile to a specific peer, as much of it as that peer may see.
///
/// LIGHT by default: avatar and banner ride as EMPTY strings ("no change" under
/// the receiver's COALESCE save) plus content hashes, and a receiver whose
/// cached blobs do not match pulls the full profile ONCE via ProfileRequest.
/// That keeps the many re-announce paths at about 1 KB instead of re-shipping
/// megabytes of unchanged avatar and banner on every reconnect.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_own_profile_to_peer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    target_peer: &str,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    send_own_profile_inner(
        ws_cmd_tx, ws_room_peers, server_states, local_peer_str, master_keypair,
        target_peer, is_invisible, db_path, db_passphrase, false, None, None,
    );
}

/// Light profile announce addressed into an EXPLICIT room, so the relay buffers
/// it for a recipient who is not online at all.
///
/// The accepter needs this: the requester learned OUR master from the carried
/// request and we must teach it the reverse, but the normal announce is a
/// `ws_room_for_peer` lookup that finds nothing for someone who is simply gone.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_own_profile_to_peer_in_room(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    target_peer: &str,
    room_code: &str,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    send_own_profile_inner(
        ws_cmd_tx, ws_room_peers, server_states, local_peer_str, master_keypair,
        target_peer, is_invisible, db_path, db_passphrase, false, Some(room_code), None,
    );
}

/// Announce our profile carrying an EXPLICIT roster instead of our stored one.
///
/// Destruction scope (b) is the only caller: its roster removes the device we are
/// running on, which the stored roster never says about itself.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_own_profile_with_device_list(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    target_peer: &str,
    list: crate::identity::roster::Roster,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    send_own_profile_inner(
        ws_cmd_tx, ws_room_peers, server_states, local_peer_str, master_keypair,
        target_peer, is_invisible, db_path, db_passphrase, false, None, Some(list),
    );
}

/// Full-blob variant — ONLY for answering an explicit ProfileRequest (the pull
/// half of the light-announce protocol), so blobs still converge on demand.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_own_profile_full_to_peer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    target_peer: &str,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    send_own_profile_inner(
        ws_cmd_tx, ws_room_peers, server_states, local_peer_str, master_keypair,
        target_peer, is_invisible, db_path, db_passphrase, true, None, None,
    );
}

#[allow(clippy::too_many_arguments)]
fn send_own_profile_inner(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    target_peer: &str,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
    include_blobs: bool,
    // Some(room) = address the announce into THAT room (so an offline recipient
    // gets it buffered); None = today's reachable-peer lookup.
    room_code: Option<&str>,
    // Some = publish THIS roster verbatim instead of our stored one.
    override_device_list: Option<crate::identity::roster::Roster>,
) {
    if send_tombstone_if_revoked(ws_cmd_tx, ws_room_peers, local_peer_str, target_peer, db_path, db_passphrase) {
        return;
    }
    match profile_audience(server_states, local_peer_str, target_peer, db_path, db_passphrase) {
        Audience::Full => {
            let msg = own_profile_update(
                master_keypair, local_peer_str, is_invisible, include_blobs,
                override_device_list, db_path, db_passphrase,
            );
            if let Some(msg) = msg {
                super::olm_lane::carry(ws_cmd_tx, target_peer, room_code, &msg, super::olm_lane::NoSession::Queue);
            }
        }
        Audience::Card => send_own_card(
            ws_cmd_tx, master_keypair, target_peer, room_code, include_blobs, db_path, db_passphrase,
        ),
        Audience::None => {}
    }
}

/// Our card to one device, with the avatar bytes when it asked for them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_own_card(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    target_peer: &str,
    room_code: Option<&str>,
    with_avatar: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    let Some(card) = super::profile_card::own_card(master_keypair, db_path, db_passphrase) else {
        return;
    };
    let avatar_b64 = with_avatar
        .then(|| super::profile_card::own_avatar(&card.master, db_path, db_passphrase))
        .flatten()
        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
        .unwrap_or_default();
    let device_list = super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase);
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    super::olm_lane::carry(
        ws_cmd_tx, target_peer, room_code,
        &HavenMessage::ProfileCard { card, avatar_b64, device_list },
        card_lane_for(&store, target_peer),
    );
}

/// When `target_peer` is one of OUR removed devices, hand it our roster on the relay
/// lane and nothing else: no session reaches it any more, and the roster is how it
/// learns it was removed. Returns whether it was one.
fn send_tombstone_if_revoked(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_master: &str,
    target_peer: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let Some((roster, state)) = super::roster_book::own(local_master, db_path, db_passphrase) else {
        return false;
    };
    if !state.removed.contains_key(target_peer) {
        return false;
    }
    send_message_to_peer(ws_cmd_tx, ws_room_peers, target_peer, HavenMessage::RosterNotice { roster });
    true
}

/// Co-members' devices we cannot place yet, out of `(device, master)` pairs whose
/// leaves our server group certifies: no stored link from the device to its master,
/// or no profile for the master.
pub(crate) fn co_members_to_introduce(
    candidates: Vec<(String, String)>,
    db_path: &str,
    db_passphrase: &str,
) -> Vec<String> {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return Vec::new();
    };
    candidates
        .into_iter()
        .filter(|(device, master)| {
            !store.device_links_for(master).is_ok_and(|links| links.contains(device))
                || !store.load_profile_light(master).is_ok_and(|p| p.is_some())
        })
        .map(|(device, _)| device)
        .collect()
}

/// Our profile and roster to a co-member's device that our resolver cannot place.
/// The caller vouches for the device with its certified leaf in our server group;
/// `include_blobs` only when answering its ProfileRequest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_own_profile_to_co_member(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    local_master: &str,
    device: &str,
    is_invisible: bool,
    include_blobs: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    if let Some(msg) = own_profile_update(master_keypair, local_master, is_invisible, include_blobs, None, db_path, db_passphrase) {
        super::olm_lane::carry(ws_cmd_tx, device, None, &msg, super::olm_lane::NoSession::Queue);
    }
}

/// Our light profile to a co-member's device that met us as a stranger, then a
/// request for theirs.
///
/// Members who were offline while somebody joined never saw the join request that
/// carried the joiner's roster, and the joiner's Welcome found them away, so neither
/// side can place the other's device and every audience gate stays shut. Our roster
/// arrives first, so the answer to our request finds us placed.
pub(crate) fn introduce_to_co_member(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    local_master: &str,
    device: &str,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-PROFILE] Introducing ourselves to co-member device {device}");
    send_own_profile_to_co_member(ws_cmd_tx, master_keypair, local_master, device, is_invisible, false, db_path, db_passphrase);
    super::olm_lane::carry(ws_cmd_tx, device, None, &HavenMessage::ProfileRequest, super::olm_lane::NoSession::Queue);
}

/// Our profile as stored, with every field signed now. Our own blobs are the
/// authority, so the hashes describe exactly what we hold; `include_blobs` adds the
/// bytes for a pull. A profile-less node still announces its device list, which is
/// what collapses its devices into one online identity at a friend's.
#[allow(clippy::too_many_arguments)]
pub(crate) fn own_profile_update(
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    local_master: &str,
    is_invisible: bool,
    include_blobs: bool,
    override_device_list: Option<crate::identity::roster::Roster>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<HavenMessage> {
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok()?;
    let p = store.load_profile(local_master).ok().flatten().unwrap_or_else(|| crate::storage::messages::StoredProfile {
        peer_id: local_master.to_string(),
        ..Default::default()
    });
    let hashes = (
        profile_blob_hash(p.avatar_bytes.as_deref()),
        profile_blob_hash(p.banner_bytes.as_deref()),
        profile_blob_hash(p.showcase_assets.as_deref()),
    );
    let (profile_sig, profile_pk) = super::crypto_handler::sign_profile(
        master_keypair, local_master, p.updated_at, &own_fields(&p, &hashes),
    );
    let b64 = |b: &Option<Vec<u8>>| {
        b.as_ref()
            .filter(|_| include_blobs)
            .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
            .unwrap_or_default()
    };
    let device_list = override_device_list.or_else(|| {
        super::roster_book::own_roster(&master_keypair.peer_id(), db_path, db_passphrase)
    });
    // The credentials field carries its OWN master signature, over the stored field
    // and the stored timestamp this frame re-announces.
    let support_creds_sig = super::crypto_handler::sign_support_creds(
        master_keypair, local_master, p.updated_at, Some(&p.support_creds),
    );
    let name_color_sig =
        super::name_color::sign(master_keypair, local_master, p.updated_at, profile_sig.as_deref(), Some(&p.name_color));
    let background = p.background_to_announce().and_then(|(value, at)| {
        super::profile_background::own_field(master_keypair, local_master, p.updated_at, profile_sig.as_deref(), value, at)
    });
    Some(HavenMessage::ProfileUpdate {
        avatar_b64: b64(&p.avatar_bytes),
        banner_b64: b64(&p.banner_bytes),
        showcase_assets_b64: b64(&p.showcase_assets),
        display_name: p.display_name,
        status: p.status,
        about_me: p.about_me,
        updated_at: p.updated_at,
        is_invisible,
        twitch_username: p.twitch_username,
        device_list,
        avatar_hash: hashes.0,
        banner_hash: hashes.1,
        showcase_board: Some(p.showcase_board),
        showcase_assets_hash: hashes.2,
        avatar_frame: Some(p.avatar_frame),
        avatar_anim: Some(p.avatar_anim),
        banner_anim: Some(p.banner_anim),
        support_creds: Some(p.support_creds),
        support_creds_sig,
        name_color: Some(p.name_color),
        name_color_sig,
        background,
        profile_sig,
        profile_pk,
        card: super::profile_card::own_card(master_keypair, db_path, db_passphrase).map(Box::new),
        stream_overlay: super::overlay::own_field(&store, local_master).map(Box::new),
    })
}

/// The signed fields of our own stored profile, with its blobs' hashes.
fn own_fields<'a>(
    p: &'a crate::storage::messages::StoredProfile,
    hashes: &'a (String, String, String),
) -> super::crypto_handler::ProfileFields<'a> {
    super::crypto_handler::ProfileFields {
        display_name: &p.display_name,
        status: &p.status,
        about_me: &p.about_me,
        twitch_username: &p.twitch_username,
        avatar_hash: &hashes.0,
        banner_hash: &hashes.1,
        showcase_board: &p.showcase_board,
        showcase_assets_hash: &hashes.2,
        avatar_frame: &p.avatar_frame,
        avatar_anim: &p.avatar_anim,
        banner_anim: &p.banner_anim,
    }
}

// If a LIGHT ProfileUpdate advertises avatar/banner hashes that do not match
/// our cached blobs for this identity, pull the full profile once via
/// ProfileRequest.
///
/// Cooldown-deduped per identity and advertised hashes (10 min, keyed by OUR device
/// id so harness nodes sharing one process do not share buckets), so an oversized or
/// undeliverable blob cannot become a request loop. An EMPTY incoming hash
/// while we cache a blob is deliberately NOT stale: clears ride the full send.
#[allow(clippy::too_many_arguments)]
pub(crate) fn maybe_request_full_profile(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    sender_peer_id: &str,
    profile_master: &str,
    avatar_b64: &str,
    banner_b64: &str,
    avatar_hash: &str,
    banner_hash: &str,
    showcase_assets_b64: &str,
    showcase_assets_hash: &str,
    local_device_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    // Only light updates can leave us stale; a full payload already delivered blobs.
    if !avatar_b64.is_empty() || !banner_b64.is_empty() || !showcase_assets_b64.is_empty() {
        return;
    }
    // Old clients (no hash fields) always send full payloads — nothing to compare.
    if avatar_hash.is_empty() && banner_hash.is_empty() && showcase_assets_hash.is_empty() {
        return;
    }
    let Ok(db) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return;
    };
    let cached = db.load_profile(profile_master).ok().flatten();
    let cached_avatar = profile_blob_hash(cached.as_ref().and_then(|p| p.avatar_bytes.as_deref()));
    let cached_banner = profile_blob_hash(cached.as_ref().and_then(|p| p.banner_bytes.as_deref()));
    let cached_assets = profile_blob_hash(cached.as_ref().and_then(|p| p.showcase_assets.as_deref()));
    let stale = (!avatar_hash.is_empty() && avatar_hash != cached_avatar)
        || (!banner_hash.is_empty() && banner_hash != cached_banner)
        || (!showcase_assets_hash.is_empty() && showcase_assets_hash != cached_assets);
    if !stale {
        return;
    }

    static PULLS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::time::Instant>>> =
        std::sync::OnceLock::new();
    let pulls = PULLS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    // Keyed on what was advertised: a newer profile at a tied stamp names other blobs,
    // and waiting out the last pull would keep the losing copy's avatar.
    let key = format!("{local_device_peer_id}:{profile_master}:{avatar_hash}:{banner_hash}:{showcase_assets_hash}");
    let cooldown = std::time::Duration::from_secs(600);
    if let Ok(mut m) = pulls.lock() {
        if m.get(&key).is_some_and(|t| t.elapsed() < cooldown) {
            return;
        }
        m.retain(|_, t| t.elapsed() < cooldown);
        m.insert(key, std::time::Instant::now());
    }
    hollow_log!("[HOLLOW-PROFILE] Cached avatar/banner stale for {profile_master} — pulling full profile from {sender_peer_id}");
    let _ = ws_room_peers;
    super::olm_lane::carry(ws_cmd_tx, sender_peer_id, None, &HavenMessage::ProfileRequest, super::olm_lane::NoSession::Queue);
}

/// Handle `MessageEnvelope::Typing` — emit `TypingStarted` event.
pub(crate) async fn handle_envelope_typing(
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
) {
    let _ = event_tx.send(NetworkEvent::TypingStarted {
        peer_id: sender_peer_id,
        server_id: sid,
        channel_id: cid,
    }).await;
}

/// Handle `MessageEnvelope::ProfileUpdate` — persist profile + update member display names.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_profile_update(
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &mut HashMap<String, ServerState>,
    local_master_peer_id: &str,
    local_device_peer_id: &str,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    sender_peer_id: String,
    display_name: String,
    status: String,
    about_me: String,
    updated_at: i64,
    avatar_b64: String,
    banner_b64: String,
    twitch_username: String,
    device_list: Option<crate::identity::roster::Roster>,
    avatar_hash: String,
    banner_hash: String,
    showcase_board: Option<String>,
    showcase_assets_b64: String,
    showcase_assets_hash: String,
    avatar_frame: Option<String>,
    avatar_anim: Option<String>,
    banner_anim: Option<String>,
    support_creds: Option<String>,
    support_creds_sig: Option<String>,
    name_color: Option<String>,
    name_color_sig: Option<String>,
    background: Option<Box<super::types::BackgroundField>>,
    profile_sig: Option<String>,
    profile_pk: Option<String>,
    stream_overlay: Option<Box<super::types::OverlayField>>,
    ceiling: i64,
    // What a first sight held for the relay's copy hands back with the profile.
    (card, frame_ts_ms): (Option<&super::types::SignedCard>, i64),
    db_path: &str,
    db_passphrase: &str,
) -> Option<Vec<String>> {
    // Multi-device: fold the sender's roster into ours for its master (verify,
    // merge, persist, resolver update, DeviceListUpdated); `None` drops the profile with
    // a roster refused.
    //
    // Siblings meet in the inbox room over the Olm path, not this MLS server-member
    // envelope, so the "our roster changed" re-announce is that handler's job, not
    // ours. `newly_revoked` is surfaced so the swarm caller can drop Olm sessions and
    // remove MLS leaves for a device removed this way.
    // A first sight held for the relay's copy comes back by the direct arm, which takes
    // the same fields.
    let replay = || HavenMessage::ProfileUpdate {
        display_name: display_name.clone(), status: status.clone(), about_me: about_me.clone(), updated_at,
        avatar_b64: avatar_b64.clone(), banner_b64: banner_b64.clone(), is_invisible: false,
        twitch_username: twitch_username.clone(), device_list: device_list.clone(),
        avatar_hash: avatar_hash.clone(), banner_hash: banner_hash.clone(), showcase_board: showcase_board.clone(),
        showcase_assets_b64: showcase_assets_b64.clone(), showcase_assets_hash: showcase_assets_hash.clone(),
        avatar_frame: avatar_frame.clone(), avatar_anim: avatar_anim.clone(), banner_anim: banner_anim.clone(),
        support_creds: support_creds.clone(), support_creds_sig: support_creds_sig.clone(),
        name_color: name_color.clone(), name_color_sig: name_color_sig.clone(), background: background.clone(),
        profile_sig: profile_sig.clone(), profile_pk: profile_pk.clone(), card: card.cloned().map(Box::new),
        stream_overlay: stream_overlay.clone(),
    };
    if !super::roster_book::admit_profile_roster(
        &sender_peer_id, device_list.as_ref(), local_master_peer_id, server_states, db_path, db_passphrase, replay, frame_ts_ms,
    ) {
        return None;
    }
    let outcome = super::roster_book::ingest(
        event_tx, ws_cmd_tx, local_master_peer_id, local_device_peer_id,
        &sender_peer_id, device_list, db_path, db_passphrase,
    ).await;
    let newly_revoked = outcome.newly_revoked;
    if profile_text_oversized(&display_name, &status, &about_me, &twitch_username) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED profile from {sender_peer_id}: a field exceeds its limit");
        return Some(newly_revoked);
    }

    // Decode avatar/banner base64 (same logic as HavenMessage::ProfileUpdate handler).
    let avatar_bytes: Option<Vec<u8>> = if avatar_b64.is_empty() {
        None
    } else if avatar_b64 == "CLEAR" {
        Some(vec![])
    } else {
        base64::engine::general_purpose::STANDARD.decode(&avatar_b64).ok()
            .filter(|b| b.len() <= 2_000_000)
    };
    let banner_bytes: Option<Vec<u8>> = if banner_b64.is_empty() {
        None
    } else if banner_b64 == "CLEAR" {
        Some(vec![])
    } else {
        base64::engine::general_purpose::STANDARD.decode(&banner_b64).ok()
            .filter(|b| b.len() <= 2_000_000)
    };
    let showcase_assets_bytes: Option<Vec<u8>> = if showcase_assets_b64.is_empty() {
        None
    } else if showcase_assets_b64 == "CLEAR" {
        Some(vec![])
    } else {
        base64::engine::general_purpose::STANDARD.decode(&showcase_assets_b64).ok()
            .filter(|b| b.len() <= 2_000_000)
    };
    // Owner proof (0.8.5): persisted only when it VERIFIES, so we can never
    // launder an unverified signature into a ProfileRelay. See
    // `verified_profile_proof` for why absent is tolerated on this path.
    let fields = super::crypto_handler::ProfileFields {
        display_name: &display_name,
        status: &status,
        about_me: &about_me,
        twitch_username: &twitch_username,
        avatar_hash: &avatar_hash,
        banner_hash: &banner_hash,
        showcase_board: showcase_board.as_deref().unwrap_or_default(),
        showcase_assets_hash: &showcase_assets_hash,
        avatar_frame: avatar_frame.as_deref().unwrap_or_default(),
        avatar_anim: avatar_anim.as_deref().unwrap_or_default(),
        banner_anim: banner_anim.as_deref().unwrap_or_default(),
    };
    let verified = verified_profile_proof(
        &sender_peer_id, updated_at, &fields, profile_sig.as_deref(), profile_pk.as_deref(),
    );
    let proof = verified.as_ref().map(|(sig, pk)| crate::storage::ProfileProof {
        sig, pk,
        avatar_hash: &avatar_hash,
        banner_hash: &banner_hash,
        assets_hash: &showcase_assets_hash,
    });
    // Multi-device: persist under the sender's MASTER (any device updates the one
    // identity profile) + empty-profile guard. Single-device: master == sender.
    let (profile_master, saved) = save_incoming_profile(
        &sender_peer_id, &display_name, &status, &about_me, updated_at,
        avatar_bytes.as_deref(), banner_bytes.as_deref(), &twitch_username,
        sanitize_incoming_showcase(showcase_board.as_deref()),
        showcase_assets_bytes.as_deref(), proof,
        sanitize_incoming_frame(avatar_frame.as_deref()),
        sanitize_incoming_anim(avatar_anim.as_deref()),
        sanitize_incoming_anim(banner_anim.as_deref()),
        support_creds.as_deref(),
        support_creds_sig.as_deref(),
        (name_color.as_deref(), name_color_sig.as_deref()),
        background.as_deref(),
        stream_overlay.as_deref(),
        ceiling,
        db_path, db_passphrase,
    );
    // Light announce with hashes we don't match → pull the full profile once.
    maybe_request_full_profile(
        ws_cmd_tx, ws_room_peers, &sender_peer_id, &profile_master,
        &avatar_b64, &banner_b64, &avatar_hash, &banner_hash,
        &showcase_assets_b64, &showcase_assets_hash,
        local_device_peer_id, db_path, db_passphrase,
    );
    // Update display_name in server member lists (local-only, not a CRDT op).
    // Members are master-keyed (multi-device); update under the resolved master.
    // `saved` gates this too: an unverified display name must not reach the
    // member list either, or the spoof just lands one layer up.
    for (_, state) in server_states.iter_mut() {
        if saved && !display_name.is_empty() {
            if let Some(member) = state.members.get_mut(&profile_master) {
                member.display_name = display_name.clone();
            }
        }
    }
    let _ = event_tx.send(NetworkEvent::ProfileUpdated {
        peer_id: profile_master,
    }).await;
    Some(newly_revoked)
}

/// Handle `ProfileRequestFor`: relay the target's stored profile, with the owner's
/// proof over every field, as a `ProfileRelay` (avatar included, no banner).
pub(crate) fn handle_profile_request_for(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    requester_peer: &str,
    target_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if target_peer_id.is_empty() { return; }

    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        if let Ok(Some(profile)) = store.load_profile(target_peer_id) {
            let Some(msg) = profile_relay_frame(target_peer_id, profile) else {
                hollow_log!("[HOLLOW-PROFILE] Not relaying {target_peer_id} to {requester_peer} — no owner signature stored");
                return;
            };
            super::olm_lane::carry(ws_cmd_tx, requester_peer, None, &msg, super::olm_lane::NoSession::Drop);
            hollow_log!("[HOLLOW-PROFILE] Relayed profile for {target_peer_id} to {requester_peer}");
        } else {
            hollow_log!("[HOLLOW-PROFILE] No cached profile for {target_peer_id}, cannot relay");
        }
    }
}

/// The `ProfileRelay` for a stored profile, or `None` when its owner did not sign it
/// whole: the receiver refuses anything less, so sending it would only mask the reason.
fn profile_relay_frame(target_peer_id: &str, profile: crate::storage::messages::StoredProfile) -> Option<HavenMessage> {
    let (Some(sig), Some(pk), Some(avatar_hash), Some(banner_hash), Some(showcase_assets_hash)) = (
        profile.profile_sig, profile.profile_pk, profile.profile_avatar_hash,
        profile.profile_banner_hash, profile.profile_assets_hash,
    ) else {
        return None;
    };
    // Only ship the blob when it IS the one the signature covers; a stale cached
    // avatar would just be dropped by the receiver, who then pulls the current one
    // from the owner.
    let avatar_b64 = profile.avatar_bytes
        .as_ref()
        .filter(|b| profile_blob_hash(Some(b)) == avatar_hash)
        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
        .unwrap_or_default();
    let (name_color, name_color_sig) = relayable_name_color(
        target_peer_id, profile.updated_at, &sig, profile.name_color_signed, profile.name_color_sig, &pk,
    );
    let background = super::profile_background::relayable(
        target_peer_id, profile.updated_at, &sig, &pk, profile.background_signed,
        profile.background_at, profile.background_sig,
    );
    Some(HavenMessage::ProfileRelay {
        source_peer_id: target_peer_id.to_string(),
        display_name: profile.display_name,
        status: profile.status,
        about_me: profile.about_me,
        updated_at: profile.updated_at,
        avatar_b64,
        twitch_username: profile.twitch_username,
        avatar_hash,
        banner_hash,
        showcase_board: profile.showcase_board,
        showcase_assets_hash,
        avatar_frame: profile.avatar_frame,
        avatar_anim: profile.avatar_anim,
        banner_anim: profile.banner_anim,
        name_color,
        name_color_sig,
        background,
        profile_sig: Some(sig),
        profile_pk: Some(pk),
    })
}

/// The colour a `ProfileRelay` may carry: the exact value its owner signed for the
/// relayed profile (stamp AND profile signature), a later version's raw value
/// included, so a relay-only receiver clears as a direct one does. A colour held over
/// from an older profile, or a signed value past `name_color::RELAY_MAX`, is left out,
/// which receivers read as absent.
fn relayable_name_color(
    master: &str,
    updated_at: i64,
    profile_sig: &str,
    signed: Option<String>,
    sig: Option<String>,
    pk: &str,
) -> (Option<String>, Option<String>) {
    match (signed, sig) {
        (Some(value), Some(sig))
            if super::name_color::verify(master, updated_at, profile_sig, &value, Some(&sig), Some(pk)) =>
        {
            (Some(value), Some(sig))
        }
        _ => (None, None),
    }
}

/// A `ProfileRelay` as it arrived.
pub(crate) struct RelayedProfile {
    pub source_peer_id: String,
    pub display_name: String,
    pub status: String,
    pub about_me: String,
    pub updated_at: i64,
    pub avatar_b64: String,
    pub twitch_username: String,
    pub avatar_hash: String,
    pub banner_hash: String,
    pub showcase_board: String,
    pub showcase_assets_hash: String,
    pub avatar_frame: String,
    pub avatar_anim: String,
    pub banner_anim: String,
    /// The owner's name colour and its signature for this profile (`name_color::gated`).
    pub name_color: Option<String>,
    pub name_color_sig: Option<String>,
    /// The owner's background for this profile (`profile_background::gated`).
    pub background: Option<Box<super::types::BackgroundField>>,
    pub profile_sig: Option<String>,
    pub profile_pk: Option<String>,
}

impl RelayedProfile {
    fn fields(&self) -> super::crypto_handler::ProfileFields<'_> {
        super::crypto_handler::ProfileFields {
            display_name: &self.display_name,
            status: &self.status,
            about_me: &self.about_me,
            twitch_username: &self.twitch_username,
            avatar_hash: &self.avatar_hash,
            banner_hash: &self.banner_hash,
            showcase_board: &self.showcase_board,
            showcase_assets_hash: &self.showcase_assets_hash,
            avatar_frame: &self.avatar_frame,
            avatar_anim: &self.avatar_anim,
            banner_anim: &self.banner_anim,
        }
    }
}

/// Handle incoming `ProfileRelay` — save the relayed profile + avatar, update
/// member display names, emit `ProfileUpdated`.
pub(crate) async fn handle_profile_relay(
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &mut HashMap<String, ServerState>,
    relayed: RelayedProfile,
    local_master: &str,
    // The frame's [`super::frame_auth::stamp_ceiling`].
    ceiling: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    // SECURITY: this frame asserts a THIRD party's profile, with a `source_peer_id`
    // and an `updated_at` the sender picks, so without the subject's own signature
    // any co-member could overwrite anyone's profile for good by claiming
    // updated_at = i64::MAX.
    let source = relayed.source_peer_id.as_str();
    // Our own profile comes only from our own devices; a master-signed copy of it
    // is what a removed device or an old backup can still mint (G1).
    if super::resolver::same_identity(source, local_master) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED a relayed copy of our own profile");
        return;
    }
    if profile_from_the_future(source, relayed.updated_at, ceiling) {
        return;
    }
    if profile_text_oversized(&relayed.display_name, &relayed.status, &relayed.about_me, &relayed.twitch_username) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED relayed profile for {source} — field exceeds its limit");
        return;
    }
    let (Some(sig), Some(pk)) = (relayed.profile_sig.as_deref(), relayed.profile_pk.as_deref()) else {
        hollow_log!("[HOLLOW-SECURITY] REJECTED relayed profile for {source} — NO owner signature");
        return;
    };
    if !super::crypto_handler::verify_profile_signature(source, relayed.updated_at, &relayed.fields(), Some(sig), Some(pk)) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED relayed profile for {source} — owner signature INVALID (updated_at={})", relayed.updated_at);
        return;
    }

    // The blob is bound by HASH, so a relayer with a stale cache loses only its
    // avatar here (we pull the real one from the owner) and one that swapped it is
    // caught by the same comparison.
    let avatar_bytes: Option<Vec<u8>> = if relayed.avatar_b64.is_empty() {
        None
    } else {
        base64::engine::general_purpose::STANDARD.decode(&relayed.avatar_b64).ok()
            .filter(|b| b.len() <= 1_000_000)
            .filter(|b| {
                let ok = profile_blob_hash(Some(b)) == relayed.avatar_hash;
                if !ok {
                    hollow_log!("[HOLLOW-SECURITY] DROPPED relayed avatar for {source} — bytes do not match the signed hash");
                }
                ok
            })
    };

    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return;
    };
    let limit = crate::storage::messages::stored_profile_stamp_limit();
    let held = store.profile_stamp_sig(source);
    // The colour rides only under its own signature for the relayed profile.
    let name_color = super::name_color::gated(
        source, relayed.updated_at, sig, relayed.name_color.as_deref(), relayed.name_color_sig.as_deref(), Some(pk),
    );
    let set_color = |store: &crate::storage::MessageStore| {
        let (Some(color), Some(color_sig)) = (name_color.as_ref(), relayed.name_color_sig.as_deref()) else {
            return false;
        };
        let signed = crate::storage::SignedField { sig: color_sig, value: color.signed.as_deref(), profile_sig: sig };
        store.set_name_color(source, &color.shown, Some(signed), relayed.updated_at).unwrap_or(false)
    };
    let background =
        super::profile_background::gated(source, relayed.updated_at, sig, pk, relayed.background.as_deref());
    let set_background = |store: &crate::storage::MessageStore| {
        background.as_ref().is_some_and(|bg| {
            let signed = crate::storage::SignedField { sig: bg.sig, value: bg.signed, profile_sig: sig };
            store.set_background(source, bg.shown, Some((signed, bg.at)), relayed.updated_at).unwrap_or(false)
        })
    };
    // The very profile we hold: only its own-signed fields can still settle (the higher
    // signature stays, as for a direct announce).
    if held.as_ref().is_some_and(|(at, h)| *at == relayed.updated_at && h.as_deref() == Some(sig)) {
        if set_color(&store) | set_background(&store) {
            let _ = event_tx.send(NetworkEvent::ProfileUpdated { peer_id: relayed.source_peer_id }).await;
        }
        return;
    }
    // At one stamp only a higher signature replaces what we hold, as `save_profile`
    // decides, so the copy we already have is never re-saved.
    if held.is_some_and(|(at, held_sig)| {
        at <= limit && (at > relayed.updated_at || (at == relayed.updated_at && held_sig.is_some_and(|h| h.as_str() >= sig)))
    }) {
        hollow_log!("[HOLLOW-PROFILE] Skipped relayed profile for {source} (already have newer)");
        return;
    }
    // The verified proof rides along so WE can relay it onward. PROFILE-1: a relayed
    // avatar is remote bytes from a peer that is not even the subject, so it takes
    // the same gate; refused preserves, and the relay's text still lands.
    let avatar_bytes = gated_profile_image(
        source, "relayed avatar", super::image_convert::PROFILE_AVATAR_RECV_MAX_BYTES, avatar_bytes.as_deref(),
    );
    let proof = crate::storage::ProfileProof {
        sig, pk,
        avatar_hash: &relayed.avatar_hash,
        banner_hash: &relayed.banner_hash,
        assets_hash: &relayed.showcase_assets_hash,
    };
    let written = store.save_profile(
        source, &relayed.display_name, &relayed.status, &relayed.about_me, relayed.updated_at,
        avatar_bytes, None, &relayed.twitch_username,
        sanitize_incoming_showcase(Some(&relayed.showcase_board)), None,
        Some(proof),
        sanitize_incoming_frame(Some(&relayed.avatar_frame)),
        sanitize_incoming_anim(Some(&relayed.avatar_anim)),
        sanitize_incoming_anim(Some(&relayed.banner_anim)),
        None,
    );
    // Only onto the row this relayed profile just wrote, like a direct announce.
    if written == Ok(true) {
        set_color(&store);
        set_background(&store);
    }
    hollow_log!("[HOLLOW-PROFILE] Saved relayed profile for {source}");

    // Update display_name in server member lists (master-keyed).
    let source_master = super::resolver::resolve(source);
    for (_, state) in server_states.iter_mut() {
        if let Some(member) = state.members.get_mut(&source_master) {
            if !relayed.display_name.is_empty() {
                member.display_name = relayed.display_name.clone();
            }
        }
    }

    let _ = event_tx.send(NetworkEvent::ProfileUpdated {
        peer_id: relayed.source_peer_id,
    }).await;
}

/// Whether `device` is refused when it ends a friendship (a removal, or a reject, which
/// ends an accepted one in the mutual race): a device some roster removed still holds its
/// key, and a bare master id is no device (G1); neither speaks for the friend. The
/// bare-master half is defence in depth: `roster_book::heard_from` drops those frames first.
pub(crate) fn removal_sender_refused(device: &str) -> bool {
    super::resolver::is_revoked(device) || super::resolver::is_bare_master(device)
}

#[cfg(test)]
mod tests {
    /// HOL-SEC-248: a removal from a removed device or a bare master id is refused, one
    /// from a device the roster counts is not.
    #[test]
    fn a_removal_from_a_removed_device_or_a_bare_master_is_refused() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let (master, counted, removed) = ("m248", "d248-counted", "d248-removed");
        crate::node::resolver::update(counted, master);
        crate::node::resolver::update(removed, master);
        crate::node::resolver::note_roster(master);
        assert!(!super::removal_sender_refused(counted), "a counted device's removal is heard");
        crate::node::resolver::mark_revoked(&[removed.to_string()]);
        assert!(super::removal_sender_refused(removed), "a removed device's removal is refused");
        assert!(super::removal_sender_refused(master), "a bare master's removal is refused");
        crate::node::resolver::clear_all();
    }
    use super::{
        gated_profile_image, profile_blob_hash, profile_text_oversized, sanitize_incoming_frame,
        save_incoming_profile, valid_avatar_frame_id, PROFILE_ABOUT_MAX_BYTES,
    };
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::support_creds::{self, testing};

    // ── PROFILE-1: the receive gate on a peer's profile stills ──────────

    /// PNG's chunk CRC (IEEE, reflected), so a hand-built header is one a real
    /// decoder accepts rather than one it rejects for the wrong reason.
    fn png_crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// A structurally valid PNG head DECLARING `w`x`h` 8-bit RGBA, stub body.
    fn png_declaring(w: u32, h: u32) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut idat = Vec::with_capacity(68);
        idat.extend_from_slice(b"IDAT");
        idat.extend_from_slice(&[0u8; 64]);

        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());
        out.extend_from_slice(&64u32.to_be_bytes());
        out.extend_from_slice(&idat);
        out.extend_from_slice(&png_crc32(&idat).to_be_bytes());
        out
    }

    /// A hand-built VP8X WebP header declaring `dim`x`dim`.
    fn webp_declaring(dim: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(b"VP8X");
        out.extend_from_slice(&10u32.to_le_bytes());
        out.push(0x10);
        out.extend_from_slice(&[0, 0, 0]);
        let minus_one = dim - 1;
        out.extend_from_slice(&minus_one.to_le_bytes()[0..3]);
        out.extend_from_slice(&minus_one.to_le_bytes()[0..3]);
        out.extend_from_slice(&[0xAB; 512]);
        out
    }

    /// A real, small PNG — the control.
    fn small_png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(48, 32, image::Rgba([90, 140, 200, 255]));
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode png");
        buf
    }

    const AVATAR_CAP: usize = crate::node::image_convert::PROFILE_AVATAR_RECV_MAX_BYTES;

    /// PROFILE-1 regression: a peer's avatar bytes are the one part of an
    /// incoming profile that is raw remote content, and they get decoded
    /// later. A blob that DECLARES an absurd canvas is dropped at receipt,
    /// and dropping PRESERVES rather than clears.
    #[test]
    fn incoming_profile_image_bomb_is_dropped() {
        const MASTER: &str = "12D3KooW-profile1-bomb";

        let png_bomb = png_declaring(20_000, 20_000);
        assert!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, Some(&png_bomb)).is_none(),
            "a PNG declaring 20000x20000 must be dropped",
        );

        let webp_bomb = webp_declaring(16_384);
        assert!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, Some(&webp_bomb)).is_none(),
            "a VP8X header declaring 16384x16384 must be dropped",
        );

        // Not an image at all, and an image format we do not render.
        assert!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, Some(b"not an image")).is_none(),
            "bytes that are not an image must be dropped",
        );

        // The control: an ordinary still still lands, and so do the two
        // non-image states the field has.
        let ok = small_png();
        assert_eq!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, Some(&ok)),
            Some(ok.as_slice()),
            "an ordinary avatar must still be stored",
        );
        assert_eq!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, Some(&[])),
            Some(&[][..]),
            "an empty blob is the owner's explicit clear, not an image",
        );
        assert_eq!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, None),
            None,
            "nothing offered preserves what is stored",
        );
    }

    /// The byte cap runs before anything parses the bytes, so a peer cannot
    /// park megabytes in our database under the name of an avatar.
    #[test]
    fn incoming_profile_image_over_byte_cap_is_dropped() {
        const MASTER: &str = "12D3KooW-profile1-cap";

        // A REAL, decodable PNG that is simply too big for the field. The
        // point is the cap, not the content.
        let img = image::RgbaImage::from_fn(1200, 1200, |x, y| {
            image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8, 255])
        });
        let mut fat = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut fat), image::ImageFormat::Png)
            .expect("encode png");
        assert!(
            fat.len() > AVATAR_CAP,
            "fixture must exceed the {AVATAR_CAP} byte avatar cap, is {}",
            fat.len(),
        );
        assert!(
            crate::node::image_convert::validate_remote_image_header(&fat).is_ok(),
            "the fixture is a perfectly valid image — only its size is wrong",
        );

        assert!(
            gated_profile_image(MASTER, "avatar", AVATAR_CAP, Some(&fat)).is_none(),
            "an over-cap avatar must be dropped",
        );
        // The banner's cap is looser, and the same bytes fit under it.
        assert!(
            gated_profile_image(
                MASTER,
                "banner",
                crate::node::image_convert::PROFILE_BANNER_RECV_MAX_BYTES,
                Some(&fat),
            )
            .is_some(),
            "the same bytes are inside the banner cap",
        );
    }

    /// Section 2 item 9 (A-DM-09, S14): what a friendship's end bounds. A request or
    /// a sibling's entry made before it is from the friendship that ended.
    #[test]
    fn a_removal_bounds_only_what_was_made_before_it() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("removal.db").to_str().unwrap().to_string();
        let pass = "ef".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let skew = crate::node::frame_auth::LIVE_SKEW_MS;
        let ended = 1_800_000_000_000;

        assert!(!super::older_than_removal(&store, "f", 0), "no removal bounds nothing");
        store.save_setting(&super::removed_key("f"), "1").unwrap();
        assert!(!super::older_than_removal(&store, "f", 0), "a legacy mark bounds nothing");

        super::note_removal(&store, "f", ended);
        super::note_removal(&store, "f", ended - 3_600_000);
        assert!(super::older_than_removal(&store, "f", ended - skew - 1), "made before the removal");
        assert!(!super::older_than_removal(&store, "f", ended - skew), "within the clock skew of it");
        assert!(!super::older_than_removal(&store, "f", ended + 1), "made after it");
        assert!(!super::older_than_removal(&store, "g", 0), "another person's removal bounds nothing");
    }

    /// HOL-SEC-115: what our own devices tell each other of the friendships we ended, and
    /// what one such removal ends here.
    #[test]
    fn a_siblings_removal_ends_only_what_was_made_before_it() {
        use super::super::types::FriendRemoval;
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("sibling_removal.db").to_str().unwrap().to_string();
        let pass = "ef".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let ended = 1_800_000_000_000;

        store.save_setting(&super::removed_key("legacy"), "1").unwrap();
        super::note_removal(&store, "first", ended);
        let shared: Vec<String> = super::friend_removals(&store).into_iter().map(|r| r.peer_id).collect();
        assert_eq!(shared, ["first"], "a legacy mark holds no time to share");
        for i in 1..=super::MAX_SHARED_REMOVALS as i64 {
            super::note_removal(&store, &format!("p{i}"), ended + i);
        }
        let shared = super::friend_removals(&store);
        assert_eq!(shared.len(), super::MAX_SHARED_REMOVALS, "the shared list is bounded");
        assert_eq!(shared[0].at, ended + super::MAX_SHARED_REMOVALS as i64, "newest first");
        assert!(shared.iter().all(|r| r.peer_id != "first"), "the oldest was shared past the bound");

        for (peer, status, since) in [
            ("old", "accepted", ended - 1),
            ("asked", "pending", ended - 1),
            ("readded", "accepted", ended),
            ("declined", "declined", ended - 1),
            ("zero", "accepted", 0),
            ("ahead", "accepted", ended + 5_000),
        ] {
            store.save_friend(peer, status, "", since).unwrap();
        }
        let removal = |peer: &str, at: i64| FriendRemoval { peer_id: peer.to_string(), at, theirs: None };
        let removed = [
            removal("old", ended),
            removal("asked", ended),
            removal("readded", ended),
            removal("declined", ended),
            removal("zero", 1),
            removal("ahead", ended + 3_600_000),
        ];
        let dropped = super::take_sibling_removals(&removed, ended + 1_000, &db, &pass);
        assert_eq!(dropped, ["old", "asked"], "only a friendship or request made before the removal ends");
        assert!(store.get_friend_row("readded").unwrap().is_some(), "a friendship made since was ended");
        assert!(store.get_friend_row("declined").unwrap().is_some(), "a decline is not a friendship to end");
        assert!(store.get_friend_row("zero").unwrap().is_some(), "a legacy mark ended a friendship");
        assert!(store.get_friend_row("ahead").unwrap().is_some(), "a stamp past its frame ended a friendship made after the frame");
        assert_eq!(super::removed_at(&store, "ahead"), ended + 1_000, "the mark is held to the frame");
        assert_eq!(super::removed_at(&store, "zero"), 0, "a legacy mark was recorded");
    }

    /// A tombstone a re-add outlived here is shared only below the friendship or request
    /// that outlived it, and a re-add is stamped past the tombstone we hold, up to the
    /// ceiling a receiver holds it to.
    #[test]
    fn a_readd_outlives_the_tombstone_it_supersedes() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("readd.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let now = crate::node::frame_auth::now_ms();
        let ahead = now + 4 * 60_000;

        for (peer, status, direction) in [
            ("friend", "accepted", ""),
            ("asked", "pending", "outgoing"),
            ("asking", "pending", "incoming"),
            ("declined", "declined", ""),
        ] {
            store.save_friend(peer, status, direction, now).unwrap();
        }
        for peer in ["friend", "asked", "asking", "declined", "gone"] {
            super::note_removal(&store, peer, ahead);
        }
        let mut shared: Vec<(String, i64)> = super::friend_removals(&store).into_iter().map(|r| (r.peer_id, r.at)).collect();
        shared.sort();
        let told = |peer: &str, at: i64| (peer.to_string(), at);
        assert_eq!(
            shared,
            [told("asked", now - 1), told("asking", ahead), told("declined", ahead), told("friend", now - 1), told("gone", ahead)],
            "a tombstone was not told, or told past the friendship or request of ours that outlived it"
        );

        assert!(super::readd_stamp("gone", &db, &pass) > ahead, "a re-add sorts before the removal we hold");
        super::note_removal(&store, "planted", now + 86_400_000);
        let capped = super::readd_stamp("planted", &db, &pass);
        assert!(
            capped <= crate::node::frame_auth::stamp_ceiling(crate::node::frame_auth::now_ms() + crate::node::frame_auth::SEAL_LEAD_MS),
            "a re-add ran past what any receiver holds it to"
        );
        assert!(super::readd_stamp("stranger", &db, &pass) >= now, "a first request is stamped now");
    }

    /// The friend's own removal ends every friendship stamped before the end it names,
    /// whatever our accept of it, on the device it reached and on our siblings; our own
    /// removals still weigh our accept.
    #[test]
    fn a_friends_own_removal_ends_what_it_names_whatever_our_accept() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("theirs.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let ours = crate::node::frame_auth::now_ms();
        let (asked, accepted) = (ours - 3_000, ours + 5);
        let removal = |at: i64, theirs: Option<i64>| [super::super::types::FriendRemoval { peer_id: "b".into(), at, theirs }];
        let entry_of = || crate::node::crypto_handler::accepted_friend_entries(&db, &pass).into_iter().find(|f| f.peer_id == "b");

        super::note_removal(&store, "b", ours);
        store.save_friend("b", "accepted", "", asked).unwrap();
        super::note_accept(&store, "b", asked, accepted);
        assert!(super::take_sibling_removals(&removal(ours, None), ours, &db, &pass).is_empty(), "our own removal ended our later accept");
        assert!(!super::ended_by_removal(&store, "b", asked, Some(accepted)), "our own removal ended our later accept");
        assert!(entry_of().is_some_and(|f| f.accepted_at == Some(accepted)));

        let end = accepted - 1;
        assert_eq!(
            super::take_sibling_removals(&removal(end, Some(end)), end, &db, &pass),
            ["b".to_string()],
            "our accept outweighed the friend's own removal"
        );
        assert!(super::ended_by_removal(&store, "b", asked, Some(accepted)), "a sibling's list brings back what the friend ended");
        assert!(super::older_than_removal(&store, "b", end - 1), "a request stamped before the friend's end");
        assert!(!super::older_than_removal(&store, "b", end), "a re-add at the end the friend named");
        assert!(!super::ended_by_removal(&store, "b", end, None), "a re-add at the end the friend named");
        let told = super::friend_removals(&store).into_iter().find(|r| r.peer_id == "b").and_then(|r| r.theirs);
        assert_eq!(told, Some(end), "our siblings are not told the friend's end");

        assert_eq!(super::note_friend_removal(&store, "c", ours, Some(ours - 1)), (ours, Some(ours - 1)));
        assert_eq!(super::their_end(&store, "c"), Some(ours - 1), "the friend's end was not kept");
        assert_eq!(super::note_friend_removal(&store, "d", ours, None), (ours, None));
        assert_eq!(super::their_end(&store, "d"), None, "a legacy removal named an end");
        let (_, named) = super::note_friend_removal(&store, "b", end - 9, Some(end - 9));
        assert_eq!(named, Some(end - 9));
        assert_eq!(super::their_end(&store, "b"), Some(end), "an older removal moved the end back");
        store.save_friend("b", "accepted", "", end - 5).unwrap();
        let told = super::friend_removals(&store).into_iter().find(|r| r.peer_id == "b").and_then(|r| r.theirs);
        assert_eq!(told, Some(end - 5), "the end is told past a friendship of ours that outlived it");
    }

    /// A 0.12 sibling's list parses with no accept and no friend's end, and ours names
    /// them only when set, so a 0.12 sibling reads it as before.
    #[test]
    fn a_sibling_list_without_the_new_stamps_reads_as_before() {
        use super::super::types::{FriendListEntry, FriendRemoval};
        let entry: FriendListEntry = serde_json::from_str(r#"{"peer_id":"b","status":"accepted","direction":"","requested_at":7}"#).unwrap();
        assert_eq!((entry.requested_at, entry.accepted_at), (7, None));
        let removal: FriendRemoval = serde_json::from_str(r#"{"peer_id":"b","at":7}"#).unwrap();
        assert_eq!((removal.at, removal.theirs), (7, None));
        let plain = serde_json::to_string(&FriendListEntry { peer_id: "b".into(), requested_at: 7, ..Default::default() }).unwrap();
        assert!(!plain.contains("accepted_at"), "{plain}");
        let plain = serde_json::to_string(&FriendRemoval { peer_id: "b".into(), at: 7, theirs: None }).unwrap();
        assert!(!plain.contains("theirs"), "{plain}");
    }

    /// Our accept of a request stamped inside the clock window before a removal we hold
    /// stamps the friendship for our devices, only on the row it was made for.
    #[test]
    fn an_accept_past_a_removal_stamps_the_friendship_for_our_devices() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("accept.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let ended = crate::node::frame_auth::now_ms();
        let (asked, accepted) = (ended - 3_000, ended + 5);

        super::note_removal(&store, "late", ended);
        store.save_friend("late", "accepted", "", asked).unwrap();
        super::note_accept(&store, "late", asked, accepted);
        assert_eq!(super::friendship_since(&store, "late", asked), accepted, "our accept does not stamp the friendship");
        assert_eq!(super::friendship_since(&store, "late", asked + 1), asked + 1, "the mark weighed another row");
        let told = super::friend_removals(&store).into_iter().find(|r| r.peer_id == "late").map(|r| r.at);
        assert_eq!(told, Some(ended), "the removal is told at its own time, below the accept");
        let removal = [super::super::types::FriendRemoval { peer_id: "late".into(), at: ended, theirs: None }];
        assert!(super::take_sibling_removals(&removal, ended, &db, &pass).is_empty(), "a sibling's removal ended our accept");
        assert!(store.get_friend_row("late").unwrap().is_some());

        store.save_friend("fresh", "accepted", "", asked).unwrap();
        super::note_accept(&store, "fresh", asked, accepted);
        super::note_removal(&store, "newer", asked - 1);
        super::note_accept(&store, "newer", asked, accepted);
        assert_eq!(super::friendship_since(&store, "fresh", asked), asked, "an accept with no removal held stamped the row");
        let entry = crate::node::crypto_handler::accepted_friend_entries(&db, &pass).into_iter().find(|f| f.peer_id == "late");
        assert_eq!(
            entry.map(|f| (f.requested_at, f.accepted_at)),
            Some((asked, Some(accepted))),
            "our devices are not told both the request's stamp and our accept"
        );
        assert!(super::removal_stamp(&store, "late", ended) > accepted, "our removal sorts before our own accept");
        assert!(matches!(
            super::queued_friend_remove(&store, "late"),
            super::super::types::HavenMessage::FriendRemove { at: Some(at) } if at == ended
        ), "a queued removal names no end");
        assert_eq!(super::friendship_since(&store, "newer", asked), asked, "a request past the removal was restamped");
    }

    /// A removal names when it ended the friendship; one at or before ours is a late copy.
    #[test]
    fn a_removal_names_the_friendship_it_ended() {
        let since = 1_000_000;
        assert!(super::removal_predates_friendship(Some(since), since));
        assert!(super::removal_predates_friendship(Some(since - 1), since));
        assert!(!super::removal_predates_friendship(Some(since + 1), since), "a removal of this friendship was ignored");
        assert!(!super::removal_predates_friendship(None, since), "a legacy removal names nothing");
        let skew = crate::node::frame_auth::LIVE_SKEW_MS;
        let now = since + 10 * skew;
        assert_eq!(super::removal_mark(since, None, now), since);
        assert_eq!(super::removal_mark(since, Some(since - 9), now), since, "a removal marked before its seal");
        assert_eq!(super::removal_mark(since, Some(since + 9), now), since + 9);
        assert_eq!(super::removal_mark(since, Some(since + 10 * skew), now), since + skew, "a removal marked past its frame");
        assert_eq!(super::named_end(since, Some(since + 9), now), Some(since + 9));
        assert_eq!(super::named_end(since, None, now), None, "a legacy removal named an end");
    }

    /// A removal sealed ahead of our clock names no end past our clock's own ceiling, so
    /// its tombstone never outruns what a re-add can be stamped.
    #[test]
    fn a_removal_sealed_ahead_names_no_end_past_our_ceiling() {
        let now = 1_000_000_000;
        let skew = crate::node::frame_auth::LIVE_SKEW_MS;
        let ceiling = crate::node::frame_auth::stamp_ceiling(now);
        let sealed = now + skew;
        assert_eq!(super::named_end(sealed, Some(sealed + skew), now), Some(ceiling), "a seal ahead stretched the end");
        assert_eq!(super::removal_mark(sealed, Some(sealed + skew), now), ceiling, "a seal ahead stretched the tombstone");
        assert_eq!(super::removal_mark(sealed, None, now), sealed, "a seal ahead is a tombstone of its own");
        assert_eq!(super::named_end(now - 5, Some(now + skew), now), Some(now - 5 + skew), "a seal behind our clock lost its ceiling");
    }

    /// HOL-SEC-038 (N1, N2). The avatar is signed by hash only, and a plaintext
    /// full profile carried bytes that were never compared with it. A profile the
    /// freshness rule refused still reported itself saved (so member names followed
    /// a replay) and still ran its avatar clear.
    #[test]
    fn authz_an_incoming_profile_keeps_only_what_its_owner_signed() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("n1.db").to_str().unwrap().to_string();
        let pass = "ef".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let master = NativeKeypair::from_secret_bytes(&[0x4e; 32]).peer_id();
        let (real, forged) = (small_png(), png_declaring(64, 64));
        let real_hash = profile_blob_hash(Some(&real));
        let proof = crate::storage::ProfileProof {
            sig: "s", pk: "p", avatar_hash: &real_hash, banner_hash: &real_hash, assets_hash: &real_hash,
        };
        let save = |updated_at: i64, avatar: Option<&[u8]>| {
            save_incoming_profile(
                &master, "Anon", "", "", updated_at, avatar, None, "", None, None, Some(proof),
                None, None, None, None, None, (None, None), None, None, i64::MAX, &db, &pass,
            )
            .1
        };
        let stored_avatar = || {
            crate::storage::MessageStore::open(&db, &pass).unwrap().load_avatar(&master).unwrap()
        };
        let stored_banner = || {
            crate::storage::MessageStore::open(&db, &pass).unwrap().load_profile(&master).unwrap().and_then(|p| p.banner_bytes)
        };

        // Every blob is signed by hash, the banner included (N1 since 0.12).
        assert!(save_incoming_profile(
            &master, "Anon", "", "", 9 * 86_400_000, None, Some(&forged), "", None, None, Some(proof),
            None, None, None, None, None, (None, None), None, None, i64::MAX, &db, &pass,
        ).1);
        assert_eq!(stored_banner(), None, "a banner that misses its signed hash was stored");

        assert!(save(10 * 86_400_000, Some(&forged)));
        assert_eq!(stored_avatar(), None, "HOL-SEC-038: bytes that miss the signed hash were stored");
        assert!(save(10 * 86_400_000, Some(&real)));
        assert_eq!(stored_avatar(), Some(real.clone()));

        assert!(
            !save(5 * 86_400_000, Some(&[])),
            "HOL-SEC-038: a profile the freshness rule refused reported itself saved",
        );
        assert_eq!(stored_avatar(), Some(real), "HOL-SEC-038: a refused stale profile cleared the avatar");
        crate::node::resolver::clear_all();
    }

    /// HOL-SEC-038 (N3). The fields were cut at 64/96/256 bytes before the
    /// signature check, below the editor's 32/48/128 characters, so a CJK or emoji
    /// name failed verification everywhere; the MLS path had no limit at all.
    #[test]
    fn authz_profile_text_is_refused_whole_at_one_limit() {
        let cjk_name = "名".repeat(32);
        let emoji_name = "🙂".repeat(32);
        let emoji_about = "🙂".repeat(128);
        assert!(!profile_text_oversized(&cjk_name, "", "", ""), "a 32-character CJK name fits");
        assert!(!profile_text_oversized(&emoji_name, &"🙂".repeat(48), &emoji_about, ""));
        assert!(profile_text_oversized(&"🙂".repeat(33), "", "", ""));
        assert!(profile_text_oversized("", "", &"a".repeat(PROFILE_ABOUT_MAX_BYTES + 1), ""));

        let src = |f: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
                .unwrap()
                .replace("\r\n", "\n")
        };
        let swarm = src("src/node/swarm.rs");
        assert!(!swarm.contains("clip_bytes(&display_name"), "HOL-SEC-038: a profile field is clipped again");
        let social = src("src/node/social.rs");
        let mls = social.find("pub(crate) async fn handle_envelope_profile_update(").unwrap();
        let mls_body = &social[mls..mls + social[mls..].find("\n}\n").unwrap()];
        assert!(mls_body.contains("profile_text_oversized("), "the MLS profile path has no limit");
    }

    /// A throwaway store, a master keypair, and the mark that master has already
    /// been given. Returns everything the announces below need.
    struct CredsFixture {
        _tmp: crate::test_tmp::TestDir,
        db: String,
        pass: String,
        master: NativeKeypair,
        master_id: String,
        field: String,
    }

    impl CredsFixture {
        fn new(seed: u8) -> Self {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let db = tmp.path().join("creds.db").to_str().unwrap().to_string();
            let pass = "ef".repeat(32);
            crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
            let master = NativeKeypair::from_secret_bytes(&[seed; 32]);
            let master_id = master.peer_id();
            let mark = testing::mint_for(&master_id, &[hex::encode([0x5au8; 32])]);
            let field = support_creds::encode_entries(&[mark]);
            Self { _tmp: tmp, db, pass, master, master_id, field }
        }

        /// One announce, exactly as `handle_message` assembles it: a genuine
        /// profile signature (always), and whatever the caller wants for the
        /// credentials field and ITS signature.
        fn announce(
            &self,
            updated_at: i64,
            creds: Option<&str>,
            creds_sig: Option<&str>,
        ) -> bool {
            let fields = crate::node::crypto_handler::ProfileFields {
                display_name: "Anon",
                ..Default::default()
            };
            let (sig, pk) = crate::node::crypto_handler::sign_profile(
                &self.master, &self.master_id, updated_at, &fields,
            );
            let (sig, pk) = (sig.unwrap(), pk.unwrap());
            let proof = crate::storage::ProfileProof {
                sig: &sig, pk: &pk, avatar_hash: "", banner_hash: "", assets_hash: "",
            };
            let (_, saved) = save_incoming_profile(
                &self.master_id, "Anon", "", "", updated_at,
                None, None, "", None, None, Some(proof), None, None, None,
                creds, creds_sig, (None, None), None, None, i64::MAX, &self.db, &self.pass,
            );
            saved
        }

        /// The master's real signature over `field` at `updated_at`.
        fn creds_sig(&self, updated_at: i64, field: &str) -> String {
            crate::node::crypto_handler::sign_support_creds(
                &self.master, &self.master_id, updated_at, Some(field),
            )
            .expect("a present field is always signed")
        }

        fn stored_creds(&self) -> String {
            crate::storage::MessageStore::open(&self.db, &self.pass)
                .unwrap()
                .load_profile(&self.master_id)
                .unwrap()
                .unwrap()
                .support_creds
        }
    }

    /// SHOP-1. The field is accepted ONLY under a valid master signature over it.
    /// There is no unsigned branch left to fall back to: a relay that stripped the
    /// signature from a master's FIRST announce used to keep that master on the
    /// legacy path forever, and could then write the field itself.
    ///
    /// Refusing PRESERVES. It never clears — that is the whole point.
    #[test]
    fn unsigned_support_creds_is_refused_and_preserved() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = CredsFixture::new(0x71);

        let sig = f.creds_sig(1_000, &f.field);
        assert!(f.announce(1_000, Some(&f.field), Some(&sig)), "the signed announce stores");
        assert_eq!(f.stored_creds(), f.field, "baseline: the mark is on the row");

        // The field, rewritten, with no signature at all.
        assert!(f.announce(2_000, Some(""), None));
        assert_eq!(f.stored_creds(), f.field, "an unsigned field must change nothing");

        // And a signature that is real but over something else: a captured
        // signature cannot be re-pointed at a different field or timestamp.
        assert!(f.announce(3_000, Some(""), Some(&f.creds_sig(1_000, &f.field))));
        assert_eq!(f.stored_creds(), f.field, "a mismatched signature is not a signature");

        crate::node::resolver::clear_all();
    }

    /// The holder's own explicit clear still works, because they sign it. This is
    /// the "hide every mark" path, and it has to survive the rule above.
    #[test]
    fn signed_empty_support_creds_clears() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = CredsFixture::new(0x72);

        let sig = f.creds_sig(1_000, &f.field);
        assert!(f.announce(1_000, Some(&f.field), Some(&sig)));
        assert_eq!(f.stored_creds(), f.field);

        let clear_sig = f.creds_sig(2_000, "");
        assert!(f.announce(2_000, Some(""), Some(&clear_sig)));
        assert_eq!(f.stored_creds(), "", "a SIGNED empty field is the holder clearing it");

        crate::node::resolver::clear_all();
    }

    /// The same clear without a signature is the exact frame a hostile relay
    /// writes, so it does nothing. Stated separately because it is the one that
    /// would be silent if it regressed: the marks would simply be gone.
    #[test]
    fn unsigned_empty_support_creds_does_not_clear() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = CredsFixture::new(0x73);

        let sig = f.creds_sig(1_000, &f.field);
        assert!(f.announce(1_000, Some(&f.field), Some(&sig)));
        assert_eq!(f.stored_creds(), f.field);

        assert!(f.announce(2_000, Some(""), None));
        assert_eq!(f.stored_creds(), f.field, "an unsigned clear is a relay, not the holder");

        crate::node::resolver::clear_all();
    }

    // -- #140: the name colour field at the ingest --------------------------

    struct ColorFixture {
        _tmp: crate::test_tmp::TestDir,
        db: String,
        pass: String,
        master: NativeKeypair,
        master_id: String,
    }

    impl ColorFixture {
        fn new(seed: u8) -> Self {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let db = tmp.path().join("color.db").to_str().unwrap().to_string();
            let pass = "ef".repeat(32);
            crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
            let master = NativeKeypair::from_secret_bytes(&[seed; 32]);
            let master_id = master.peer_id();
            Self { _tmp: tmp, db, pass, master, master_id }
        }

        /// One announce with a genuine profile signature and whatever the caller picks
        /// for the colour field and ITS signature. Returns whether the profile saved.
        fn announce(&self, updated_at: i64, color: Option<&str>, color_sig: Option<&str>) -> bool {
            self.announce_as(updated_at, "", color, color_sig)
        }

        fn announce_as(&self, updated_at: i64, status: &str, color: Option<&str>, color_sig: Option<&str>) -> bool {
            let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", status, ..Default::default() };
            let (sig, pk) = crate::node::crypto_handler::sign_profile(&self.master, &self.master_id, updated_at, &fields);
            let (sig, pk) = (sig.unwrap(), pk.unwrap());
            let proof = crate::storage::ProfileProof { sig: &sig, pk: &pk, avatar_hash: "", banner_hash: "", assets_hash: "" };
            save_incoming_profile(
                &self.master_id, "Anon", status, "", updated_at, None, None, "", None, None, Some(proof),
                None, None, None, None, None, (color, color_sig), None, None, i64::MAX, &self.db, &self.pass,
            )
            .1
        }

        /// The colour signature for the profile `announce` sends (status "").
        fn sig(&self, updated_at: i64, value: &str) -> String {
            self.sig_for(updated_at, "", value)
        }

        /// The colour signature for the profile `announce_as(updated_at, status)` sends.
        fn sig_for(&self, updated_at: i64, status: &str, value: &str) -> String {
            let psig = self.psig(updated_at, status);
            crate::node::name_color::sign(&self.master, &self.master_id, updated_at, Some(&psig), Some(value)).unwrap()
        }

        fn psig(&self, updated_at: i64, status: &str) -> String {
            let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", status, ..Default::default() };
            crate::node::crypto_handler::sign_profile(&self.master, &self.master_id, updated_at, &fields).0.unwrap()
        }

        fn stored(&self) -> String {
            crate::storage::MessageStore::open(&self.db, &self.pass)
                .unwrap()
                .load_profile_light(&self.master_id)
                .unwrap()
                .unwrap()
                .name_color
        }
    }

    /// Two announces at ONE stamp: the profile row keeps one of them, and the colour
    /// must be the kept one's. Both orders, so one of them meets a refused write.
    #[test]
    fn name_color_follows_the_profile_kept_at_an_equal_stamp() {
        let _lock = crate::node::resolver::test_lock();
        for first_red in [true, false] {
            crate::node::resolver::clear_all();
            // One key for both orders: which of the two signatures sorts higher is fixed.
            let f = ColorFixture::new(0x84);
            let (red, green) = ("1:ff2200", "1:22cc55");
            let sends = [("red", red), ("green", green)];
            let order: Vec<_> = if first_red { sends.to_vec() } else { sends.iter().rev().copied().collect() };
            for (status, color) in order {
                f.announce_as(20_000, status, Some(color), Some(&f.sig_for(20_000, status, color)));
            }
            let row = crate::storage::MessageStore::open(&f.db, &f.pass).unwrap().load_profile_light(&f.master_id).unwrap().unwrap();
            let want = if row.status == "red" { red } else { green };
            assert_eq!(row.name_color, want, "the colour of the profile the row kept (first_red={first_red})");
        }
        crate::node::resolver::clear_all();
    }

    #[test]
    fn name_color_lands_only_under_its_own_signature_and_absent_preserves() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x81);
        let blue = "1:3366ff,9933ff";

        assert!(f.announce(1_000, Some(blue), Some(&f.sig(1_000, blue))));
        assert_eq!(f.stored(), blue, "a signed colour lands");

        // A profile from a client that predates the field: absent preserves.
        assert!(f.announce(2_000, None, None));
        assert_eq!(f.stored(), blue, "an absent field keeps the colour");

        // Rewritten in flight, with no signature or another value's signature.
        assert!(f.announce(3_000, Some("1:ff0000"), None), "the signed rest of the profile still saves");
        assert_eq!(f.stored(), blue, "an unsigned colour changes nothing");
        assert!(f.announce(4_000, Some("1:ff0000"), Some(&f.sig(4_000, blue))));
        assert_eq!(f.stored(), blue, "a signature over another value is not a signature");
        assert!(f.announce(5_000, Some("1:ff0000"), Some(&f.sig(4_000, "1:ff0000"))));
        assert_eq!(f.stored(), blue, "a signature over another stamp is not a signature");

        // Stripped to a clear without a signature: the relay's favourite forgery.
        assert!(f.announce(6_000, Some(""), None));
        assert_eq!(f.stored(), blue, "an unsigned clear is a strip");

        // Signed but outside the grammar: the owner's own word, the hashed colour.
        assert!(f.announce(7_000, Some("1:FF0000"), Some(&f.sig(7_000, "1:FF0000"))));
        assert_eq!(f.stored(), "", "a signed field outside version 1 is a clear");

        crate::node::resolver::clear_all();
    }

    #[test]
    fn name_color_signed_clear_clears_and_an_older_announce_never_lands() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x82);
        let red = "1:ff3344";

        assert!(f.announce(10_000, Some(red), Some(&f.sig(10_000, red))));
        assert_eq!(f.stored(), red);

        // A genuinely signed OLDER announce: the profile row refuses it, so its colour
        // must not land either.
        let green = "1:22cc55";
        assert!(!f.announce(9_000, Some(green), Some(&f.sig(9_000, green))), "an older profile does not save");
        assert_eq!(f.stored(), red, "an older announce never lands its colour");

        // The owner's own signed clear.
        assert!(f.announce(11_000, Some(""), Some(&f.sig(11_000, ""))));
        assert_eq!(f.stored(), "", "a signed empty field is the owner clearing it");

        // A later version the owner signed reads as the hashed colour, not a stale one.
        assert!(f.announce(12_000, Some(red), Some(&f.sig(12_000, red))));
        assert!(f.announce(13_000, Some("2:anim"), Some(&f.sig(13_000, "2:anim"))));
        assert_eq!(f.stored(), "", "a newer version than this build draws is stored as a clear");

        crate::node::resolver::clear_all();
    }

    /// Compatibility with 0.14.0 (#140). Neither build denies unknown fields, so a
    /// 0.14.0 profile (no colour fields) parses and saves here, and our announce WITH
    /// the field still verifies on the unchanged `hollow-profile2` path a 0.14.0
    /// receiver runs.
    #[test]
    fn name_color_profiles_cross_0_14_0_both_ways() {
        use crate::node::types::HavenMessage;
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x83);
        let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", ..Default::default() };
        let (sig, pk) = crate::node::crypto_handler::sign_profile(&f.master, &f.master_id, 1_000, &fields);
        let new = HavenMessage::ProfileUpdate {
            display_name: "Anon".into(), status: String::new(), about_me: String::new(), updated_at: 1_000,
            avatar_b64: String::new(), banner_b64: String::new(), is_invisible: false, twitch_username: String::new(),
            device_list: None, avatar_hash: String::new(), banner_hash: String::new(), showcase_board: Some(String::new()),
            showcase_assets_b64: String::new(), showcase_assets_hash: String::new(), avatar_frame: Some(String::new()),
            avatar_anim: Some(String::new()), banner_anim: Some(String::new()), support_creds: None, support_creds_sig: None,
            background: None, name_color: Some("1:ff8800".into()), name_color_sig: Some(f.sig(1_000, "1:ff8800")),
            profile_sig: sig, profile_pk: pk, card: None, stream_overlay: None,
        };
        let json = serde_json::to_value(&new).unwrap();
        assert_eq!(json["name_color"], "1:ff8800");

        // New -> 0.14.0: the profile signature a 0.14.0 receiver checks covers none of
        // the new fields, and an unknown key is ignored by the same derive 0.14.0 has.
        let mut with_unknown = json.clone();
        with_unknown["zz_a_field_from_the_future"] = serde_json::json!({"x": 1});
        let HavenMessage::ProfileUpdate { profile_sig, profile_pk, updated_at, .. } =
            serde_json::from_value::<HavenMessage>(with_unknown).expect("unknown keys are ignored")
        else {
            panic!("not a profile")
        };
        assert!(crate::node::crypto_handler::verify_profile_signature(
            &f.master_id, updated_at, &fields, profile_sig.as_deref(), profile_pk.as_deref(),
        ));
        assert_eq!(
            crate::node::crypto_handler::profile_signing_payload(&f.master_id, 1_000, &fields),
            crate::node::crypto_handler::profile_signing_payload(&f.master_id, 1_000, &fields),
        );

        // 0.14.0 -> new: the same frame with both colour keys gone parses as absent and
        // saves, keeping the colour we hold.
        assert!(f.announce(500, Some("1:3366ff"), Some(&f.sig(500, "1:3366ff"))));
        let mut old = json;
        let obj = old.as_object_mut().unwrap();
        obj.remove("name_color");
        obj.remove("name_color_sig");
        let HavenMessage::ProfileUpdate { name_color, name_color_sig, .. } =
            serde_json::from_value::<HavenMessage>(old).expect("a 0.14.0 profile parses")
        else {
            panic!("not a profile")
        };
        assert_eq!((name_color.as_deref(), name_color_sig.as_deref()), (None, None));
        assert!(f.announce(1_000, name_color.as_deref(), name_color_sig.as_deref()), "a 0.14.0 profile saves");
        assert_eq!(f.stored(), "1:3366ff", "and preserves the colour we hold");

        crate::node::resolver::clear_all();
    }

    impl ColorFixture {
        /// The owner's profile stamped `at` as a co-member relays it, with whatever
        /// colour field and colour signature the relayer forwards.
        fn relayed(&self, at: i64, status: &str, color: Option<&str>, color_sig: Option<String>) -> super::RelayedProfile {
            let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", status, ..Default::default() };
            let (profile_sig, profile_pk) = crate::node::crypto_handler::sign_profile(&self.master, &self.master_id, at, &fields);
            super::RelayedProfile {
                source_peer_id: self.master_id.clone(),
                display_name: "Anon".into(),
                status: status.into(),
                about_me: String::new(),
                updated_at: at,
                avatar_b64: String::new(),
                twitch_username: String::new(),
                avatar_hash: String::new(),
                banner_hash: String::new(),
                showcase_board: String::new(),
                showcase_assets_hash: String::new(),
                avatar_frame: String::new(),
                avatar_anim: String::new(),
                banner_anim: String::new(),
                name_color: color.map(str::to_string),
                background: None,
                name_color_sig: color_sig,
                profile_sig,
                profile_pk,
            }
        }

        async fn take_relay(&self, relayed: super::RelayedProfile) {
            let (tx, _rx) = tokio::sync::mpsc::channel(16);
            let mut states = std::collections::HashMap::new();
            let us = NativeKeypair::from_secret_bytes(&[0x7e; 32]).peer_id();
            super::handle_profile_relay(&tx, &mut states, relayed, &us, i64::MAX, &self.db, &self.pass).await;
        }

        fn row(&self) -> crate::storage::messages::StoredProfile {
            crate::storage::MessageStore::open(&self.db, &self.pass).unwrap().load_profile(&self.master_id).unwrap().unwrap()
        }
    }

    /// Decision (1) of #140: whatever its owner signed that is not a version 1 colour
    /// (a later version, a space, past 64 bytes, a malformed v1) shows the hashed
    /// colour; it never leaves the old colour showing.
    #[test]
    fn name_color_a_signed_later_version_never_leaves_the_old_colour_showing() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x85);
        let red = "1:ff2200";
        let long = format!("2:{}", "ab".repeat(40));
        for (i, later) in ["2:wave 1.5s ff2200,00aaff", long.as_str(), "1:FF2200", "2:é"].into_iter().enumerate() {
            let at = 1_000 + 2 * i as i64;
            assert!(f.announce(at, Some(red), Some(&f.sig(at, red))));
            assert_eq!(f.stored(), red);
            assert!(f.announce(at + 1, Some(later), Some(&f.sig(at + 1, later))));
            assert_eq!(f.stored(), "", "{later:?} kept the stale colour");
        }
        crate::node::resolver::clear_all();
    }

    /// A colour signed for a NEWER profile lands whatever its signature sorts against
    /// the one held: the equal-stamp tie-break never outlives its stamp.
    #[test]
    fn name_color_a_newer_profiles_colour_lands_whatever_its_signature_sorts() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x89);
        let colors = ["1:ff2200", "1:22cc55", "1:3366ff", "", "1:9933ff", "1:ffcc00"];
        for i in 0..24 {
            let (at, c) = (1_000 + i as i64, colors[i % colors.len()]);
            assert!(f.announce_as(at, &format!("s{i}"), Some(c), Some(&f.sig_for(at, &format!("s{i}"), c))));
            assert_eq!(f.stored(), c, "the colour of the profile stamped {at}");
        }
        crate::node::resolver::clear_all();
    }

    /// Two announces at ONE stamp with the same profile (so one deterministic profile
    /// signature) but different colours: every replica keeps the same colour,
    /// whichever arrives first, directly or relayed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn name_color_equal_stamp_equal_profile_converges() {
        let _lock = crate::node::resolver::test_lock();
        let (red, green) = ("1:ff2200", "1:22cc55");
        let mut kept = Vec::new();
        for (first, second) in [(red, green), (green, red)] {
            crate::node::resolver::clear_all();
            let f = ColorFixture::new(0x86);
            for c in [first, second] {
                assert!(f.announce_as(5_000, "same", Some(c), Some(&f.sig_for(5_000, "same", c))));
            }
            kept.push(f.stored());
            // The same race when the second copy arrives relayed.
            let g = ColorFixture::new(0x86);
            assert!(g.announce_as(5_000, "same", Some(first), Some(&g.sig_for(5_000, "same", first))));
            g.take_relay(g.relayed(5_000, "same", Some(second), Some(g.sig_for(5_000, "same", second)))).await;
            kept.push(g.stored());
        }
        crate::node::resolver::clear_all();
        assert!(kept.iter().all(|c| *c == kept[0]), "replicas kept different colours for one profile: {kept:?}");
    }

    /// A `ProfileRelay` (ProfileRequestFor, the owner offline) carries the colour under
    /// its own signature: a colour the owner cleared clears, and nothing the relayer
    /// could change or strip lands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn name_color_rides_a_relayed_profile_and_a_cleared_colour_clears() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x87);
        let red = "1:ff2200";
        assert!(f.announce_as(1_000, "red", Some(red), Some(&f.sig_for(1_000, "red", red))));

        // A relayer that predates the field (or forwards nothing): preserve.
        f.take_relay(f.relayed(2_000, "old relayer", None, None)).await;
        assert_eq!((f.row().updated_at, f.stored().as_str()), (2_000, red), "an absent colour preserves");
        // Rewritten or stripped by the relayer: refused, preserves.
        f.take_relay(f.relayed(3_000, "unsigned", Some(""), None)).await;
        assert_eq!((f.row().updated_at, f.stored().as_str()), (3_000, red), "an unsigned strip");
        f.take_relay(f.relayed(4_000, "stale sig", Some("1:00ff00"), Some(f.sig_for(3_000, "stale sig", "1:00ff00")))).await;
        assert_eq!((f.row().updated_at, f.stored().as_str()), (4_000, red), "a signature for another stamp");
        let other = NativeKeypair::from_secret_bytes(&[0x7f; 32]);
        let forged =
            crate::node::name_color::sign(&other, &f.master_id, 5_000, Some(&f.psig(5_000, "forged")), Some("1:00ff00"));
        f.take_relay(f.relayed(5_000, "forged", Some("1:00ff00"), forged)).await;
        assert_eq!((f.row().updated_at, f.stored().as_str()), (5_000, red), "somebody else's signature");

        // The owner cleared it at 6_000; that profile reaches us only relayed.
        f.take_relay(f.relayed(6_000, "cleared", Some(""), Some(f.sig_for(6_000, "cleared", "")))).await;
        assert_eq!((f.row().updated_at, f.stored().as_str()), (6_000, ""), "the owner's clear rides the relay");
        // A new colour the same way, then an OLDER relayed colour never lands.
        let blue = "1:3366ff";
        f.take_relay(f.relayed(7_000, "blue", Some(blue), Some(f.sig_for(7_000, "blue", blue)))).await;
        assert_eq!(f.stored(), blue);
        f.take_relay(f.relayed(6_500, "older", Some(red), Some(f.sig_for(6_500, "older", red)))).await;
        assert_eq!((f.row().updated_at, f.stored().as_str()), (7_000, blue), "an older relayed colour");
        crate::node::resolver::clear_all();
    }

    /// What a relayer forwards: the stored colour only while its signature still
    /// covers the row's stamp, so a relayed copy never carries a stale or converted
    /// colour; and the frame round-trips through the wire.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn name_color_a_relayer_forwards_only_a_colour_signed_for_the_row() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x88);
        let relayable = |p: crate::storage::messages::StoredProfile| {
            super::relayable_name_color(
                &f.master_id, p.updated_at, p.profile_sig.as_deref().unwrap(), p.name_color_signed, p.name_color_sig,
                p.profile_pk.as_deref().unwrap(),
            )
        };
        let red = "1:ff2200";
        assert!(f.announce(1_000, Some(red), Some(&f.sig(1_000, red))));
        let (color, sig) = relayable(f.row());
        assert_eq!(color.as_deref(), Some(red));

        // The frame a 0.14.1 relayer sends lands on another replica whole.
        let g = ColorFixture::new(0x88);
        let mut frame = g.relayed(1_000, "", None, None);
        (frame.name_color, frame.name_color_sig) = (color, sig);
        g.take_relay(frame).await;
        assert_eq!(g.stored(), red, "the relayed colour lands");

        // A profile from a client without the field moves the stamp: the colour stays
        // shown here but its signature no longer covers the row, so it is not relayed.
        assert!(f.announce(2_000, None, None));
        assert_eq!(f.stored(), red);
        assert_eq!(relayable(f.row()), (None, None), "a colour held over from an older stamp");
        // A later version shown as a clear travels as the owner signed it, while small.
        assert!(f.announce(3_000, Some("2:anim"), Some(&f.sig(3_000, "2:anim"))));
        assert_eq!(f.stored(), "");
        assert_eq!(relayable(f.row()).0.as_deref(), Some("2:anim"), "a later version rides on");
        let long = format!("2:{}", "a".repeat(crate::node::name_color::RELAY_MAX));
        assert!(f.announce(3_500, Some(&long), Some(&f.sig(3_500, &long))));
        assert_eq!((f.stored().as_str(), relayable(f.row())), ("", (None, None)), "past RELAY_MAX: shown clear, never relayed");
        // A new profile at the same stamp with a different profile signature drops it too.
        assert!(f.announce(4_000, Some(red), Some(&f.sig(4_000, red))));
        assert!(relayable(f.row()).0.is_some());

        // The wire: a 0.14.1 ProfileRelay carries both keys; one without them parses.
        let (color, sig) = relayable(f.row());
        let msg = crate::node::types::HavenMessage::ProfileRelay {
            source_peer_id: f.master_id.clone(), display_name: "Anon".into(), status: String::new(), about_me: String::new(),
            updated_at: 4_000, avatar_b64: String::new(), twitch_username: String::new(), avatar_hash: String::new(),
            banner_hash: String::new(), showcase_board: String::new(), showcase_assets_hash: String::new(),
            avatar_frame: String::new(), avatar_anim: String::new(), banner_anim: String::new(),
            profile_sig: None, profile_pk: None, name_color: color, name_color_sig: sig, background: None,
        };
        let mut json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["name_color"], red);
        json.as_object_mut().unwrap().remove("name_color_sig");
        json.as_object_mut().unwrap().remove("name_color");
        let crate::node::types::HavenMessage::ProfileRelay { name_color, name_color_sig, .. } =
            serde_json::from_value(json).expect("a 0.14.0 relay parses")
        else {
            panic!("not a relay")
        };
        assert_eq!((name_color, name_color_sig), (None, None));
        crate::node::resolver::clear_all();
    }

    /// The three profile frames as 0.14.0 declares them (copied from `v0.14.0-beta`
    /// `node/types.rs`, nested types as raw JSON): 0.14.0 parses ours with the colour
    /// keys, and ours parses 0.14.0's without them as absent.
    mod old014 {
        use serde::{Deserialize, Serialize};
        use serde_json::Value;

        #[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
        pub struct Profile {
            pub display_name: String,
            pub status: String,
            pub about_me: String,
            pub updated_at: i64,
            #[serde(default)] pub avatar_b64: String,
            #[serde(default)] pub banner_b64: String,
            #[serde(default)] pub is_invisible: bool,
            #[serde(default)] pub twitch_username: String,
            #[serde(default)] pub device_list: Option<Value>,
            #[serde(default)] pub avatar_hash: String,
            #[serde(default)] pub banner_hash: String,
            #[serde(default)] pub showcase_board: Option<String>,
            #[serde(default)] pub showcase_assets_b64: String,
            #[serde(default)] pub showcase_assets_hash: String,
            #[serde(default)] pub avatar_frame: Option<String>,
            #[serde(default)] pub avatar_anim: Option<String>,
            #[serde(default)] pub banner_anim: Option<String>,
            #[serde(default)] pub support_creds: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub support_creds_sig: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub profile_sig: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub profile_pk: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub card: Option<Value>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub stream_overlay: Option<Value>,
        }

        #[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
        pub struct Relay {
            #[serde(default)] pub source_peer_id: String,
            #[serde(default)] pub display_name: String,
            #[serde(default)] pub status: String,
            #[serde(default)] pub about_me: String,
            #[serde(default)] pub updated_at: i64,
            #[serde(default)] pub avatar_b64: String,
            #[serde(default)] pub twitch_username: String,
            #[serde(default)] pub avatar_hash: String,
            #[serde(default)] pub banner_hash: String,
            #[serde(default)] pub showcase_board: String,
            #[serde(default)] pub showcase_assets_hash: String,
            #[serde(default)] pub avatar_frame: String,
            #[serde(default)] pub avatar_anim: String,
            #[serde(default)] pub banner_anim: String,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub profile_sig: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub profile_pk: Option<String>,
        }

        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        #[serde(tag = "type")]
        pub enum Haven {
            #[serde(rename = "profile_update")]
            ProfileUpdate(Profile),
            #[serde(rename = "profile_relay")]
            ProfileRelay(Relay),
        }

        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        #[serde(tag = "t")]
        pub enum Envelope {
            #[serde(rename = "srv_profile")]
            ProfileUpdate(Profile),
        }
    }

    /// 0.15.2's profile frames: 0.14.0's and the name colour (`v0.15.2-beta`).
    mod old0152 {
        use serde::{Deserialize, Serialize};

        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        pub struct Coloured<T> {
            #[serde(flatten)] pub base: T,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub name_color: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")] pub name_color_sig: Option<String>,
        }
    }

    /// The value and field a background test sends, signed for the fixture's profile.
    impl ColorFixture {
        fn background(&self, at: i64, status: &str, value: &str) -> crate::node::types::BackgroundField {
            let psig = self.psig(at, status);
            *crate::node::profile_background::own_field(&self.master, &self.master_id, at, Some(&psig), value, at).unwrap()
        }

        /// One announce with a genuine profile signature and the given background.
        fn announce_bg(&self, at: i64, status: &str, field: Option<&crate::node::types::BackgroundField>) -> bool {
            let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", status, ..Default::default() };
            let (sig, pk) = crate::node::crypto_handler::sign_profile(&self.master, &self.master_id, at, &fields);
            let (sig, pk) = (sig.unwrap(), pk.unwrap());
            let proof = crate::storage::ProfileProof { sig: &sig, pk: &pk, avatar_hash: "", banner_hash: "", assets_hash: "" };
            save_incoming_profile(
                &self.master_id, "Anon", status, "", at, None, None, "", None, None, Some(proof),
                None, None, None, None, None, (None, None), field, None, i64::MAX, &self.db, &self.pass,
            )
            .1
        }
    }

    fn bg(b: u8) -> String {
        format!("1:{}", hex::encode([b; 32]))
    }

    /// #187: the ingest keeps what it holds for an absent, forged, moved, stale or
    /// stripped field, and takes the owner's own set, change and clear.
    #[test]
    fn background_lands_only_under_its_own_signature() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x90);
        let held = || f.row().background.expect("heard of");
        assert!(f.announce_bg(1_000, "", Some(&f.background(1_000, "", &bg(1)))));
        assert_eq!(held(), bg(1));
        assert!(f.announce_bg(2_000, "", None), "an older client's profile saves");
        assert_eq!(held(), bg(1), "absent preserves");
        let field = |value: String, sig: String| crate::node::types::BackgroundField { value, at: if sig.is_empty() { 3_000 } else { 3_001 }, sig };
        for (at, what, bad) in [
            (3_000, "unsigned", field(bg(2), String::new())),
            (3_001, "stripped", field(String::new(), f.background(3_001, "", &bg(1)).sig)),
            (3_002, "from an older profile", f.background(1_000, "", &bg(2))),
            (3_003, "from a sibling profile", f.background(3_003, "other", &bg(2))),
        ] {
            assert!(f.announce_bg(at, "", Some(&bad)), "{what}: the signed profile still lands");
            assert_eq!(held(), bg(1), "{what}");
        }
        // The whole older frame, replayed: neither the row nor the field moves.
        assert!(!f.announce_bg(500, "", Some(&f.background(500, "", &bg(3)))));
        assert_eq!(held(), bg(1), "a stale frame");
        assert!(f.announce_bg(4_000, "", Some(&f.background(4_000, "", &bg(4)))));
        assert_eq!(held(), bg(4), "a change");
        assert!(f.announce_bg(5_000, "", Some(&f.background(5_000, "", "2:later"))));
        assert_eq!(held(), "", "a later version is never a stale picture");
        assert!(f.announce_bg(6_000, "", Some(&f.background(6_000, "", &bg(5)))));
        assert!(f.announce_bg(7_000, "", Some(&f.background(7_000, "", ""))));
        assert_eq!(held(), "", "the owner's clear");
        crate::node::resolver::clear_all();
    }

    /// #187: the same rules when another member hands the profile over, and what a
    /// relayer may forward.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn background_rides_a_relayed_profile_only_as_its_owner_signed_it() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x91);
        let relayed = |at: i64, field: Option<crate::node::types::BackgroundField>| {
            let mut r = f.relayed(at, "", None, None);
            r.background = field.map(Box::new);
            r
        };
        f.take_relay(relayed(1_000, Some(f.background(1_000, "", &bg(1))))).await;
        let held = || f.row().background.expect("heard of");
        assert_eq!(held(), bg(1));
        let mut swapped = f.background(2_000, "", &bg(1));
        swapped.value = bg(2);
        f.take_relay(relayed(2_000, Some(swapped))).await;
        assert_eq!((f.row().updated_at, held()), (2_000, bg(1)), "a relayer's swap preserves");

        let forwards = || match super::profile_relay_frame(&f.master_id, f.row()) {
            Some(crate::node::types::HavenMessage::ProfileRelay { background, .. }) => background,
            _ => panic!("no frame"),
        };
        assert_eq!(forwards(), None, "a field held over from an older profile is not forwarded");
        // The very profile we hold can still bring the field it lacked.
        f.take_relay(relayed(2_000, Some(f.background(2_000, "", &bg(3))))).await;
        assert_eq!(held(), bg(3));
        assert_eq!(forwards().map(|b| *b), Some(f.background(2_000, "", &bg(3))));
        let psig = f.psig(2_500, "");
        let kept = *crate::node::profile_background::own_field(&f.master, &f.master_id, 2_500, Some(&psig), &bg(3), 2_000).unwrap();
        f.take_relay(relayed(2_500, Some(kept.clone()))).await;
        assert_eq!(forwards().map(|b| *b), Some(kept), "with the moment it was chosen");
        f.take_relay(relayed(3_000, Some(f.background(3_000, "", "")))).await;
        assert_eq!(held(), "", "the owner's clear, relayed");
        crate::node::resolver::clear_all();
    }

    /// What the fixture's identity announces of its background from the row it holds.
    fn own_field_now(f: &ColorFixture) -> Option<crate::node::types::BackgroundField> {
        let Some(crate::node::types::HavenMessage::ProfileUpdate { background, .. }) =
            super::own_profile_update(&f.master, &f.master_id, false, false, None, &f.db, &f.pass)
        else {
            panic!("no announce")
        };
        background.map(|b| *b)
    }

    fn own_background(f: &ColorFixture) -> Option<String> {
        own_field_now(f).map(|b| b.value)
    }

    /// `f`, a device of its identity, sets its background by an edit made there.
    fn chooses(f: &ColorFixture, at: i64, value: &str) {
        let store = crate::storage::MessageStore::lease(&f.db, &f.pass).unwrap();
        store.save_profile(&f.master_id, "Anon", "", "", at, None, None, "", None, None, None, None, None, None, None).unwrap();
        assert!(store.set_background(&f.master_id, value, None, at).unwrap());
    }

    /// P1-1: a device that has just been updated holds our profile but never heard of the
    /// background another device of ours set. It says nothing about it, never a clear.
    #[test]
    fn rev187_a_background_never_heard_of_is_not_announced_as_a_clear() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x9a);
        assert!(f.announce_bg(1_000, "", None), "the row as 0.15.2 left it");
        assert_eq!(own_background(&f), None);
        assert!(f.announce_bg(2_000, "", Some(&f.background(2_000, "", &bg(1)))));
        assert_eq!(own_background(&f), Some(bg(1)), "CONTROL: once heard of it is announced");
        assert!(f.announce_bg(3_000, "", Some(&f.background(3_000, "", ""))));
        assert_eq!(own_background(&f).as_deref(), Some(""), "CONTROL: so is a Remove");
        crate::node::resolver::clear_all();
    }

    /// P1-1, second half: a sibling on a later build signed a value this build cannot
    /// read; it is repeated word for word, and one too long to keep is passed over.
    #[test]
    fn rev187_a_later_builds_background_is_announced_word_for_word() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x9b);
        assert!(f.announce_bg(1_000, "", Some(&f.background(1_000, "", "2:later"))));
        assert_eq!(f.row().background.as_deref(), Some(""), "it shows as none");
        assert_eq!(own_background(&f).as_deref(), Some("2:later"));
        assert!(f.announce_bg(2_000, "", Some(&f.background(2_000, "", &"2".repeat(300)))));
        assert_eq!(own_background(&f), None);
        crate::node::resolver::clear_all();
    }

    /// The desktop removed the background while the phone was away; a laptop that never
    /// heard of backgrounds then edited the status, and the phone met that edit first.
    #[test]
    fn last187_a_removed_background_stays_removed() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        // The phone: the picture of edit 1, then the laptop's edit 3 without the field.
        let phone = ColorFixture::new(0x9c);
        assert!(phone.announce_bg(1_000, "", Some(&phone.background(1_000, "", &bg(1)))));
        assert!(phone.announce_bg(3_000, "laptop", None));
        let phones = own_field_now(&phone).expect("the phone announces edit 3");
        assert_eq!(phones.value, bg(1), "precondition: the phone knows nothing of the Remove");
        // The desktop: its own Remove as edit 2, then the laptop's edit 3, then the phone.
        let desktop = ColorFixture::new(0x9c);
        assert!(desktop.announce_bg(1_000, "", Some(&desktop.background(1_000, "", &bg(1)))));
        chooses(&desktop, 2_000, "");
        assert!(desktop.announce_bg(3_000, "laptop", None));
        assert_eq!(own_background(&desktop).as_deref(), Some(""), "CONTROL: still removed");
        desktop.announce_bg(3_000, "laptop", Some(&phones));
        assert_eq!(own_background(&desktop).as_deref(), Some(""), "the removed picture is back on the device that removed it");
        // And the phone, the device that missed it, learns of the Remove.
        phone.announce_bg(3_000, "laptop", own_field_now(&desktop).as_ref());
        assert_eq!(own_background(&phone).as_deref(), Some(""));
        crate::node::resolver::clear_all();
    }

    /// Two devices that each chose, a 0.15.2 laptop's edit both hold, and whoever else hears
    /// the two (a third updated device, a friend): all end with the later choice, whichever
    /// they hear first and whichever signature is higher.
    #[test]
    fn last187_every_row_ends_with_the_later_choice() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        for (seed, status) in (0xa0..0xa6u8).flat_map(|s| [(s, "x"), (s, "y")]) {
            let [desktop, phone, other] = [(); 3].map(|_| ColorFixture::new(seed));
            assert!(other.announce_bg(1_000, "", Some(&other.background(1_000, "", &bg(1)))));
            chooses(&desktop, 1_000, &bg(1));
            chooses(&phone, 2_000, "");
            for f in [&desktop, &phone, &other] {
                assert!(f.announce_bg(3_000, status, None), "the laptop's edit");
            }
            let (old, new) = (own_field_now(&desktop).unwrap(), own_field_now(&phone).unwrap());
            assert_eq!((old.value.clone(), old.at, new.value.as_str(), new.at), (bg(1), 1_000, "", 2_000));
            desktop.announce_bg(3_000, status, Some(&new));
            phone.announce_bg(3_000, status, Some(&old));
            for f in if seed % 2 == 0 { [&old, &new] } else { [&new, &old] } {
                other.announce_bg(3_000, status, Some(f));
            }
            for (f, who) in [(&desktop, "desktop"), (&phone, "phone"), (&other, "other")] {
                assert_eq!(f.row().background.as_deref(), Some(""), "{who} {seed:x} {status}");
            }
            assert_eq!(own_field_now(&desktop), own_field_now(&phone), "and they announce the same");
        }
        crate::node::resolver::clear_all();
    }

    /// A 0.15.2 laptop hands the desktop's newest edit on without its background before the
    /// desktop itself is heard: the new picture still lands on a phone that had removed one.
    #[test]
    fn last187_an_old_sibling_never_hides_a_new_choice() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let phone = ColorFixture::new(0x9d);
        chooses(&phone, 2_000, "");
        assert!(phone.announce_bg(4_000, "", None), "through the laptop");
        assert_eq!(own_background(&phone).as_deref(), Some(""));
        phone.announce_bg(4_000, "", Some(&phone.background(4_000, "", &bg(2))));
        assert_eq!(own_background(&phone), Some(bg(2)));
        crate::node::resolver::clear_all();
    }

    /// `to` takes the profile and field `from` announces now, as a sibling's or a friend's frame.
    fn at187_take(to: &ColorFixture, at: i64, status: &str, from: &ColorFixture) {
        to.announce_bg(at, status, own_field_now(from).as_ref());
    }
    fn at187_edit(f: &ColorFixture, at: i64, status: &str) {
        let st = crate::storage::MessageStore::lease(&f.db, &f.pass).unwrap();
        assert!(st.save_profile(&f.master_id, "Anon", status, "", at, None, None, "", None, None, None, None, None, None, None).unwrap());
    }

    /// The desktop chose while its clock ran two hours ahead; the clock is right again.
    #[test]
    fn at187_a_clock_once_ahead_never_beats_a_later_choice() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let now = crate::node::frame_auth::now_ms();
        let [desktop, phone] = [(); 2].map(|_| ColorFixture::new(0xb3));
        chooses(&desktop, now + 7_200_000, &bg(1));
        at187_edit(&desktop, now, "fixed");
        at187_take(&phone, now, "fixed", &desktop);
        assert_eq!(phone.row().background, Some(bg(1)), "CONTROL: the choice arrives");
        // The desktop is away; the phone removes it, the desktop edits its status before it hears.
        chooses(&phone, now + 1_000, "");
        at187_edit(&desktop, now + 2_000, "again");
        at187_take(&phone, now + 2_000, "again", &desktop);
        assert_eq!(phone.row().background.as_deref(), Some(""), "the removed picture is back");
    }

    /// #187: 0.14.0 and 0.15.2 parse a profile that carries a background and verify the
    /// WHOLE of it, since the field is outside `hollow-profile2`; theirs reads as absent.
    #[test]
    fn background_frames_cross_0_14_0_and_0_15_2_both_ways() {
        use crate::node::types::HavenMessage;
        let f = ColorFixture::new(0x92);
        let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", ..Default::default() };
        let (sig, pk) = crate::node::crypto_handler::sign_profile(&f.master, &f.master_id, 1_000, &fields);
        let update = HavenMessage::ProfileUpdate {
            display_name: "Anon".into(), status: String::new(), about_me: String::new(), updated_at: 1_000,
            avatar_b64: String::new(), banner_b64: String::new(), is_invisible: false, twitch_username: String::new(),
            device_list: None, avatar_hash: String::new(), banner_hash: String::new(), showcase_board: Some(String::new()),
            showcase_assets_b64: String::new(), showcase_assets_hash: String::new(), avatar_frame: Some(String::new()),
            avatar_anim: Some(String::new()), banner_anim: Some(String::new()), support_creds: None, support_creds_sig: None,
            name_color: Some("1:ff8800".into()), name_color_sig: Some(f.sig(1_000, "1:ff8800")),
            background: Some(Box::new(f.background(1_000, "", &bg(1)))),
            profile_sig: sig.clone(), profile_pk: pk, card: None, stream_overlay: None,
        };
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(json["background"]["value"], bg(1));
        let whole = |p: &old014::Profile| {
            let theirs = crate::node::crypto_handler::ProfileFields {
                display_name: &p.display_name, status: &p.status, about_me: &p.about_me, ..Default::default()
            };
            crate::node::crypto_handler::verify_profile_signature(
                &f.master_id, p.updated_at, &theirs, p.profile_sig.as_deref(), p.profile_pk.as_deref(),
            )
        };
        let old: old014::Haven = serde_json::from_value(json.clone()).expect("0.14.0 parses it");
        let old014::Haven::ProfileUpdate(p) = &old else { panic!("not a profile") };
        assert!(whole(p), "0.14.0 takes the whole profile");
        let mid: old0152::Coloured<old014::Profile> = serde_json::from_value(json).expect("0.15.2 parses it");
        assert!(whole(&mid.base) && mid.name_color.as_deref() == Some("1:ff8800"), "0.15.2 takes the whole profile");

        for theirs in [serde_json::to_value(&old).unwrap(), {
            let mut v = serde_json::to_value(&mid).unwrap();
            v["type"] = "profile_update".into();
            v
        }] {
            let HavenMessage::ProfileUpdate { background, profile_sig, .. } =
                serde_json::from_value(theirs).expect("an older profile parses")
            else {
                panic!("not a profile")
            };
            assert_eq!((background, &profile_sig), (None, &sig));
        }
    }

    #[test]
    fn name_color_frames_parse_on_a_0_14_0_shaped_copy_both_ways() {
        use crate::node::types::{HavenMessage, MessageEnvelope};
        let f = ColorFixture::new(0x8d);
        let (psig, ppk) = (f.psig(1_000, ""), "cGs=".to_string());
        let (color, color_sig) = (Some("1:ff8800".to_string()), Some(f.sig(1_000, "1:ff8800")));
        let update = HavenMessage::ProfileUpdate {
            display_name: "Anon".into(), status: String::new(), about_me: String::new(), updated_at: 1_000,
            avatar_b64: String::new(), banner_b64: String::new(), is_invisible: false, twitch_username: String::new(),
            device_list: None, avatar_hash: "ah".into(), banner_hash: String::new(), showcase_board: Some(String::new()),
            showcase_assets_b64: String::new(), showcase_assets_hash: String::new(), avatar_frame: Some(String::new()),
            avatar_anim: Some(String::new()), banner_anim: Some(String::new()), support_creds: None, support_creds_sig: None,
            background: None, name_color: color.clone(), name_color_sig: color_sig.clone(),
            profile_sig: Some(psig.clone()), profile_pk: Some(ppk.clone()), card: None, stream_overlay: None,
        };
        let envelope = MessageEnvelope::ProfileUpdate {
            display_name: "Anon".into(), status: String::new(), about_me: String::new(), updated_at: 1_000,
            avatar_b64: String::new(), banner_b64: String::new(), is_invisible: false, twitch_username: String::new(),
            device_list: None, avatar_hash: "ah".into(), banner_hash: String::new(), showcase_board: Some(String::new()),
            showcase_assets_b64: String::new(), showcase_assets_hash: String::new(), avatar_frame: Some(String::new()),
            avatar_anim: Some(String::new()), banner_anim: Some(String::new()), support_creds: None, support_creds_sig: None,
            background: None, name_color: color.clone(), name_color_sig: color_sig.clone(),
            profile_sig: Some(psig.clone()), profile_pk: Some(ppk.clone()), card: None, stream_overlay: None,
        };
        let relay = HavenMessage::ProfileRelay {
            source_peer_id: f.master_id.clone(), display_name: "Anon".into(), status: String::new(), about_me: String::new(),
            updated_at: 1_000, avatar_b64: String::new(), twitch_username: String::new(), avatar_hash: "ah".into(),
            banner_hash: String::new(), showcase_board: String::new(), showcase_assets_hash: String::new(),
            avatar_frame: String::new(), avatar_anim: String::new(), banner_anim: String::new(),
            profile_sig: Some(psig.clone()), profile_pk: Some(ppk.clone()), background: None, name_color: color.clone(), name_color_sig: color_sig,
        };

        // New -> 0.14.0: every frame parses, keys and all, and the signed parts survive.
        for json in [serde_json::to_value(&update).unwrap(), serde_json::to_value(&relay).unwrap()] {
            assert_eq!(json["name_color"], "1:ff8800");
            let old: old014::Haven = serde_json::from_value(json.clone()).expect("0.14.0 parses a 0.14.1 frame");
            let (sig, at) = match &old {
                old014::Haven::ProfileUpdate(p) => (p.profile_sig.clone(), p.updated_at),
                old014::Haven::ProfileRelay(r) => (r.profile_sig.clone(), r.updated_at),
            };
            assert_eq!((sig.as_deref(), at), (Some(psig.as_str()), 1_000));
        }
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["name_color"], "1:ff8800");
        let old: old014::Envelope = serde_json::from_value(json).expect("0.14.0 parses a 0.14.1 server profile");
        let old014::Envelope::ProfileUpdate(p) = old;
        assert_eq!(p.profile_sig.as_deref(), Some(psig.as_str()));

        // 0.14.0 -> new: its frames carry no colour keys and read as absent.
        let old: old014::Haven = serde_json::from_value(serde_json::to_value(&update).unwrap()).unwrap();
        let HavenMessage::ProfileUpdate { name_color, name_color_sig, profile_sig, .. } =
            serde_json::from_value::<HavenMessage>(serde_json::to_value(&old).unwrap()).expect("a 0.14.0 profile parses")
        else {
            panic!("not a profile")
        };
        assert_eq!((name_color, name_color_sig, profile_sig.as_deref()), (None, None, Some(psig.as_str())));
        let old: old014::Haven = serde_json::from_value(serde_json::to_value(&relay).unwrap()).unwrap();
        let HavenMessage::ProfileRelay { name_color, name_color_sig, .. } =
            serde_json::from_value::<HavenMessage>(serde_json::to_value(&old).unwrap()).expect("a 0.14.0 relay parses")
        else {
            panic!("not a relay")
        };
        assert_eq!((name_color, name_color_sig), (None, None));
        let old: old014::Envelope = serde_json::from_value(serde_json::to_value(&envelope).unwrap()).unwrap();
        let MessageEnvelope::ProfileUpdate { name_color, name_color_sig, .. } =
            serde_json::from_value::<MessageEnvelope>(serde_json::to_value(&old).unwrap()).expect("a 0.14.0 server profile parses")
        else {
            panic!("not a server profile")
        };
        assert_eq!((name_color, name_color_sig), (None, None));
    }

    /// Decision (1) holds for a receiver that hears the owner only through a relayer:
    /// the relayer forwards the later version exactly as signed, so both clear.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn name_color_a_later_version_clears_a_relay_only_receiver() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let (a, b, c) = (ColorFixture::new(0x8a), ColorFixture::new(0x8a), ColorFixture::new(0x8a));
        let red = "1:ff2200";
        for f in [&a, &b, &c] {
            assert!(f.announce_as(1_000, "s", Some(red), Some(&f.sig_for(1_000, "s", red))));
        }
        // A hears the later version directly; B only through A; C only through B.
        assert!(a.announce_as(2_000, "t", Some("2:anim"), Some(&a.sig_for(2_000, "t", "2:anim"))));
        assert_eq!(a.stored(), "");
        // The frame `handle_profile_request_for` sends, as the next replica takes it.
        let forward = |from: &ColorFixture, to: &ColorFixture| {
            let Some(crate::node::types::HavenMessage::ProfileRelay { updated_at, name_color, name_color_sig, .. }) =
                super::profile_relay_frame(&from.master_id, from.row())
            else {
                panic!("no relay frame")
            };
            assert_eq!(name_color.as_deref(), Some("2:anim"), "the later version rides on as signed");
            to.relayed(updated_at, "t", name_color.as_deref(), name_color_sig)
        };
        b.take_relay(forward(&a, &b)).await;
        assert_eq!((b.row().updated_at, b.stored().as_str()), (2_000, ""), "the relay-only receiver kept the stale colour");
        c.take_relay(forward(&b, &c)).await;
        assert_eq!((c.row().updated_at, c.stored().as_str()), (2_000, ""), "and so does the next hop");
        crate::node::resolver::clear_all();
    }

    /// A colour signature stored for another profile (a 0.14.0 build's upsert moves the
    /// row's stamp and profile signature but never touches the colour columns) counts
    /// as none: the owner's colour for the profile the row now holds lands whatever its
    /// signature sorts, and the stale one is never relayed.
    #[test]
    fn name_color_a_signature_left_from_another_profile_never_wins_the_tie() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let red = "1:ff2200";
        let mut below = 0;
        for i in 0..16u32 {
            let f = ColorFixture::new(0x8b);
            assert!(f.announce_as(1_000, "s", Some(red), Some(&f.sig_for(1_000, "s", red))));
            let stale = f.row().name_color_sig.unwrap();
            let blue = format!("1:{:06x}", 0x3366ff ^ i);
            below += usize::from(f.sig_for(2_000, "t", &blue) < stale);
            // 0.14.0's upsert of the owner's stamp-2_000 profile, colour columns untouched.
            let ms = crate::storage::MessageStore::open(&f.db, &f.pass).unwrap();
            ms.conn_for_test()
                .execute(
                    "UPDATE user_profiles SET updated_at = 2000, status = 't', profile_sig = ?2 WHERE peer_id = ?1",
                    rusqlite::params![f.master_id, f.psig(2_000, "t")],
                )
                .unwrap();
            let p = f.row();
            let relayed = super::relayable_name_color(
                &f.master_id, p.updated_at, p.profile_sig.as_deref().unwrap(), p.name_color_signed, p.name_color_sig,
                p.profile_pk.as_deref().unwrap(),
            );
            assert_eq!(relayed, (None, None), "a signature for another profile is never relayed");
            // Back on 0.14.1, the owner's own announce of that profile with its colour.
            assert!(f.announce_as(2_000, "t", Some(&blue), Some(&f.sig_for(2_000, "t", &blue))));
            assert_eq!(f.stored(), blue, "a signature left from another profile refused the owner's colour");
        }
        assert!(below > 0, "no case where the stale signature sorted higher");
        crate::node::resolver::clear_all();
    }

    /// A colour belongs to exactly one profile: at one stamp with two owner-signed
    /// profiles, the other profile's colour never lands on the kept one, directly or
    /// through a relayer's copy of the very profile we hold.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn name_color_belongs_to_one_profile_of_its_stamp() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = ColorFixture::new(0x8c);
        let at = 5_000;
        let (keep, lose) = if f.psig(at, "a") >= f.psig(at, "b") { ("a", "b") } else { ("b", "a") };
        let keep_c = "1:ff2200";
        // A colour for the losing profile whose signature sorts above the kept one's.
        let lose_c = (0u32..256)
            .map(|i| format!("1:{:06x}", 0x22cc55 ^ i))
            .find(|c| f.sig_for(at, lose, c) > f.sig_for(at, keep, keep_c))
            .unwrap();
        assert!(f.announce_as(at, lose, Some(&lose_c), Some(&f.sig_for(at, lose, &lose_c))));
        assert!(f.announce_as(at, keep, Some(keep_c), Some(&f.sig_for(at, keep, keep_c))));
        assert_eq!((f.row().status, f.stored()), (keep.to_string(), keep_c.to_string()));
        // The kept profile carrying the other profile's (genuinely signed) colour.
        f.take_relay(f.relayed(at, keep, Some(&lose_c), Some(f.sig_for(at, lose, &lose_c)))).await;
        assert_eq!(f.stored(), keep_c, "relayed: the other profile's colour pinned onto the kept one");
        assert!(f.announce_as(at, keep, Some(&lose_c), Some(&f.sig_for(at, lose, &lose_c))));
        assert_eq!(f.stored(), keep_c, "direct: the other profile's colour pinned onto the kept one");
        crate::node::resolver::clear_all();
    }

    /// The frame ID is plaintext on the `HavenMessage` fallback AND keys a
    /// network pull, so exactly three shapes reach the DB and everything
    /// else is treated as absent (= preserve what we stored).
    #[test]
    fn frame_ids_are_one_of_three_shapes() {
        let hash = "a".repeat(64);
        assert!(valid_avatar_frame_id(&hash));
        assert!(valid_avatar_frame_id("b:0"));
        assert!(valid_avatar_frame_id("b:359"));

        assert!(!valid_avatar_frame_id(""), "empty is CLEARED, not a reference");
        assert!(!valid_avatar_frame_id("b:360"), "hue is 0-359");
        assert!(!valid_avatar_frame_id("b:-1"));
        assert!(!valid_avatar_frame_id("b:0012"));
        assert!(!valid_avatar_frame_id("b:"));
        assert!(!valid_avatar_frame_id("b:teal"));
        assert!(!valid_avatar_frame_id(&"a".repeat(63)));
        assert!(!valid_avatar_frame_id(&"g".repeat(64)), "not hex");
        assert!(!valid_avatar_frame_id("../../etc/passwd"));
    }

    #[test]
    fn incoming_frames_preserve_on_anything_unrecognised() {
        let hash = "b".repeat(64);
        // Old client (absent) preserves; explicit empty clears; a good ID sets.
        assert_eq!(sanitize_incoming_frame(None), None);
        assert_eq!(sanitize_incoming_frame(Some("")), Some(""));
        assert_eq!(sanitize_incoming_frame(Some(hash.as_str())), Some(hash.as_str()));
        // Garbage must PRESERVE, never clear — a malformed field from a
        // future client must not wipe a frame the user picked.
        assert_eq!(sanitize_incoming_frame(Some("nonsense")), None);
        assert_eq!(sanitize_incoming_frame(Some("b:999")), None);
    }

    /// Lifting a block rejoins the DM room the friend row holds, and reads that row
    /// off the event loop's thread (a fresh store open is a schema parse under a lock).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn an_unblock_rejoins_the_dm_room_reading_the_row_off_the_loop() {
        use crate::node::ws_client::WsCommand;
        use crate::storage::messages::OPENS_ON_THIS_THREAD;
        let _g = crate::node::resolver::test_lock();
        let (me, friend) = (
            NativeKeypair::from_secret_bytes(&[66; 32]).peer_id(),
            NativeKeypair::from_secret_bytes(&[67; 32]).peer_id(),
        );
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("unblock_rejoin.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        crate::storage::MessageStore::open(&db, &pass).unwrap().save_friend(&friend, "accepted", "outgoing", 1).unwrap();
        let mut queued = std::collections::HashMap::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let before = OPENS_ON_THIS_THREAD.with(|n| n.get());
        super::handle_block_changed(&tx, &mut queued, &me, &friend, false, &db, &pass).await;
        assert_eq!(OPENS_ON_THIS_THREAD.with(|n| n.get()), before, "the unblock opened the store on the event loop");
        let joined = matches!(rx.try_recv(), Ok(WsCommand::JoinRoom { room_code }) if room_code == crate::node::types::dm_room_code(&me, &friend));
        assert!(joined, "an unblock did not rejoin the DM room the friend row holds");
    }

    /// A block leaves the DM room and drops what waits for the blocked identity in
    /// the resend queue at once, not only when its device next shows up.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_block_leaves_the_dm_room_and_empties_the_resend_queue() {
        use crate::node::ws_client::WsCommand;
        let _g = crate::node::resolver::test_lock();
        let (me, blocked, kept) = (
            NativeKeypair::from_secret_bytes(&[61; 32]).peer_id(),
            NativeKeypair::from_secret_bytes(&[62; 32]).peer_id(),
            NativeKeypair::from_secret_bytes(&[63; 32]).peer_id(),
        );
        let mut queued: std::collections::HashMap<String, Vec<String>> =
            [(blocked.clone(), vec!["dm".to_string()]), (kept.clone(), vec!["dm".to_string()])].into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        crate::node::blocklist::block(&blocked);
        super::handle_block_changed(&tx, &mut queued, &me, &blocked, true, "", "").await;
        crate::node::blocklist::unblock(&blocked);
        assert!(!queued.contains_key(&blocked), "the blocked identity's queue survived the block");
        assert!(queued.contains_key(&kept), "another friend's queue went with it");
        let left = matches!(rx.try_recv(), Ok(WsCommand::LeaveRoom { room_code }) if room_code == crate::node::types::dm_room_code(&me, &blocked));
        assert!(left, "a block left no DM room");
    }

    /// A target's card sealed back to us counts only for the request of ours it names.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_friend_card_counts_only_for_the_request_it_answers() {
        use base64::Engine as _;
        let _g = crate::node::resolver::test_lock();
        let (me, target) = (NativeKeypair::from_secret_bytes(&[64; 32]), NativeKeypair::from_secret_bytes(&[65; 32]));
        // The two ends of one process: the target seals, we open.
        crate::node::dm_room::register(&me);
        crate::node::dm_room::register(&target);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("cards.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        store.save_friend(&target.peer_id(), "pending", "outgoing", 100).unwrap();
        let payload = crate::node::crypto_handler::card_signing_payload(&target.peer_id(), 7, "Target", "");
        let pk = base64::engine::general_purpose::STANDARD.encode(target.public_key_protobuf());
        let (Some(sig), Some(pk)) = crate::node::crypto_handler::sign_message(&target, &pk, &payload) else { panic!("signs") };
        let card = crate::node::types::SignedCard {
            master: target.peer_id(), display_name: "Target".into(), avatar_hash: String::new(), updated_at: 7, sig, pk, stream_overlay: None,
        };
        let seal = |at: i64| crate::node::profile_card::seal_for(&card, None, &me.peer_id(), at).unwrap();
        let name = || store.load_profile(&target.peer_id()).ok().flatten().map(|p| p.display_name);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        super::take_friend_card(&tx, &me.peer_id(), 50, &seal(50), i64::MAX, &db, &pass).await;
        assert_eq!(name(), None, "a card answering another request of ours");
        super::take_friend_card(&tx, &me.peer_id(), 100, &seal(100), i64::MAX, &db, &pass).await;
        assert_eq!(name().as_deref(), Some("Target"));
    }

    fn avatar_png(green: u8) -> Vec<u8> {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(128, 128, image::Rgba([200, green, 40, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    fn thumb_store(name: &str) -> (crate::test_tmp::TestDir, String, String, crate::storage::MessageStore) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join(name).to_str().unwrap().to_string();
        let pass = "ce".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        (tmp, db, pass, store)
    }

    /// Decision D: a card's thumbnail lands only on our own pending row of the request
    /// it answers, and never in the signed avatar column.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_card_thumb_lands_only_on_the_pending_row_it_answers() {
        use base64::Engine as _;
        let _g = crate::node::resolver::test_lock();
        let (me, target) = (NativeKeypair::from_secret_bytes(&[66; 32]), NativeKeypair::from_secret_bytes(&[67; 32]));
        crate::node::dm_room::register(&me);
        crate::node::dm_room::register(&target);
        let (_tmp, db, pass, store) = thumb_store("thumbs.db");
        let face = avatar_png(90);
        let hash = super::profile_blob_hash(Some(&face));
        let payload = crate::node::crypto_handler::card_signing_payload(&target.peer_id(), 7, "Target", &hash);
        let pk = base64::engine::general_purpose::STANDARD.encode(target.public_key_protobuf());
        let (Some(sig), Some(pk)) = crate::node::crypto_handler::sign_message(&target, &pk, &payload) else { panic!("signs") };
        let card = crate::node::types::SignedCard {
            master: target.peer_id(), display_name: "Target".into(), avatar_hash: hash, updated_at: 7, sig, pk, stream_overlay: None,
        };
        let thumb = crate::node::image_convert::encode_card_thumb(&face).unwrap();
        let seal = |at: i64| crate::node::profile_card::seal_for(&card, Some(&thumb), &me.peer_id(), at).unwrap();
        let t = target.peer_id();
        let shown = || store.load_avatar_for_display(&t).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);

        super::take_friend_card(&tx, &me.peer_id(), 100, &seal(100), i64::MAX, &db, &pass).await;
        assert_eq!(shown(), None, "no row of ours");
        store.save_friend(&t, "pending", "outgoing", 100).unwrap();
        super::take_friend_card(&tx, &me.peer_id(), 50, &seal(50), i64::MAX, &db, &pass).await;
        assert_eq!(shown(), None, "a card answering another request of ours");

        // The store's own gate, for every row the card's request did not make.
        let some = Some(thumb.as_slice());
        let keep = |dir: &str, at: i64| crate::node::profile_card::keep_thumb(&store, &t, dir, at, some);
        assert!(!keep("incoming", 100), "another direction");
        assert!(!keep("outgoing", 99), "another stamp");
        for (status, dir) in [("accepted", ""), ("declined", ""), ("accepted", "outgoing")] {
            store.save_friend(&t, status, dir, 100).unwrap();
            assert!(!keep(dir, 100), "the {status} row");
        }
        store.remove_friend(&t).unwrap();
        assert!(!keep("outgoing", 100), "no row");
        assert_eq!(shown(), None);

        store.save_friend(&t, "pending", "outgoing", 100).unwrap();
        while rx.try_recv().is_ok() {}
        super::take_friend_card(&tx, &me.peer_id(), 100, &seal(100), i64::MAX, &db, &pass).await;
        let kept = shown().expect("our pending request shows the target's thumb");
        assert!(crate::node::image_convert::webp_header_dimensions(&kept).is_some(), "a WebP we encoded");
        assert_eq!(store.load_avatar(&t).unwrap(), None, "the signed avatar column holds no thumb");
        assert!(matches!(rx.try_recv(), Ok(crate::node::NetworkEvent::ProfileUpdated { .. })), "the row is told to repaint");
        super::take_friend_card(&tx, &me.peer_id(), 100, &seal(100), i64::MAX, &db, &pass).await;
        assert!(rx.try_recv().is_err(), "a replayed card repaints nothing");
    }

    /// Decision D: the thumb stands in after an accept until the full profile holds the
    /// avatar or signs that there is none, and a declined row keeps no picture.
    #[test]
    fn a_card_thumb_stands_in_only_until_the_full_profile_decides() {
        fn full(store: &crate::storage::MessageStore, peer: &str, at: i64, avatar: Option<&[u8]>, signed: &str) -> bool {
            let proof = crate::storage::ProfileProof { sig: "s", pk: "p", avatar_hash: signed, banner_hash: "", assets_hash: "" };
            store.save_profile(peer, "Name", "", "", at, avatar, None, "", None, None, Some(proof), None, None, None, None).unwrap()
        }
        let (_tmp, _db, _pass, store) = thumb_store("standin.db");
        let thumb = crate::node::image_convert::encode_card_thumb(&avatar_png(10)).unwrap();
        let face = avatar_png(220);
        let hash = super::profile_blob_hash(Some(&face));
        let pending_with_thumb = |peer: &str| {
            store.save_friend(peer, "pending", "incoming", 100).unwrap();
            assert!(crate::node::profile_card::keep_thumb(&store, peer, "incoming", 100, Some(&thumb)));
        };

        pending_with_thumb("friend");
        store.save_friend("friend", "accepted", "", 100).unwrap();
        assert_eq!(store.load_avatar_for_display("friend").unwrap().as_deref(), Some(thumb.as_slice()), "after the accept");
        assert!(full(&store, "friend", 1, None, &hash));
        assert_eq!(store.load_avatar_for_display("friend").unwrap().as_deref(), Some(thumb.as_slice()), "until the bytes are pulled");
        assert!(full(&store, "friend", 2, Some(&face), &hash));
        assert_eq!(store.load_avatar_for_display("friend").unwrap(), Some(face.clone()), "the full avatar replaces it");
        assert!(full(&store, "friend", 3, Some(&[]), ""));
        assert_eq!(store.load_avatar_for_display("friend").unwrap(), None, "and a cleared avatar shows no old thumb");

        pending_with_thumb("faceless");
        assert!(full(&store, "faceless", 1, None, ""));
        assert_eq!(store.load_avatar_for_display("faceless").unwrap(), None, "a profile that signs no avatar");

        pending_with_thumb("declined");
        store.save_friend("declined", "declined", "", 100).unwrap();
        assert_eq!(store.load_avatar_for_display("declined").unwrap(), None, "a declined row");
        store.save_friend("declined", "pending", "incoming", 200).unwrap();
        assert_eq!(store.load_avatar_for_display("declined").unwrap(), None, "and a re-add brings none back");

        pending_with_thumb("recarded");
        assert!(store.save_profile_card("recarded", "Still faced", 8, &hash, None).unwrap());
        assert_eq!(store.load_avatar_for_display("recarded").unwrap().as_deref(), Some(thumb.as_slice()), "a card with an avatar");
        assert!(store.save_profile_card("recarded", "Still faced", 8, &hash, Some(&face)).unwrap());
        assert_eq!(store.load_avatar_for_display("recarded").unwrap(), Some(face.clone()), "its pulled avatar wins");
        assert!(store.save_profile_card("recarded", "Faceless now", 9, "", None).unwrap());
        assert_eq!(store.load_avatar_for_display("recarded").unwrap(), None, "a newer card that signs no avatar");
    }

    // md-review
    /// A block the person makes here outranks a lifting our other device stamped with a
    /// clock a minute ahead: the next friend list must not undo it, and what this device
    /// shares must name the block as the newest word on that person.
    #[test]
    fn md_review_a_fresh_block_survives_a_siblings_lifting_from_a_clock_ahead() {
        use super::super::types::BlockEntry;
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_review_block.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let x = "md-review-blocked-master";
        let me = "md-review-local-master";
        let now = crate::node::frame_auth::now_ms();
        // Our other device, its clock 60 s ahead, lifted a block of x; its frame is sealed
        // by that clock, so the ceiling sits past it.
        let lifted = BlockEntry { peer_id: x.to_string(), blocked: false, at: now + 60_000 };
        let ceiling = crate::node::frame_auth::stamp_ceiling(now + 60_000);
        super::take_sibling_blocks(std::slice::from_ref(&lifted), ceiling, me, &db, &pass);
        // The person blocks x here a moment later (the FFI's own write).
        store.block_peer(x).unwrap();
        // The same device shares its friend list again (any reconnect).
        super::take_sibling_blocks(std::slice::from_ref(&lifted), ceiling, me, &db, &pass);
        assert!(
            store.blocked_rows().unwrap().iter().any(|(p, _)| p == x),
            "the block the person just made was undone by an older lifting from a clock ahead",
        );
        let newest = super::block_entries(&store).into_iter().find(|e| e.peer_id == x);
        assert!(newest.is_some_and(|e| e.blocked), "this device shares the old lifting as newer than its own block");
    }

    // md-sibling
    /// A master-signed profile of `kp` stamped `updated_at`, as a co-member relays it.
    fn md_relayed(kp: &NativeKeypair, updated_at: i64, name: &str) -> super::RelayedProfile {
        let fields = crate::node::crypto_handler::ProfileFields { display_name: name, ..Default::default() };
        let (profile_sig, profile_pk) = crate::node::crypto_handler::sign_profile(kp, &kp.peer_id(), updated_at, &fields);
        super::RelayedProfile {
            source_peer_id: kp.peer_id(),
            display_name: name.to_string(),
            status: String::new(),
            about_me: String::new(),
            updated_at,
            avatar_b64: String::new(),
            twitch_username: String::new(),
            avatar_hash: String::new(),
            banner_hash: String::new(),
            showcase_board: String::new(),
            showcase_assets_hash: String::new(),
            avatar_frame: String::new(),
            avatar_anim: String::new(),
            banner_anim: String::new(),
            name_color: None,
            background: None,
            name_color_sig: None,
            profile_sig,
            profile_pk,
        }
    }

    /// A relayed profile is held to its frame like any other ingest, and a copy of our
    /// own profile never comes by relay: the master key that signs it may sit on a
    /// removed device or an old backup (G1).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn md_a_relayed_profile_past_its_frame_or_of_our_own_master_is_refused() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_relay.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let (subject, me) = (NativeKeypair::from_secret_bytes(&[0x61; 32]), NativeKeypair::from_secret_bytes(&[0x62; 32]));
        let name = |id: &str| {
            crate::storage::MessageStore::open(&db, &pass).unwrap().load_profile(id).ok().flatten().map(|p| p.display_name)
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let mut states = std::collections::HashMap::new();
        let now = crate::node::frame_auth::now_ms();
        let ceiling = crate::node::frame_auth::stamp_ceiling(now);

        super::handle_profile_relay(&tx, &mut states, md_relayed(&subject, ceiling + 1, "Ahead"), &me.peer_id(), ceiling, &db, &pass).await;
        assert_eq!(name(&subject.peer_id()), None, "a relayed profile stamped past its frame was stored");
        super::handle_profile_relay(&tx, &mut states, md_relayed(&subject, ceiling, "At the edge"), &me.peer_id(), ceiling, &db, &pass).await;
        assert_eq!(name(&subject.peer_id()).as_deref(), Some("At the edge"), "a relayed profile within its frame");

        super::handle_profile_relay(&tx, &mut states, md_relayed(&me, now, "Planted"), &me.peer_id(), ceiling, &db, &pass).await;
        assert_eq!(name(&me.peer_id()), None, "a relayed copy of our own profile was stored");
        crate::node::resolver::clear_all();
    }

    /// A pushed profile and a signed card are held to their frame's ceiling too.
    #[test]
    fn md_a_profile_or_card_past_its_frame_is_refused() {
        use base64::Engine as _;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_ceiling.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let owner = NativeKeypair::from_secret_bytes(&[0x63; 32]);
        let id = owner.peer_id();
        let ceiling = crate::node::frame_auth::stamp_ceiling(crate::node::frame_auth::now_ms());
        let push = |updated_at: i64| {
            let fields = crate::node::crypto_handler::ProfileFields { display_name: "Anon", ..Default::default() };
            let (sig, pk) = crate::node::crypto_handler::sign_profile(&owner, &id, updated_at, &fields);
            let (sig, pk) = (sig.unwrap(), pk.unwrap());
            let proof = crate::storage::ProfileProof { sig: &sig, pk: &pk, avatar_hash: "", banner_hash: "", assets_hash: "" };
            save_incoming_profile(
                &id, "Anon", "", "", updated_at, None, None, "", None, None, Some(proof),
                None, None, None, None, None, (None, None), None, None, ceiling, &db, &pass,
            )
            .1
        };
        assert!(!push(ceiling + 1), "a profile stamped past its frame was stored");
        assert!(push(ceiling), "a profile at its frame's ceiling");

        let card = |updated_at: i64| {
            let payload = crate::node::crypto_handler::card_signing_payload(&id, updated_at, "Card", "");
            let pk = base64::engine::general_purpose::STANDARD.encode(owner.public_key_protobuf());
            let (Some(sig), Some(pk)) = crate::node::crypto_handler::sign_message(&owner, &pk, &payload) else { panic!("signs") };
            crate::node::types::SignedCard { master: id.clone(), display_name: "Card".into(), avatar_hash: String::new(), updated_at, sig, pk, stream_overlay: None }
        };
        let ahead = card(ceiling + 2);
        assert!(crate::node::profile_card::card_holds(&ahead), "precondition: the card is genuinely signed");
        assert!(!crate::node::profile_card::store_card(&ahead, None, ceiling + 1, &db, &pass), "a card stamped past its frame was stored");
        assert!(!crate::node::profile_card::keep_card(&ahead, &id, ceiling + 1, &db, &pass), "a card stamped past its frame was kept");
        assert!(crate::node::profile_card::keep_card(&card(ceiling + 1), &id, ceiling + 1, &db, &pass), "a card within its frame");
        crate::node::resolver::clear_all();
    }

    /// A profile or card already stored with a planted stamp yields to the next genuine
    /// one, so a stamp at the end of time cannot freeze a person's profile here.
    #[test]
    fn md_a_planted_profile_stamp_yields_to_the_next_genuine_profile() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_void.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let now = crate::node::frame_auth::now_ms();
        let save = |peer: &str, name: &str, at: i64| {
            store.save_profile(peer, name, "", "", at, None, None, "", None, None, None, None, None, None, None).unwrap()
        };
        assert!(save("planted", "Planted", i64::MAX));
        assert!(save("planted", "Genuine", now), "a genuine profile did not replace a planted stamp");
        assert!(save("honest", "Ahead", crate::node::frame_auth::stored_stamp_limit(now) - 60_000));
        assert!(!save("honest", "Older", now), "an older profile replaced a stamp an ingest could have let in");

        assert!(store.save_profile_card("carded", "Planted", i64::MAX, "", None).unwrap());
        assert!(store.save_profile_card("carded", "Genuine", now, "", None).unwrap(), "a genuine card did not replace a planted stamp");
        let signed = |at: i64, name: &str| crate::storage::messages::StoredCard {
            master: "carded".into(), display_name: name.into(), updated_at: at, avatar_hash: String::new(), sig: String::new(), pk: String::new(),
        };
        assert!(store.save_signed_card(&signed(i64::MAX, "Planted")).unwrap());
        assert!(store.save_signed_card(&signed(now, "Genuine")).unwrap(), "a planted signed card held its place");
    }
    /// Every production call of a profile or card ingest hands it its frame's ceiling.
    #[test]
    fn md_every_profile_ingest_is_held_to_its_frame() {
        let src = |f: &str| {
            let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
                .unwrap()
                .replace("\r\n", "\n");
            match text.find("#[cfg(test)]\nmod tests") {
                Some(end) => text[..end].to_string(),
                None => text,
            }
        };
        let ingests = [
            "store_card(", "keep_card(", "save_incoming_profile(", "handle_profile_relay(",
            "take_friend_card(", "handle_envelope_profile_update(",
        ];
        let mut calls = 0;
        for file in ["src/node/swarm.rs", "src/node/social.rs", "src/node/conference.rs", "src/node/profile_card.rs"] {
            let text = src(file);
            for name in ingests {
                for (at, _) in text.match_indices(name) {
                    let before = &text[..at];
                    if before.ends_with("fn ") || before.ends_with('_') || before.ends_with("save_signed_") {
                        continue;
                    }
                    let mut depth = 0usize;
                    let args: String = text[at + name.len() - 1..]
                        .chars()
                        .take_while(|c| {
                            match c {
                                '(' => depth += 1,
                                ')' => depth -= 1,
                                _ => {}
                            }
                            depth > 0
                        })
                        .collect();
                    calls += 1;
                    assert!(
                        args.contains("ceiling") && !args.contains("i64::MAX"),
                        "{file}: a call of {name} is not held to its frame: {args}",
                    );
                }
            }
        }
        assert!(calls >= 12, "the scan found only {calls} ingest calls");
        // A ceiling named once and passed on must still come from the frame (or our clock).
        for file in ["src/node/swarm.rs", "src/node/social.rs", "src/node/conference.rs"] {
            for line in src(file).lines().filter(|l| l.trim_start().starts_with("let ceiling =")) {
                assert!(line.contains("stamp_ceiling("), "{file}: a ceiling not taken from a stamp: {line}");
            }
        }
    }
    /// The mirror of the review's block case: an unblock made here outranks a block our
    /// other device stamped with a clock a minute ahead.
    #[test]
    fn md_a_fresh_unblock_survives_a_siblings_block_from_a_clock_ahead() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_unblock.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let (x, me) = ("md-unblock-blocked-master", "md-unblock-local-master");
        let now = crate::node::frame_auth::now_ms();
        let blocked = super::super::types::BlockEntry { peer_id: x.to_string(), blocked: true, at: now + 60_000 };
        let ceiling = crate::node::frame_auth::stamp_ceiling(now + 60_000);
        super::take_sibling_blocks(std::slice::from_ref(&blocked), ceiling, me, &db, &pass);
        assert!(store.blocked_rows().unwrap().iter().any(|(p, _)| p == x), "precondition: the sibling's block landed");
        store.unblock_peer(x).unwrap();
        super::take_sibling_blocks(std::slice::from_ref(&blocked), ceiling, me, &db, &pass);
        assert!(!store.blocked_rows().unwrap().iter().any(|(p, _)| p == x), "the unblock just made was undone by an older block");
        let newest = super::block_entries(&store).into_iter().find(|e| e.peer_id == x);
        assert!(newest.is_some_and(|e| !e.blocked), "this device shares the old block as newer than its own lifting");
    }

    /// A relayed genuine profile replaces a row stamped at the end of time.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn md_a_relayed_profile_replaces_a_planted_stamp() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_relay_void.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let subject = NativeKeypair::from_secret_bytes(&[0x64; 32]);
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        store.save_profile(&subject.peer_id(), "Planted", "", "", i64::MAX, None, None, "", None, None, None, None, None, None, None).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let mut states = std::collections::HashMap::new();
        let now = crate::node::frame_auth::now_ms();
        super::handle_profile_relay(
            &tx, &mut states, md_relayed(&subject, now, "Genuine"), "md-relay-local-master",
            crate::node::frame_auth::stamp_ceiling(now), &db, &pass,
        )
        .await;
        let name = store.load_profile(&subject.peer_id()).unwrap().map(|p| p.display_name);
        assert_eq!(name.as_deref(), Some("Genuine"), "a relayed genuine profile never replaced a planted stamp");
        crate::node::resolver::clear_all();
    }

    /// A signed credential field lands over a row stamped at the end of time.
    #[test]
    fn md_support_creds_land_over_a_planted_stamp() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let f = CredsFixture::new(0x73);
        crate::storage::MessageStore::open(&f.db, &f.pass)
            .unwrap()
            .save_profile(&f.master_id, "Anon", "", "", i64::MAX, None, None, "", None, None, None, None, None, None, Some(""))
            .unwrap();
        let now = crate::node::frame_auth::now_ms();
        let sig = f.creds_sig(now, &f.field);
        assert!(f.announce(now, Some(&f.field), Some(&sig)), "a genuine announce replaces a planted stamp");
        assert_eq!(f.stored_creds(), f.field, "the signed field was kept off a planted row");
        crate::node::resolver::clear_all();
    }

    // g13-h: two devices of one identity stamp from one stored stamp (own edits ratchet
    // past it), so they can write different values at one stamp.

    #[test]
    fn sibling_profiles_at_one_stamp_converge() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let at = crate::node::frame_auth::now_ms();
        fn sig(s: &str) -> crate::storage::ProfileProof<'_> {
            crate::storage::ProfileProof { sig: s, pk: "pk", avatar_hash: "", banner_hash: "", assets_hash: "" }
        }
        let replica = |name: &str, order: [(&str, &str); 2]| {
            let db = tmp.path().join(name).to_str().unwrap().to_string();
            crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            for (display, s) in order {
                store.save_profile("m", display, "", "", at, None, None, "", None, None, Some(sig(s)), None, None, None, None).unwrap();
                let card = crate::storage::messages::StoredCard {
                    master: "m".into(), display_name: display.into(), updated_at: at, avatar_hash: String::new(), sig: s.into(), pk: "pk".into(),
                };
                store.save_signed_card(&card).unwrap();
            }
            let profile = store.load_profile("m").unwrap().unwrap().display_name;
            let card = store.load_signed_card("m").unwrap().display_name;
            let resaved = store.save_profile("m", "Phone", "", "", at, None, None, "", None, None, Some(sig("bbbb")), None, None, None, None).unwrap();
            (profile, card, resaved)
        };
        let (desk, phone) = (("Desk", "aaaa"), ("Phone", "bbbb"));
        let forward = replica("forward.db", [desk, phone]);
        let reverse = replica("reverse.db", [phone, desk]);
        assert_eq!(forward, reverse, "arrival order picked the profile");
        assert_eq!(forward, ("Phone".to_string(), "Phone".to_string(), true), "the higher signature stays and its own full copy still lands");
    }

    /// Cards of two devices at one stamp, in either order: the higher signature is the
    /// card row every replica keeps.
    #[test]
    fn sibling_cards_at_one_stamp_converge() {
        use base64::Engine as _;
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let owner = NativeKeypair::from_secret_bytes(&[0x73; 32]);
        let card = |name: &str| {
            let master = owner.peer_id();
            let payload = crate::node::crypto_handler::card_signing_payload(&master, 7, name, "");
            let pk = base64::engine::general_purpose::STANDARD.encode(owner.public_key_protobuf());
            let (Some(sig), Some(pk)) = crate::node::crypto_handler::sign_message(&owner, &pk, &payload) else { panic!("signing never fails") };
            crate::node::types::SignedCard { master, display_name: name.into(), avatar_hash: String::new(), updated_at: 7, sig, pk, stream_overlay: None }
        };
        let (desk, phone) = (card("Desk"), card("Phone"));
        let mut held = Vec::new();
        for (file, order) in [("fwd.db", [&desk, &phone]), ("rev.db", [&phone, &desk])] {
            let db = tmp.path().join(file).to_str().unwrap().to_string();
            crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
            for c in order {
                crate::node::profile_card::store_card(c, None, i64::MAX, &db, &pass);
            }
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            held.push(store.load_profile(&owner.peer_id()).unwrap().unwrap().display_name);
        }
        assert_eq!(held[0], held[1], "arrival order picked the card");
    }

    /// The same pair of profiles, handed on by a third person in either order.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn sibling_profiles_relayed_at_one_stamp_converge() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let (subject, me) = (NativeKeypair::from_secret_bytes(&[0x71; 32]), NativeKeypair::from_secret_bytes(&[0x72; 32]));
        let now = crate::node::frame_auth::now_ms();
        let ceiling = crate::node::frame_auth::stamp_ceiling(now);
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let mut held = Vec::new();
        for (file, order) in [("fwd.db", ["Desk", "Phone"]), ("rev.db", ["Phone", "Desk"])] {
            let db = tmp.path().join(file).to_str().unwrap().to_string();
            crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
            let mut states = std::collections::HashMap::new();
            for name in order {
                super::handle_profile_relay(&tx, &mut states, md_relayed(&subject, now, name), &me.peer_id(), ceiling, &db, &pass).await;
            }
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            held.push(store.load_profile(&subject.peer_id()).unwrap().unwrap().display_name);
        }
        crate::node::resolver::clear_all();
        assert_eq!(held[0], held[1], "arrival order picked the relayed profile");
    }

    /// After a tie the winning profile names other blobs: its pull may not wait out the
    /// cooldown the losing copy's pull started, while the same blobs stay deduped.
    #[test]
    fn a_profile_naming_other_blobs_is_pulled_inside_the_cooldown() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let db = tmp.path().join("pull.db").to_str().unwrap().to_string();
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let peers = std::collections::HashMap::new();
        let mut pulls = |avatar_hash: &str| {
            super::maybe_request_full_profile(&tx, &peers, "sender-device", "g13h-pulled-master", "", "", avatar_hash, "", "", "", "g13h-me", &db, &pass);
            std::iter::from_fn(|| rx.try_recv().ok()).count()
        };
        assert_eq!(pulls("hash-of-the-losing-copy"), 1, "control: a stale avatar is pulled");
        assert_eq!(pulls("hash-of-the-losing-copy"), 0, "the same blobs are pulled twice inside the cooldown");
        assert_eq!(pulls("hash-of-the-winning-copy"), 1, "the winner's blobs waited out the loser's cooldown");
    }

    #[test]
    fn sibling_block_and_unblock_at_one_stamp_converge() {
        use super::super::types::BlockEntry;
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let (x, me) = ("g13h-blocked-master", "g13h-local-master");
        let at = crate::node::frame_auth::now_ms();
        let ceiling = crate::node::frame_auth::stamp_ceiling(at);
        let entry = |blocked: bool| BlockEntry { peer_id: x.to_string(), blocked, at };
        let replica = |name: &str, lists: &[Vec<BlockEntry>]| {
            let db = tmp.path().join(name).to_str().unwrap().to_string();
            crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
            for list in lists {
                super::take_sibling_blocks(list, ceiling, me, &db, &pass);
            }
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            store.blocked_rows().unwrap().iter().any(|(p, _)| p == x)
        };
        let block_then_lift = replica("a.db", &[vec![entry(true)], vec![entry(false)]]);
        let lift_then_block = replica("b.db", &[vec![entry(false)], vec![entry(true)]]);
        let one_list = replica("c.db", &[vec![entry(false), entry(true)]]);
        assert_eq!((block_then_lift, lift_then_block, one_list), (true, true, true), "the block must win a tie on every device");
    }

    /// HOL-SEC-192: the pending incoming requests hold a total, strangers only their share
    /// of it, and a requester already shown asks again whatever the share; asking again
    /// past our decline is a new request.
    #[test]
    fn t14f_incoming_requests_hold_a_total_and_a_stranger_share() {
        use super::{incoming_request_room, RequestRoom, MAX_INCOMING_FRIEND_REQUESTS, MAX_STRANGER_FRIEND_REQUESTS};
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let db = tmp.path().join("budget.db").to_str().unwrap().to_string();
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let me = "t14f-me";
        let mut server = crate::crdt::server_state::ServerState::new("t14f-server".into(), "s".into(), me.into());
        let co = |i: usize| format!("t14f-co-{i}");
        for id in std::iter::once(me.to_string()).chain((0..MAX_INCOMING_FRIEND_REQUESTS + 1).map(co)) {
            server.members.insert(id.clone(), crate::crdt::server_state::MemberInfo { peer_id: id, display_name: String::new() });
        }
        let states = std::collections::HashMap::from([("t14f-server".to_string(), server)]);
        let room = |id: &str, at: i64| {
            matches!(incoming_request_room(&store, &states, me, id, "t14f-device", at), RequestRoom::Room { .. } | RequestRoom::Held)
        };
        for i in 0..MAX_STRANGER_FRIEND_REQUESTS {
            assert!(room(&format!("t14f-stranger-{i}"), 1), "a stranger within the share");
            store.save_friend(&format!("t14f-stranger-{i}"), "pending", "incoming", 1).unwrap();
        }
        assert!(!room("t14f-stranger-new", 1), "a stranger past the share");
        assert!(room("t14f-stranger-0", 2), "a stranger already shown asks again");
        let co_share = MAX_INCOMING_FRIEND_REQUESTS - MAX_STRANGER_FRIEND_REQUESTS;
        for i in 0..co_share {
            assert!(room(&co(i), 1), "a co-member past the strangers' share");
            store.save_friend(&co(i), "pending", "incoming", 1).unwrap();
        }
        assert!(!room(&co(co_share), 1), "a co-member past the total");
        store.save_friend("t14f-declined", "declined", "incoming", 100).unwrap();
        assert!(room("t14f-declined", 100), "a replay of the request we declined is answered again");
        assert!(!room("t14f-declined", 101), "a new request past our decline needs room");
        store.save_friend("t14f-ours", "pending", "outgoing", 5).unwrap();
        assert!(room("t14f-ours", 6), "a request crossing ours");
    }

    const T7FRQ_ME: &str = "t7frq-me";

    fn t7frq_stranger(i: usize) -> String {
        format!("t7frq-stranger-{i}")
    }

    fn t7frq_co(i: usize) -> String {
        format!("t7frq-co-{i}")
    }

    /// A store holding `strangers` pending requests from strangers and `co` from members
    /// of a server we share (it places every `t7frq_co` up to the total), and its dir.
    fn t7frq_requests(
        strangers: usize,
        co: usize,
    ) -> (crate::storage::MessageStore, std::collections::HashMap<String, crate::crdt::server_state::ServerState>, crate::test_tmp::TestDir) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let db = tmp.path().join("waiting.db").to_str().unwrap().to_string();
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let mut server = crate::crdt::server_state::ServerState::new("t7frq-server".into(), "s".into(), T7FRQ_ME.into());
        for id in std::iter::once(T7FRQ_ME.to_string()).chain((0..=super::MAX_INCOMING_FRIEND_REQUESTS).map(t7frq_co)) {
            server.members.insert(id.clone(), crate::crdt::server_state::MemberInfo { peer_id: id, display_name: String::new() });
        }
        for i in 0..strangers {
            store.save_friend(&t7frq_stranger(i), "pending", "incoming", 1).unwrap();
        }
        for i in 0..co {
            store.save_friend(&t7frq_co(i), "pending", "incoming", 1).unwrap();
        }
        (store, std::collections::HashMap::from([("t7frq-server".to_string(), server)]), tmp)
    }

    /// The refusal a request from `master` meets, which must be one.
    fn t7frq_refused(store: &crate::storage::MessageStore, states: &std::collections::HashMap<String, crate::crdt::server_state::ServerState>, master: &str) -> super::RoomRefusal {
        match super::incoming_request_room(store, states, T7FRQ_ME, master, &format!("{master}-dev"), 1) {
            super::RequestRoom::Full(refusal) => refusal,
            other => panic!("{master} was not refused: {other:?}"),
        }
    }

    /// The pending incoming requests `store` holds.
    fn t7frq_incoming(store: &crate::storage::MessageStore) -> Vec<String> {
        let pending = store.load_friends(Some("pending")).unwrap();
        pending.into_iter().filter(|(_, _, direction, _, _)| direction == "incoming").map(|(peer, ..)| peer).collect()
    }

    /// tmp7 item 9: a request a full share refuses is counted, never kept, and the count
    /// goes once its share has room again or a fresh session hands the mailbox back.
    #[test]
    fn t7frq_a_request_refused_for_room_is_counted_until_the_share_shrinks() {
        use super::{
            forget_waiting_for_room, note_admitted_by_room, note_refused_for_room, waiting_for_room_in, MAX_STRANGER_FRIEND_REQUESTS,
        };
        let _g = crate::node::resolver::test_lock();
        let _w = super::waiting_test_lock();
        forget_waiting_for_room();
        let (store, states, _dir) = t7frq_requests(MAX_STRANGER_FRIEND_REQUESTS, 0);
        let now = crate::node::types::now_ms();
        let seen = |store: &crate::storage::MessageStore| {
            super::waiting_for_room_seen(super::waiting_generation(), &t7frq_incoming(store), now)
        };
        assert_eq!(waiting_for_room_in(&store), Ok(0), "nothing refused yet");
        let refusal = t7frq_refused(&store, &states, "t7frq-new");
        let held = refusal.strangers.clone().expect("only the strangers' share refused");
        assert_eq!(held.len(), MAX_STRANGER_FRIEND_REQUESTS, "the strangers' share is full");
        assert!(!held.iter().any(|id| id.starts_with("t7frq-new")), "the refused requester is never kept");
        assert!(note_refused_for_room(&refusal, now), "the first refusal tells the list");
        assert!(!note_refused_for_room(&refusal, now), "a second one does not");
        assert_eq!(waiting_for_room_in(&store), Ok(2));
        assert!(store.get_friend_row("t7frq-new").unwrap().is_none(), "a refused request keeps no row");
        store.save_friend(&t7frq_stranger(0), "declined", "", 1).unwrap();
        assert_eq!(waiting_for_room_in(&store), Ok(0), "a decline makes room, so nothing waits for it");
        store.save_friend(&t7frq_stranger(0), "pending", "incoming", 1).unwrap();
        assert!(note_refused_for_room(&t7frq_refused(&store, &states, "t7frq-new"), now), "a refusal past the drain tells the list again");
        assert!(forget_waiting_for_room(), "a fresh session forgets the count and says so");
        assert!(!forget_waiting_for_room(), "nothing left to forget");
        assert_eq!(waiting_for_room_in(&store), Ok(0));

        note_refused_for_room(&refusal, now);
        note_admitted_by_room(false);
        assert_eq!(seen(&store), 1, "a co-member's request says nothing of the strangers' share");
        note_admitted_by_room(true);
        assert_eq!(seen(&store), 0, "a stranger's request landing shows their share had room");
        let (full, full_states, _full_dir) = t7frq_requests(MAX_STRANGER_FRIEND_REQUESTS, MAX_STRANGER_FRIEND_REQUESTS);
        note_refused_for_room(&refusal, now);
        let by_total = t7frq_refused(&full, &full_states, "t7frq-new");
        assert_eq!(by_total.strangers, None, "the total refuses before the strangers' share");
        note_refused_for_room(&by_total, now);
        assert_eq!(seen(&full), 2, "the strangers' share and then the total each refused one");
        note_admitted_by_room(false);
        assert_eq!(seen(&full), 1, "any request landing shows the total had room, not the strangers' share");
        for _ in 0..20_000 {
            note_refused_for_room(&refusal, now);
        }
        assert_eq!(seen(&store), super::MAX_WAITING_COUNT, "the count stops at its cap");
        forget_waiting_for_room();
    }

    /// tmp7 item 9: a request landing shows its share had room, even when the share is
    /// as full again as at the refusal by the time anyone reads the count.
    #[test]
    fn t7frq_a_request_landing_shows_its_share_had_room() {
        use super::{forget_waiting_for_room, judge_incoming_request, waiting_for_room_in, RequestRoom, MAX_STRANGER_FRIEND_REQUESTS};
        let _g = crate::node::resolver::test_lock();
        let _w = super::waiting_test_lock();
        forget_waiting_for_room();
        let now = crate::node::types::now_ms();
        let (store, states, _dir) = t7frq_requests(MAX_STRANGER_FRIEND_REQUESTS, MAX_STRANGER_FRIEND_REQUESTS);
        let judge = |master: &str| judge_incoming_request(&store, &states, T7FRQ_ME, master, &format!("{master}-dev"), 1, now);
        let (room, tell) = judge("t7frq-new");
        assert!(matches!(room, RequestRoom::Full(super::RoomRefusal { strangers: None, .. })), "the total refuses: {room:?}");
        assert!(tell, "the list hears requests now wait");
        assert!(!judge("t7frq-new").1, "and only once");
        assert_eq!(waiting_for_room_in(&store), Ok(2));
        // A decline makes room and a co-member's request takes it before the count is read.
        store.save_friend(&t7frq_co(0), "declined", "", 1).unwrap();
        let late = t7frq_co(super::MAX_INCOMING_FRIEND_REQUESTS);
        assert_eq!(judge(&late), (RequestRoom::Room { stranger: false }, false), "the room the decline made");
        store.save_friend(&late, "pending", "incoming", 1).unwrap();
        assert_eq!(t7frq_incoming(&store).len(), super::MAX_INCOMING_FRIEND_REQUESTS, "precondition: as full as at the refusals");
        assert_eq!(waiting_for_room_in(&store), Ok(0), "the landing showed the total had room");
        assert_eq!(judge(&t7frq_co(1)).0, RequestRoom::Held, "a requester we hold a row for");
        assert_eq!(waiting_for_room_in(&store), Ok(0));
        forget_waiting_for_room();
    }

    /// tmp7 item 9: the strangers' share stays full while a co-member's request is
    /// answered, so what it refused still waits; answering a stranger's makes room.
    #[test]
    fn t7frq_answering_a_co_member_leaves_the_strangers_refused_waiting() {
        use super::{forget_waiting_for_room, note_refused_for_room, waiting_for_room_in, MAX_STRANGER_FRIEND_REQUESTS};
        let _g = crate::node::resolver::test_lock();
        let _w = super::waiting_test_lock();
        forget_waiting_for_room();
        let now = crate::node::types::now_ms();
        let (store, states, _dir) = t7frq_requests(MAX_STRANGER_FRIEND_REQUESTS, 8);
        assert!(note_refused_for_room(&t7frq_refused(&store, &states, "t7frq-new"), now));
        store.save_friend(&t7frq_co(0), "declined", "", 1).unwrap();
        assert_eq!(waiting_for_room_in(&store), Ok(1), "a co-member's decline leaves the strangers' share full");
        assert!(!note_refused_for_room(&t7frq_refused(&store, &states, "t7frq-new"), now), "the share still refuses");
        assert_eq!(waiting_for_room_in(&store), Ok(2));
        store.save_friend(&t7frq_stranger(5), "declined", "", 1).unwrap();
        assert_eq!(waiting_for_room_in(&store), Ok(0), "a stranger's decline makes room in their share");

        // The total keeps the count comparison: any decline makes room in it.
        let (full, full_states, _full_dir) = t7frq_requests(MAX_STRANGER_FRIEND_REQUESTS, MAX_STRANGER_FRIEND_REQUESTS);
        let refusal = t7frq_refused(&full, &full_states, &t7frq_co(super::MAX_INCOMING_FRIEND_REQUESTS));
        assert_eq!(refusal.strangers, None, "the total refused");
        assert!(note_refused_for_room(&refusal, now));
        full.save_friend(&t7frq_co(3), "declined", "", 1).unwrap();
        assert_eq!(waiting_for_room_in(&full), Ok(0), "a co-member's decline makes room in the total");
        forget_waiting_for_room();
    }

    /// tmp7 item 9: a read of the store judges only the refusals made before it: one
    /// that lands between the read and the judgement keeps its count.
    #[test]
    fn t7frq_a_refusal_during_a_read_outlives_the_read() {
        use super::{
            forget_waiting_for_room, note_admitted_by_room, note_refused_for_room, waiting_for_room_in, waiting_for_room_seen,
            waiting_generation, MAX_STRANGER_FRIEND_REQUESTS,
        };
        let _g = crate::node::resolver::test_lock();
        let _w = super::waiting_test_lock();
        forget_waiting_for_room();
        let now = crate::node::types::now_ms();
        let (store, states, _dir) = t7frq_requests(MAX_STRANGER_FRIEND_REQUESTS, 0);
        assert!(note_refused_for_room(&t7frq_refused(&store, &states, "t7frq-new"), now));
        store.save_friend(&t7frq_stranger(0), "declined", "", 1).unwrap();
        // The reader notes where the refusals stand and reads the store...
        let generation = waiting_generation();
        let read = t7frq_incoming(&store);
        // ...a stranger lands in the room the decline made, and the next one is refused...
        store.save_friend("t7frq-late", "pending", "incoming", 1).unwrap();
        note_admitted_by_room(true);
        assert!(note_refused_for_room(&t7frq_refused(&store, &states, "t7frq-new"), now));
        // ...before the reader judges what it read, which lacks the newcomer.
        assert_eq!(waiting_for_room_seen(generation, &read, now), 1, "the refusal after the read still waits");
        assert_eq!(waiting_for_room_in(&store), Ok(1), "and a fresh read agrees");
        forget_waiting_for_room();
    }

    /// tmp7 item 9: the count lasts only as long as the relay's mailbox keeps the
    /// refused requests, from the latest refusal.
    #[test]
    fn t7frq_the_count_lasts_as_long_as_the_mailbox_keeps_the_requests() {
        use super::{forget_waiting_for_room, note_refused_for_room, waiting_for_room_seen, waiting_generation, MAILBOX_KEEP_MS};
        let _g = crate::node::resolver::test_lock();
        let _w = super::waiting_test_lock();
        forget_waiting_for_room();
        let (store, states, _dir) = t7frq_requests(super::MAX_STRANGER_FRIEND_REQUESTS, 0);
        let incoming = t7frq_incoming(&store);
        let at = |now: i64| waiting_for_room_seen(waiting_generation(), &incoming, now);
        let refusal = t7frq_refused(&store, &states, "t7frq-new");
        let t0 = 1_800_000_000_000;
        assert!(note_refused_for_room(&refusal, t0));
        assert_eq!(at(t0 + MAILBOX_KEEP_MS - 1), 1, "the mailbox still keeps it");
        let t1 = t0 + MAILBOX_KEEP_MS / 2;
        assert!(!note_refused_for_room(&refusal, t1), "a later refusal refreshes the count");
        assert_eq!(at(t0 + MAILBOX_KEEP_MS), 2, "past the first one's expiry, the later one still holds it");
        assert_eq!(at(t1 + MAILBOX_KEEP_MS - 1), 2);
        assert_eq!(at(t1 + MAILBOX_KEEP_MS), 0, "the mailbox no longer keeps any of them");
        assert!(note_refused_for_room(&refusal, t1 + MAILBOX_KEEP_MS), "a refusal after the expiry tells the list again");
        assert!(!note_refused_for_room(&refusal, t1 + 2 * MAILBOX_KEEP_MS - 1));
        assert!(note_refused_for_room(&refusal, t1 + 3 * MAILBOX_KEEP_MS), "a refusal long after counts from one");
        assert_eq!(at(t1 + 3 * MAILBOX_KEEP_MS), 1);
        forget_waiting_for_room();
    }

    /// HOL-SEC-192: an answer from a friend's other device meets the request we filed
    /// under the device we asked while our resolver was cold, but only through that
    /// device's own consent: a roster merely naming it meets nothing.
    #[test]
    fn t14f_an_answer_from_another_device_meets_a_request_filed_under_the_first() {
        use crate::identity::native_identity::NativeKeypair;
        use crate::identity::roster::{sign_consent, Roster};
        let tmp = crate::test_tmp::tempdir().unwrap();
        let pass = "ab".repeat(32);
        let db = tmp.path().join("answer.db").to_str().unwrap().to_string();
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let kp = |seed: u8| NativeKeypair::from_secret_bytes(&[seed; 32]);
        let (m, d1, d2, stranger) = (kp(0x61), kp(0x62), kp(0x63), kp(0x64));
        store.save_friend(&d1.peer_id(), "pending", "outgoing", 5).unwrap();
        let roster = Roster::legacy_for_test(&m, &[&d1, &d2]);
        assert!(super::answer_meets_our_row(&store, &roster, &d2.peer_id()), "the friend's other device answers");
        // A stranger's roster carrying the consent d1 gave our friend's identity.
        let mut forged = Roster::legacy_for_test(&stranger, &[&d2]);
        forged.add_consent(sign_consent(&d1, &m.peer_id()));
        assert!(!super::answer_meets_our_row(&store, &forged, &d2.peer_id()), "a consent the device never gave this identity");
    }

    /// D7: a replay of the lost device's request never uses up the answer the new
    /// device's request needs; each device is answered once per connection, whatever
    /// `requested_at` it claims (review finding 5).
    #[test]
    fn an_answer_resent_is_kept_per_requesting_device() {
        let mut sent = crate::node::social::AnswerResent::default();
        assert!(sent.take("m", "old", 5));
        assert!(!sent.take("m", "old", 5), "the same replay twice");
        assert!(!sent.take("m", "old", 6), "a stepped request on the same connection");
        assert!(sent.take("m", "new", 5), "the new device's request was used up by the old one's");
        assert!(!sent.take("m", "new", 5), "a request on the same connection again");
        sent.clear();
        assert!(sent.take("m", "old", 5), "a new connection answers again");
    }

    /// x2-wakes F3: a frame counts as answered only when the answer that went out on this
    /// connection carried its stamp or a newer one: a re-add's newer request replayed after
    /// the older one is left for a later connection, never marked unanswered for good.
    #[test]
    fn a_newer_request_on_the_same_connection_is_not_covered_by_the_older_answer() {
        let mut sent = crate::node::social::AnswerResent::default();
        assert!(!sent.covers("m", "d", 100), "nothing went out yet");
        assert!(sent.take("m", "d", 100));
        assert!(sent.covers("m", "d", 100) && sent.covers("m", "d", 99));
        assert!(!sent.take("m", "d", 200));
        assert!(!sent.covers("m", "d", 200), "the answer that went out carried 100");
        assert!(!sent.covers("m", "x", 100), "another device");
    }
}

#[cfg(test)]
mod x2r_review {
    fn store() -> (crate::test_tmp::TestDir, crate::storage::MessageStore) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("x2r.db").to_str().unwrap().to_string();
        let pass = "ef".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        (tmp, store)
    }

    /// One connect of ours: the mailbox replays `seal`; true when it is answered (then marked).
    fn answer(st: &crate::storage::MessageStore, seal: i64) -> bool {
        if super::settled_request_answered(st, "M", "D", seal) {
            return false;
        }
        super::mark_settled_request_answered(st, "M", "D", seal);
        true
    }

    /// A requester that re-deposited on more than 32 connects while pending leaves more
    /// than 32 frames of one device in our mailbox; after the accept, every later connect
    /// of ours replays them all and the oldest is "not answered" again on EVERY connect.
    #[test]
    fn x2r_more_than_32_frames_are_not_answered_again_on_every_connect() {
        let (_tmp, st) = store();
        let seals: Vec<i64> = (0..40).map(|i| 1_800_000_000_000 + i * 60_000).collect();
        // connect 1: the mailbox replays all 40 frames, oldest first
        let first: Vec<bool> = seals.iter().map(|s| answer(&st, *s)).collect();
        assert!(first.iter().all(|b| *b));
        for connect in 2..=4 {
            let again: Vec<i64> = seals
                .iter()
                .copied()
                .filter(|s| answer(&st, *s))
                .collect();
            assert!(again.is_empty(), "connect {connect}: frames answered again (one wake each connect via AnswerResent): {again:?}");
        }
    }

    /// A frame whose seal is 0 is never answered, not even once.
    #[test]
    fn x2r_a_zero_seal_is_answered() {
        let (_tmp, st) = store();
        assert!(answer(&st, 0), "a never-answered frame needs its answer");
        assert!(answer(&st, 0), "and nothing marks it");
        assert!(answer(&st, 1_800_000_000_000));
        assert!(answer(&st, 0), "nor does a device's floor of 0 hold it");
    }
}
