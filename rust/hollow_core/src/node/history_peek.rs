//! T5 PEEK: a device keeping a history window reads a channel's older rows from another
//! member's copy, in memory only (HISTORY_SYNC_PLAN §4 "Scroll-up"). Each peek is one ask
//! at a time per channel, recorded in its own asked-set (never `ChannelAsks::asked`), so
//! a page answering it can never land as a fill, tail, confirm or catch-up, and a page
//! landing as a peek is never stored: it is judged as a synced page would be and handed
//! to Dart as one `ChannelOlderPage` event.
//!
//! Two asks, both shapes a 0.15 fill or catch-up already sends: OLDER (newest first,
//! below a cursor) and NEWER (the ascending keyset page after a cursor, scrolling back
//! down into a stretch Dart let go of).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::crdt::server_state::ServerState;
use crate::node::types::{HavenMessage, LinkPreviewRef, NetworkEvent, SyncMessageItem};

use super::channel_asks::{ChannelAsks, Cursor};
use super::sync_handler::{IncomingPage, PageLanded};

/// Peeks open at once, in all channels.
pub(crate) const PEEKS_IN_ALL: usize = 4;
/// A silent device hands the peek on after this.
pub(crate) const PEEK_SILENCE: Duration = super::channel_asks::CHANNEL_ASK_SILENCE;
/// Devices one command asks at most; with [`PEEK_SILENCE`] the command's deadline.
pub(crate) const PEEK_TRIES: usize = 4;
/// How long an ask's page is awaited.
pub(crate) const PEEK_TTL: Duration = Duration::from_secs(60);
/// A responder drops a repeat of the same ask within 2 s: never the same device sooner.
pub(crate) const PEEK_SAME_DEVICE_GAP: Duration = Duration::from_secs(3);
/// Between two commands of one channel.
pub(crate) const PEEK_MIN_GAP: Duration = Duration::from_secs(1);
/// Commands per minute of one channel, and the burst above that rate.
pub(crate) const PEEK_PER_CHANNEL: (u32, u32) = (20, 5);
/// Commands per minute in all channels, and the burst.
pub(crate) const PEEK_IN_ALL: (u32, u32) = (60, 10);
/// Rows one event carries, by their serialized size.
pub(crate) const PEEK_EVENT_BYTES: usize = 4 * 1024 * 1024;
/// Card thumbs one event keeps (each is decoded and re-encoded on its way to Dart).
pub(crate) const PEEK_THUMBS_PER_EVENT: usize = 24;
/// (emoji, reactor) pairs one peeked row shows; verifying stops there.
pub(crate) const PEEK_REACTIONS_PER_ROW: usize = 64;
/// Holders remembered as short of a stretch, per channel and in all.
const SHORT_PER_CHANNEL: usize = 64;
const SHORT_IN_ALL: usize = 256;
/// Devices remembered as echoing our nonces this session.
const NAMED_MAX: usize = 1_024;
/// Channels the limiter remembers.
const LIMITED_MAX: usize = 1_024;
/// The longest Busy wait told.
const RETRY_MAX_MS: u32 = 60_000;

type Key = (String, String);

/// Which way a peek reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeekDir {
    /// Below the cursor (scrolling up).
    Older,
    /// After the cursor (scrolling back down into a stretch let go of).
    Newer,
}

/// What bounds a peek from below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeekBound {
    None,
    /// This device's clear.
    Cleared,
    /// The server's message retention.
    Retention,
}

/// How a peek command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeekEnd {
    /// More rows lie past `next`.
    More,
    /// The channel's start: nothing older.
    Start,
    /// Nothing older this device may show.
    Bound(PeekBound),
    /// The rows reached what this device keeps.
    Joined,
    /// Nobody online answered.
    Nobody,
    /// Everyone who answered lacks these rows.
    NotKept,
    /// This device may not peek this channel now.
    Unavailable,
    /// Too many peeks: ask again after `retry_ms`.
    Busy { retry_ms: u32 },
}

/// One reaction a peeked row shows, under its reactor's master.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeekReaction {
    pub(crate) emoji: String,
    pub(crate) reactor: String,
    pub(crate) added_at: i64,
}

/// A peeked row's file card. Never its id, content hash or a path: without them nothing
/// can ask for, fetch or share the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeekFile {
    /// The file id certifies this card (author, post, size, hash, name, type).
    Named { name: String, ext: String, mime: String, size: u64, is_image: bool, width: Option<u32>, height: Option<u32> },
    /// A file whose card nothing certifies.
    Stub,
}

/// One peeked row, shown read-only.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PeekRow {
    /// The signer's master.
    pub(crate) sender_id: String,
    pub(crate) text: String,
    pub(crate) timestamp: i64,
    pub(crate) message_id: String,
    pub(crate) order_us: Option<i64>,
    pub(crate) edited_at: Option<i64>,
    pub(crate) reply_to: Option<String>,
    pub(crate) album_id: Option<String>,
    pub(crate) reactions: Vec<PeekReaction>,
    pub(crate) file: Option<PeekFile>,
    pub(crate) link_preview: Option<LinkPreviewRef>,
}

/// The answer to one peek command.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PeekPage {
    pub(crate) server_id: String,
    pub(crate) channel_id: String,
    pub(crate) request: u32,
    pub(crate) dir: PeekDir,
    /// Oldest first.
    pub(crate) rows: Vec<PeekRow>,
    /// Where the next peek of this direction continues from.
    pub(crate) next: Option<Cursor>,
    pub(crate) end: PeekEnd,
}

/// A peek command from Dart.
pub(crate) struct Command {
    pub(crate) sid: String,
    pub(crate) cid: String,
    pub(crate) request: u32,
    pub(crate) dir: PeekDir,
    pub(crate) from: Option<Cursor>,
}

/// What the swarm needs to pick whom to ask.
pub(crate) struct Room<'a> {
    pub(crate) ws_room_peers: &'a HashMap<String, HashSet<String>>,
    pub(crate) local_master: &'a str,
    pub(crate) own_device: &'a str,
}

/// What the swarm does with a step.
pub(crate) enum Out {
    Ask { device: String, msg: Box<HavenMessage> },
    Emit(Box<NetworkEvent>),
}

/// One open peek.
#[derive(Clone, Debug)]
pub(crate) struct Peek {
    pub(crate) sid: String,
    pub(crate) cid: String,
    pub(crate) request: u32,
    pub(crate) dir: PeekDir,
    /// Older: rows strictly below it; Newer: strictly after it.
    pub(crate) cursor: Cursor,
    pub(crate) lower: i64,
    pub(crate) bound: PeekBound,
    /// The Older ask's `since` ([`PeekFloor::since`]): never the clear's floor.
    pub(crate) since: i64,
    /// The oldest row held at or above the window mark when the command came.
    pub(crate) x: Cursor,
    /// The device asked now, and the nonce its page must name (`None` once answered).
    pub(crate) device: Option<String>,
    nonce: Option<u64>,
    sent_at: Instant,
    started_at: Instant,
    tried: Vec<String>,
    pub(crate) limit: u16,
    /// A device answered short, or was skipped as short.
    short_seen: bool,
    /// Hand on at the next sweep.
    due: bool,
}

impl Peek {
    fn key(&self) -> Key {
        (self.sid.clone(), self.cid.clone())
    }
}

/// A token bucket: `per_min` a minute, at most `burst` saved up.
#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn full(burst: u32, now: Instant) -> Self {
        Self { tokens: f64::from(burst), at: now }
    }

    fn refill(&mut self, (per_min, burst): (u32, u32), now: Instant) {
        let gained = now.saturating_duration_since(self.at).as_secs_f64() * f64::from(per_min) / 60.0;
        self.tokens = (self.tokens + gained).min(f64::from(burst));
        self.at = now;
    }

    /// Milliseconds until a token is free; 0 = now.
    fn wait_ms(&self, (per_min, _): (u32, u32)) -> u32 {
        if self.tokens >= 1.0 {
            return 0;
        }
        let ms = (1.0 - self.tokens) * 60_000.0 / f64::from(per_min.max(1));
        (ms.ceil() as u32).max(1)
    }
}

/// Every peek's state, in RAM only.
#[derive(Default)]
pub(crate) struct Peeks {
    by_key: HashMap<Key, Peek>,
    /// Per channel, devices that vouch only from a point (their held_from).
    short: HashMap<Key, HashMap<String, i64>>,
    /// Per channel, devices that served a short page saying more: asked last.
    demoted: HashMap<Key, Vec<String>>,
    /// Devices that echoed a nonce of ours this session.
    named: HashSet<String>,
    /// When each device was last asked for a channel, and which cursor.
    recent: HashMap<(String, String, String), (PeekDir, Cursor, Instant)>,
    last_cmd: HashMap<Key, (Instant, Bucket)>,
    all: Option<Bucket>,
}

impl Peeks {
    /// The peek a page from `from` answers: its nonce, server, channel and device, within
    /// [`PEEK_TTL`]. One page per ask: the nonce is spent.
    pub(crate) fn take(&mut self, sid: &str, cid: &str, from: &str, nonce: u64, now: Instant) -> Option<Peek> {
        let peek = self.by_key.get_mut(&(sid.to_string(), cid.to_string()))?;
        if peek.nonce != Some(nonce) || peek.device.as_deref() != Some(from) || now.saturating_duration_since(peek.sent_at) >= PEEK_TTL {
            return None;
        }
        peek.nonce = None;
        Some(peek.clone())
    }

    /// Whether a peek of this channel waits on `device`, which never echoed a nonce: a
    /// 0.14 app's nonce-less answer to it could pass for a fill's or catch-up's page.
    pub(crate) fn open_unnamed_to(&self, sid: &str, cid: &str, device: &str, now: Instant) -> bool {
        !self.named.contains(device)
            && self.by_key.get(&(sid.to_string(), cid.to_string())).is_some_and(|p| {
                p.nonce.is_some() && p.device.as_deref() == Some(device) && now.saturating_duration_since(p.sent_at) < PEEK_TTL
            })
    }

    /// `device` echoed a nonce of ours.
    pub(crate) fn note_named(&mut self, device: &str) {
        if self.named.len() >= NAMED_MAX && !self.named.contains(device) {
            self.named.clear();
        }
        self.named.insert(device.to_string());
    }

    /// The pane closed: forget the channel's peek and what it learned.
    pub(crate) fn close(&mut self, sid: &str, cid: &str) {
        let key = (sid.to_string(), cid.to_string());
        self.by_key.remove(&key);
        self.short.remove(&key);
        self.demoted.remove(&key);
    }

    /// The history window changed: every peek and what it learned goes.
    pub(crate) fn clear_all(&mut self) {
        self.by_key.clear();
        self.short.clear();
        self.demoted.clear();
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self, sid: &str, cid: &str) -> bool {
        self.by_key.contains_key(&(sid.to_string(), cid.to_string()))
    }

    #[cfg(test)]
    pub(crate) fn named_len(&self) -> usize {
        self.named.len()
    }

    #[cfg(test)]
    pub(crate) fn short_len(&self) -> usize {
        self.short.values().map(HashMap::len).sum()
    }

    fn note_short(&mut self, key: &Key, device: &str, held_from: i64) {
        let total: usize = self.short.values().map(HashMap::len).sum();
        if total >= SHORT_IN_ALL {
            self.short.clear();
        }
        let map = self.short.entry(key.clone()).or_default();
        if map.len() >= SHORT_PER_CHANNEL && !map.contains_key(device) {
            map.clear();
        }
        map.insert(device.to_string(), held_from);
    }

    fn demote(&mut self, key: &Key, device: &str) {
        let total: usize = self.demoted.values().map(Vec::len).sum();
        if total >= SHORT_IN_ALL {
            self.demoted.clear();
        }
        let list = self.demoted.entry(key.clone()).or_default();
        if list.len() >= SHORT_PER_CHANNEL {
            list.clear();
        }
        list.retain(|d| d != device);
        list.push(device.to_string());
    }

    /// `Err(retry_ms)` when a command of `key` must wait: the channel's gap and bucket,
    /// then all channels' bucket. A command allowed spends from both.
    fn admit(&mut self, key: &Key, now: Instant) -> Result<(), u32> {
        if self.last_cmd.len() >= LIMITED_MAX && !self.last_cmd.contains_key(key) {
            self.last_cmd.retain(|_, (at, _)| now.saturating_duration_since(*at) < Duration::from_secs(60));
            if self.last_cmd.len() >= LIMITED_MAX {
                return Err(RETRY_MAX_MS);
            }
        }
        let (gap_wait, mut bucket) = match self.last_cmd.get(key) {
            Some((at, bucket)) => (PEEK_MIN_GAP.saturating_sub(now.saturating_duration_since(*at)), *bucket),
            None => (Duration::ZERO, Bucket::full(PEEK_PER_CHANNEL.1, now)),
        };
        bucket.refill(PEEK_PER_CHANNEL, now);
        let mut all = self.all.unwrap_or_else(|| Bucket::full(PEEK_IN_ALL.1, now));
        all.refill(PEEK_IN_ALL, now);
        let gap_ms = u32::try_from(gap_wait.as_millis()).unwrap_or(u32::MAX);
        let wait = gap_ms.max(bucket.wait_ms(PEEK_PER_CHANNEL)).max(all.wait_ms(PEEK_IN_ALL));
        if wait > 0 {
            return Err(wait.min(RETRY_MAX_MS));
        }
        bucket.tokens -= 1.0;
        all.tokens -= 1.0;
        self.last_cmd.insert(key.clone(), (now, bucket));
        self.all = Some(all);
        Ok(())
    }
}

fn page(peek: &Peek, rows: Vec<PeekRow>, next: Option<Cursor>, end: PeekEnd) -> NetworkEvent {
    NetworkEvent::ChannelOlderPage(Box::new(PeekPage {
        server_id: peek.sid.clone(),
        channel_id: peek.cid.clone(),
        request: peek.request,
        dir: peek.dir,
        rows,
        next,
        end,
    }))
}

fn verdict(cmd: &Command, end: PeekEnd) -> Out {
    Out::Emit(Box::new(NetworkEvent::ChannelOlderPage(Box::new(PeekPage {
        server_id: cmd.sid.clone(),
        channel_id: cmd.cid.clone(),
        request: cmd.request,
        dir: cmd.dir,
        rows: Vec::new(),
        next: None,
        end,
    }))))
}

/// The Older ask: newest first, strictly below `below`, down to `since` (the retention
/// arm, else the channel's start), as an All device's fill asks it.
pub(crate) fn older_request(sid: &str, cid: &str, below: &Cursor, since: i64, nonce: u64) -> HavenMessage {
    HavenMessage::ChannelSyncRequest {
        server_id: sid.to_string(),
        channel_id: cid.to_string(),
        since_timestamp: since,
        sender_timestamps: HashMap::new(),
        gap: None,
        partial_ok: true,
        until: Some(below.0),
        newest_first: true,
        limit: Some(super::history_fill::TAIL_LIMIT),
        from_row: None,
        until_mid: Some(below.1.clone()),
        after_mid: None,
        ask: Some(nonce),
        gap_after: None,
        changes: None,
        changes_after: None,
    }
}

/// The Newer ask: the ascending keyset page strictly after `after`, as an All device's
/// next page asks it. Never `channel_next_page_request`: its `from_row` would be the
/// oldest row we hold and serve nothing inside the stretch.
pub(crate) fn newer_request(sid: &str, cid: &str, after: &Cursor, nonce: u64) -> HavenMessage {
    HavenMessage::ChannelSyncRequest {
        server_id: sid.to_string(),
        channel_id: cid.to_string(),
        since_timestamp: after.0,
        sender_timestamps: HashMap::new(),
        gap: None,
        partial_ok: true,
        until: None,
        newest_first: false,
        limit: None,
        from_row: None,
        until_mid: None,
        after_mid: Some(after.1.clone()),
        ask: Some(nonce),
        gap_after: None,
        changes: None,
        changes_after: None,
    }
}

fn request_for(peek: &Peek, nonce: u64) -> HavenMessage {
    match peek.dir {
        PeekDir::Older => older_request(&peek.sid, &peek.cid, &peek.cursor, peek.since, nonce),
        PeekDir::Newer => newer_request(&peek.sid, &peek.cid, &peek.cursor, nonce),
    }
}

/// Devices that may be asked for `peek`, in order: our own siblings first (another
/// person learns nothing then), then other members as fills order them, those that
/// served a short page last. The second value: some device was passed over as short.
fn candidates(asks: &ChannelAsks, state: &ServerState, room: &Room, peek: &Peek, now: Instant) -> (Vec<String>, bool) {
    let key = peek.key();
    let mut siblings: Vec<String> = room
        .ws_room_peers
        .values()
        .flatten()
        .filter(|d| {
            d.as_str() != room.own_device
                && super::resolver::same_identity(d, room.local_master)
                && !super::resolver::is_bare_master(d)
                && super::crypto_handler::sync_partner(Some(state), d, Some(&peek.cid))
        })
        .cloned()
        .collect();
    siblings.sort();
    siblings.dedup();
    let holders = super::channel_asks::holders(room.ws_room_peers, state, room.local_master, &peek.cid);
    let mut order = siblings;
    order.extend(asks.holder_order(&peek.sid, &peek.cid, &holders));
    let demoted = asks.peeks.demoted.get(&key);
    if let Some(demoted) = demoted {
        let (last, first): (Vec<String>, Vec<String>) = order.into_iter().partition(|d| demoted.contains(d));
        order = first;
        order.extend(last);
    }
    let short = asks.peeks.short.get(&key);
    let mut skipped_short = false;
    let picked = order
        .into_iter()
        .filter(|d| {
            if short.and_then(|s| s.get(d)).is_some_and(|h| *h > peek.cursor.0) {
                skipped_short = true;
                return false;
            }
            let recent = asks
                .peeks
                .recent
                .get(&(peek.sid.clone(), peek.cid.clone(), d.clone()))
                .is_some_and(|(dir, cursor, at)| *dir == peek.dir && *cursor == peek.cursor && now.saturating_duration_since(*at) < PEEK_SAME_DEVICE_GAP);
            !asks.is_legacy(d)
                && !peek.tried.contains(d)
                && !recent
                && (asks.peeks.named.contains(d) || !asks.has_open_ask(&peek.sid, &peek.cid, d, now))
        })
        .collect();
    (picked, skipped_short)
}

/// Ask the next device for the peek of `key`, or end it with its one verdict.
fn ask_next(asks: &mut ChannelAsks, state: &ServerState, room: &Room, key: &Key, now: Instant) -> Option<Out> {
    let peek = asks.peeks.by_key.get(key)?.clone();
    let deadline = peek.started_at + PEEK_SILENCE * PEEK_TRIES as u32;
    let (picked, skipped_short) = candidates(asks, state, room, &peek, now);
    let next = picked.into_iter().next().filter(|_| peek.tried.len() < PEEK_TRIES && now < deadline);
    let Some(device) = next else {
        let peek = asks.peeks.by_key.remove(key)?;
        let end = if peek.short_seen || skipped_short { PeekEnd::NotKept } else { PeekEnd::Nobody };
        return Some(Out::Emit(Box::new(page(&peek, Vec::new(), None, end))));
    };
    let nonce = asks.next_nonce();
    if asks.peeks.recent.len() >= 256 {
        asks.peeks.recent.retain(|_, (_, _, at)| now.saturating_duration_since(*at) < PEEK_SAME_DEVICE_GAP);
    }
    asks.peeks.recent.insert((peek.sid.clone(), peek.cid.clone(), device.clone()), (peek.dir, peek.cursor.clone(), now));
    let peek = asks.peeks.by_key.get_mut(key)?;
    peek.device = Some(device.clone());
    peek.nonce = Some(nonce);
    peek.sent_at = now;
    peek.tried.push(device.clone());
    peek.short_seen |= skipped_short;
    peek.due = false;
    Some(Out::Ask { device, msg: Box::new(request_for(peek, nonce)) })
}

/// Start a peek command: one ask out, or its one verdict (nothing sent).
#[allow(clippy::too_many_arguments)]
pub(crate) fn start(
    asks: &mut ChannelAsks,
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    room: &Room,
    hidden_here: bool,
    guest_room: bool,
    cmd: Command,
    now: Instant,
) -> Out {
    let now_ms = super::types::now_ms();
    let Some(state) = state.filter(|s| {
        !super::conference::is_conference_sid(&cmd.sid) && !guest_room && !hidden_here && super::sync_handler::fill_visible(s, &cmd.sid, room.local_master, &cmd.cid)
    }) else {
        return verdict(&cmd, PeekEnd::Unavailable);
    };
    let Some(floor) = store.peek_floor(&cmd.sid, &cmd.cid, now_ms) else {
        return verdict(&cmd, PeekEnd::Unavailable);
    };
    let mark = store.window_mark(&cmd.sid, &cmd.cid).unwrap_or(i64::MAX);
    // From the mark, not the oldest row: a late copy held below it must not hide the
    // rows between it and the mark (`judge` drops the copy as held).
    let x = store.channel_oldest_row(&cmd.sid, &cmd.cid, mark).unwrap_or((mark, String::new()));
    let (cursor, limit) = match cmd.dir {
        PeekDir::Older => {
            // The node owns the cursor: never above what we hold, wherever Dart put it.
            let c = cmd.from.clone().map_or(x.clone(), |f| f.min(x.clone()));
            if c.0 < floor.lower || (c.0 == floor.lower && c.1.is_empty()) {
                let end = if floor.bound == PeekBound::None { PeekEnd::Start } else { PeekEnd::Bound(floor.bound) };
                return verdict(&cmd, end);
            }
            (c, super::history_fill::TAIL_LIMIT)
        }
        PeekDir::Newer => {
            let Some(n) = cmd.from.clone() else { return verdict(&cmd, PeekEnd::Unavailable) };
            if n >= x {
                return verdict(&cmd, PeekEnd::Joined);
            }
            if n.0 < floor.lower {
                return verdict(&cmd, PeekEnd::Unavailable);
            }
            (n, u16::try_from(super::sync_handler::CHANNEL_PAGE_ROWS).unwrap_or(u16::MAX))
        }
    };
    let key = (cmd.sid.clone(), cmd.cid.clone());
    let others = asks.peeks.by_key.keys().filter(|k| **k != key).count();
    if others >= PEEKS_IN_ALL {
        return verdict(&cmd, PeekEnd::Busy { retry_ms: 1_000 });
    }
    if let Err(retry_ms) = asks.peeks.admit(&key, now) {
        return verdict(&cmd, PeekEnd::Busy { retry_ms });
    }
    // A re-send of the same ask keeps its hand-on chain, so it never restarts the clock.
    let (tried, started_at, short_seen) = match asks.peeks.by_key.remove(&key) {
        Some(old) if old.dir == cmd.dir && old.cursor == cursor => (old.tried, old.started_at, old.short_seen),
        _ => (Vec::new(), now, false),
    };
    asks.peeks.by_key.insert(
        key.clone(),
        Peek {
            sid: cmd.sid.clone(),
            cid: cmd.cid.clone(),
            request: cmd.request,
            dir: cmd.dir,
            cursor,
            lower: floor.lower,
            bound: floor.bound,
            since: floor.since,
            x,
            device: None,
            nonce: None,
            sent_at: now,
            started_at,
            tried,
            limit,
            short_seen,
            due: false,
        },
    );
    ask_next(asks, state, room, &key, now).unwrap_or_else(|| verdict(&cmd, PeekEnd::Nobody))
}

/// Move silent, gone or old-app peeks on and end those past their deadline, each with
/// exactly one event.
pub(crate) fn sweep<'s>(asks: &mut ChannelAsks, state_of: &dyn Fn(&str) -> Option<&'s ServerState>, room: &Room, now: Instant) -> Vec<Out> {
    let keys: Vec<Key> = asks.peeks.by_key.keys().cloned().collect();
    let mut out = Vec::new();
    for key in keys {
        let Some(peek) = asks.peeks.by_key.get(&key).cloned() else { continue };
        let Some(state) = state_of(&peek.sid).filter(|s| super::sync_handler::fill_visible(s, &peek.sid, room.local_master, &peek.cid)) else {
            asks.peeks.by_key.remove(&key);
            out.push(Out::Emit(Box::new(page(&peek, Vec::new(), None, PeekEnd::Unavailable))));
            continue;
        };
        let deadline = peek.started_at + PEEK_SILENCE * PEEK_TRIES as u32;
        let stalled = peek.device.as_deref().is_some_and(|d| {
            peek.nonce.is_some()
                && (now.saturating_duration_since(peek.sent_at) >= PEEK_SILENCE || !super::channel_asks::reachable(room.ws_room_peers, d) || asks.is_legacy(d))
        });
        if peek.due || stalled || now >= deadline {
            out.extend(ask_next(asks, state, room, &key, now));
        }
    }
    out
}

/// What the page's own rows say before our gates drop any: where the next peek goes,
/// and whether the responder filled the page.
fn served_end(dir: PeekDir, items: &[SyncMessageItem], limit: u16) -> (Option<Cursor>, bool) {
    let next = match dir {
        PeekDir::Older => super::sync_handler::desc_page_next(items),
        PeekDir::Newer => super::sync_handler::asc_page_end(items, true),
    };
    let bytes: usize = items.iter().map(|m| super::sync_handler::json_len(m) + 1).sum();
    (next, items.len() >= usize::from(limit) || bytes >= super::sync_handler::SYNC_PAGE_WIRE_BYTES / 2)
}

/// Whether every item lies inside what the peek asked, in its direction's shape.
fn fits(peek: &Peek, page: &IncomingPage) -> bool {
    let keyed = |m: &SyncMessageItem| crate::storage::messages::is_row_message_id(m.mid.as_deref()).then(|| (m.ts, m.mid.clone().unwrap_or_default()));
    let n = page.messages.len();
    match peek.dir {
        PeekDir::Older => {
            page.newest_first
                && n <= usize::from(peek.limit)
                && page.messages.iter().all(|m| keyed(m).is_some_and(|k| k < peek.cursor && k.0 > peek.since))
        }
        PeekDir::Newer => {
            !page.newest_first
                && n <= super::sync_handler::CHANNEL_PAGE_ROWS
                && page.messages.iter().all(|m| keyed(m).is_some_and(|k| k > peek.cursor))
        }
    }
}

/// Land a page answering `peek`: judged as a synced page would be, written nowhere.
/// Returns the peek's one event, or nothing when the peek hands on.
pub(crate) fn land(
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    asks: &mut ChannelAsks,
    peek: Peek,
    mut page: IncomingPage,
) -> PageLanded {
    let key = peek.key();
    let device = peek.device.clone().unwrap_or_default();
    let hand_on = |asks: &mut ChannelAsks| {
        if let Some(p) = asks.peeks.by_key.get_mut(&key) {
            p.due = true;
        }
        PageLanded::default()
    };
    if !fits(&peek, &page) || page.messages.len() > super::sync_handler::PAGE_ITEMS_MAX {
        hollow_log!("[HOLLOW-SECURITY] Dropped a peek page of {} from {device}: it reaches outside what we asked", peek.cid);
        return hand_on(asks);
    }
    let held_from = page.held_from;
    if peek.dir == PeekDir::Newer
        && let Some(h) = held_from.filter(|h| *h > peek.cursor.0)
    {
        // It vouches only from above the cursor: its rows are not contiguous with ours.
        asks.peeks.note_short(&key, &device, h);
        if let Some(p) = asks.peeks.by_key.get_mut(&key) {
            p.short_seen = true;
        }
        return hand_on(asks);
    }
    // The page's change budget runs before any gate (HOL-SEC-255). A cut ends the page
    // at the last row kept whole, so the next peek continues from there.
    let cap = super::sync_handler::cap_page_changes(&mut page.messages, peek.dir == PeekDir::Older);
    let served = page.messages.len();
    let (next, full) = served_end(peek.dir, &page.messages, peek.limit);
    let full = full || cap.cut;
    let has_more = page.has_more == Some(true) || cap.cut;
    if served == 0 && (has_more || (peek.dir == PeekDir::Older && held_from.is_some())) {
        if let Some(h) = held_from {
            asks.peeks.note_short(&key, &device, h);
            if let Some(p) = asks.peeks.by_key.get_mut(&key) {
                p.short_seen = true;
            }
        }
        return hand_on(asks);
    }
    let now_ms = super::types::now_ms();
    let mark = store.window_mark(&peek.sid, &peek.cid).unwrap_or(i64::MAX);
    let x = store.channel_oldest_row(&peek.sid, &peek.cid, mark).unwrap_or_else(|| peek.x.clone());
    // The ask named no floor, so rows below a clear come back: the peek ends at the clear
    // once the page reaches it (`judge` drops those rows).
    let reached_clear = peek.dir == PeekDir::Older
        && peek.bound == PeekBound::Cleared
        && (page.messages.iter().any(|m| m.ts < peek.lower) || next.as_ref().is_some_and(|n| n.0 < peek.lower));
    let reached_x = peek.dir == PeekDir::Newer
        && page.messages.iter().any(|m| m.mid.as_ref().is_some_and(|mid| (m.ts, mid.clone()) >= x));
    let mut rows = judge(store, state, &peek, &mut page.messages, &x, now_ms);
    let (cut, kept_end) = cut_to_budget(peek.dir, &mut rows);
    keep_thumbs(peek.dir, &mut rows);
    let rows: Vec<PeekRow> = rows.into_iter().map(|(row, _)| row).collect();
    let (next, end) = if cut {
        (kept_end, PeekEnd::More)
    } else {
        match peek.dir {
            PeekDir::Older => {
                if reached_clear {
                    (None, PeekEnd::Bound(PeekBound::Cleared))
                } else if let Some(h) = held_from {
                    asks.peeks.note_short(&key, &device, h);
                    (next, PeekEnd::More)
                } else if has_more {
                    if !full {
                        asks.peeks.demote(&key, &device);
                    }
                    (next, PeekEnd::More)
                } else if peek.bound == PeekBound::None {
                    (None, PeekEnd::Start)
                } else {
                    (None, PeekEnd::Bound(peek.bound))
                }
            }
            PeekDir::Newer => {
                if reached_x || !has_more {
                    (None, PeekEnd::Joined)
                } else {
                    if !full {
                        asks.peeks.demote(&key, &device);
                    }
                    (next, PeekEnd::More)
                }
            }
        }
    };
    asks.peeks.by_key.remove(&key);
    PageLanded { events: vec![page_event(&peek, rows, next, end)], ..PageLanded::default() }
}

fn page_event(peek: &Peek, rows: Vec<PeekRow>, next: Option<Cursor>, end: PeekEnd) -> NetworkEvent {
    page(peek, rows, next, end)
}

/// Every gate a synced item passes, read only, in order (`land` has already capped the
/// page's changes, HOL-SEC-255): the author, device and post gates, then per item its id, its
/// signature, deletion, what this device cleared or its server no longer keeps, rows we
/// hold, change stamps, the card's bounds, the file's own id and each reaction.
/// Returns rows oldest first with their sizes.
fn judge(
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    peek: &Peek,
    items: &mut Vec<SyncMessageItem>,
    x: &Cursor,
    now_ms: i64,
) -> Vec<(PeekRow, usize)> {
    use crate::storage::messages::StampLimit;
    super::crypto_handler::backfill_filter(state, &peek.cid, items);
    let limit = StampLimit::stored(now_ms);
    let mut pk_cache = super::crypto_handler::PkCache::new();
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for item in items.iter() {
        if !crate::storage::messages::is_row_message_id(item.mid.as_deref()) {
            continue;
        }
        let mid = item.mid.clone().unwrap_or_default();
        // A page naming one id twice shows it once (the first copy).
        if !seen.insert(mid.clone()) {
            continue;
        }
        if super::sync_handler::verify_sync_item_sig(item, &peek.sid, &peek.cid, &mut pk_cache) != super::crypto_handler::BackfillSig::Valid {
            hollow_log!("[HOLLOW-SECURITY] Dropped a peeked row {mid} in {}: its signature does not verify", peek.cid);
            continue;
        }
        if item.hidden_at.is_some() {
            continue;
        }
        if store.peek_refuses(&peek.sid, &peek.cid, item.ts, &mid, now_ms) {
            continue;
        }
        if (item.ts, mid.clone()) >= *x || store.channel_message_exists(&mid) {
            continue;
        }
        if item.edited_at.is_some_and(|at| !limit.allows(at)) || item.lp_dev.as_ref().is_some_and(|p| !limit.allows(p.at)) {
            continue;
        }
        let link_preview = item.lp.as_deref().filter(|lp| super::link_preview::card_within_bounds(lp)).cloned();
        let file = item.file_id.as_deref().map(|fid| {
            let meta = super::file_commit::is_committed_id(fid)
                .then(|| super::file_handler::synced_file_meta(store, item.file_meta.as_ref(), Some(fid), Some(&mid), &item.s))
                .flatten();
            match meta {
                Some(fm) => PeekFile::Named {
                    name: super::share_handler::safe_file_name(&fm.name),
                    ext: fm.ext.clone(),
                    mime: fm.mime.clone(),
                    size: fm.size,
                    is_image: fm.img,
                    width: fm.w,
                    height: fm.h,
                },
                None => PeekFile::Stub,
            }
        });
        let reactions = fold_reactions(&mid, item, limit);
        let size = super::sync_handler::json_len(item);
        rows.push((
            PeekRow {
                sender_id: super::resolver::resolve(&item.s),
                text: item.t.clone(),
                timestamp: item.ts,
                message_id: mid,
                order_us: item.order_us,
                edited_at: item.edited_at,
                reply_to: item.reply_to.clone(),
                album_id: item.album.clone(),
                reactions,
                file,
                link_preview,
            },
            size,
        ));
    }
    rows.sort_by(|a, b| (a.0.timestamp, &a.0.message_id).cmp(&(b.0.timestamp, &b.0.message_id)));
    rows
}

/// What `add_reaction` / `remove_reaction` would keep for this item on a fresh row:
/// removals floor their (emoji, reactor), each reactor's three latest adds stand, all
/// under the reactor's master. Newest first, verified only while it could still show.
pub(crate) fn fold_reactions(mid: &str, item: &SyncMessageItem, limit: crate::storage::messages::StampLimit) -> Vec<PeekReaction> {
    let per = crate::storage::messages::REACTIONS_PER_REACTOR;
    let mut floors: HashMap<(String, String), i64> = HashMap::new();
    for r in item.unreacts.iter().take(crate::storage::messages::UNREACTS_MAX) {
        if !super::emotes::valid_reaction_emoji(&r.e) || !limit.allows(r.ts) || !super::message_ops::sync_unreaction_accepted(mid, r) {
            continue;
        }
        let at = floors.entry((r.e.clone(), super::resolver::resolve(&r.p))).or_insert(i64::MIN);
        *at = (*at).max(r.ts);
    }
    let mut adds: Vec<&super::types::SyncReactionItem> = item.reactions.iter().collect();
    adds.sort_by(|a, b| (b.ts, &b.e).cmp(&(a.ts, &a.e)));
    let mut kept: HashMap<String, Vec<String>> = HashMap::new();
    let mut out = Vec::new();
    for r in adds {
        if out.len() >= PEEK_REACTIONS_PER_ROW {
            break;
        }
        if !super::emotes::valid_reaction_emoji(&r.e) || !limit.allows(r.ts) {
            continue;
        }
        let reactor = super::resolver::resolve(&r.p);
        if floors.get(&(r.e.clone(), reactor.clone())).is_some_and(|at| *at >= r.ts) {
            continue;
        }
        let mine = kept.entry(reactor.clone()).or_default();
        if mine.len() >= per || mine.contains(&r.e) {
            continue;
        }
        if !super::message_ops::sync_reaction_accepted(mid, r) {
            continue;
        }
        mine.push(r.e.clone());
        out.push(PeekReaction { emoji: r.e.clone(), reactor, added_at: r.ts });
    }
    out.sort_by(|a, b| (a.added_at, &a.emoji, &a.reactor).cmp(&(b.added_at, &b.emoji, &b.reactor)));
    out
}

/// Cut the rows to [`PEEK_EVENT_BYTES`] at the end far from the cursor (Older keeps the
/// newest, Newer the oldest). A row over the budget alone is dropped (the cursor still
/// moves past it). Returns whether rows were cut, and the last kept row on that side,
/// so the next peek asks the cut rows again.
fn cut_to_budget(dir: PeekDir, rows: &mut Vec<(PeekRow, usize)>) -> (bool, Option<Cursor>) {
    rows.retain(|(_, size)| *size <= PEEK_EVENT_BYTES);
    let total: usize = rows.iter().map(|(_, s)| *s).sum();
    if total <= PEEK_EVENT_BYTES {
        return (false, None);
    }
    if dir == PeekDir::Older {
        rows.reverse();
    }
    let mut used = 0usize;
    let keep = rows.iter().take_while(|(_, s)| {
        used += *s;
        used <= PEEK_EVENT_BYTES
    }).count();
    rows.truncate(keep.max(1));
    let edge = rows.last().map(|(r, _)| (r.timestamp, r.message_id.clone()));
    if dir == PeekDir::Older {
        rows.reverse();
    }
    (true, edge)
}

/// Keep card thumbs on the [`PEEK_THUMBS_PER_EVENT`] rows nearest the cursor.
fn keep_thumbs(dir: PeekDir, rows: &mut [(PeekRow, usize)]) {
    let mut left = PEEK_THUMBS_PER_EVENT;
    let mut strip = |row: &mut PeekRow| {
        if let Some(lp) = row.link_preview.as_mut().filter(|lp| lp.thumb_webp_b64.is_some()) {
            if left > 0 {
                left -= 1;
            } else {
                lp.thumb_webp_b64 = None;
                lp.thumb_w = None;
                lp.thumb_h = None;
            }
        }
    };
    match dir {
        PeekDir::Older => rows.iter_mut().rev().for_each(|(r, _)| strip(r)),
        PeekDir::Newer => rows.iter_mut().for_each(|(r, _)| strip(r)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(i: i64) -> PeekRow {
        PeekRow {
            sender_id: "s".into(),
            text: String::new(),
            timestamp: i,
            message_id: format!("m{i:04}"),
            order_us: None,
            edited_at: None,
            reply_to: None,
            album_id: None,
            reactions: Vec::new(),
            file: None,
            link_preview: None,
        }
    }

    /// (F1) A row over the event's budget alone is dropped and the rest still go; the
    /// cursor (read before any drop) moves past it.
    #[test]
    fn a_lone_row_over_the_event_budget_is_dropped_and_the_cursor_moves() {
        let mut rows = vec![(row(1), 10), (row(2), PEEK_EVENT_BYTES + 1), (row(3), 10)];
        let (cut, edge) = cut_to_budget(PeekDir::Older, &mut rows);
        assert!(!cut && edge.is_none());
        let ids: Vec<i64> = rows.iter().map(|(r, _)| r.timestamp).collect();
        assert_eq!(ids, vec![1, 3], "a row over the budget reached Dart");
    }

    /// A cut always keeps the rows next to the cursor, at least one, and names the last
    /// kept row on the cut side.
    #[test]
    fn a_cut_keeps_the_rows_next_to_the_cursor() {
        let third = PEEK_EVENT_BYTES / 3 + 1;
        let mut older: Vec<(PeekRow, usize)> = (1..=5).map(|i| (row(i), third)).collect();
        let (cut, edge) = cut_to_budget(PeekDir::Older, &mut older);
        assert!(cut);
        assert_eq!(older.iter().map(|(r, _)| r.timestamp).collect::<Vec<_>>(), vec![4, 5]);
        assert_eq!(edge.map(|e| e.0), Some(4));
        let mut newer: Vec<(PeekRow, usize)> = (1..=5).map(|i| (row(i), third)).collect();
        let (cut, edge) = cut_to_budget(PeekDir::Newer, &mut newer);
        assert!(cut);
        assert_eq!(newer.iter().map(|(r, _)| r.timestamp).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(edge.map(|e| e.0), Some(2));
    }

    /// A bucket tells the wait until its next token.
    #[test]
    fn a_bucket_says_when_its_next_token_comes() {
        let t0 = Instant::now();
        let mut b = Bucket::full(5, t0);
        b.tokens = 0.5;
        assert_eq!(b.wait_ms(PEEK_PER_CHANNEL), 1_500);
        b.refill(PEEK_PER_CHANNEL, t0 + Duration::from_secs(60));
        assert_eq!(b.tokens, 5.0, "a bucket saved more than its burst");
        assert_eq!(b.wait_ms(PEEK_PER_CHANNEL), 0);
    }
}
