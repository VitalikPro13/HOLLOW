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
/// One open peek: a channel's scroll peek and its pins ask are separate lanes.
type Slot = (String, String, Lane);

/// Which of a channel's two peeks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Lane {
    Scroll,
    Pins,
}

/// Which way a peek reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeekDir {
    /// Below the cursor (scrolling up).
    Older,
    /// After the cursor (scrolling back down into a stretch let go of).
    Newer,
    /// The channel's pinned posts this device lacks, asked by id (T5b).
    Pinned,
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
    /// Pins: every id asked was answered (`missing` names those that were not).
    Done,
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
    /// Pins: the ids asked that no holder answered as its pinner vouches.
    pub(crate) missing: Vec<String>,
}

/// A peek command from Dart.
pub(crate) struct Command {
    pub(crate) sid: String,
    pub(crate) cid: String,
    pub(crate) request: u32,
    pub(crate) dir: PeekDir,
    pub(crate) from: Option<Cursor>,
    /// Pins: which 32 of the channel's newest unheld pins (0 = the newest).
    pub(crate) page: u8,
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
    /// Pins: the ids still wanted, this ask's ids, the rows found so far, and our master.
    want: Vec<String>,
    asked: Vec<String>,
    found: Vec<(PeekRow, usize)>,
    found_shown: HashMap<String, Shown>,
    /// Pins answered as their pinner vouches but not shown (deleted, cleared, retention).
    unshown: Vec<String>,
    local_master: String,
    /// Pins: the device asked may be asked again for the rest without spending a try.
    again: bool,
}

impl Peek {
    fn key(&self) -> Key {
        (self.sid.clone(), self.cid.clone())
    }

    fn slot(&self) -> Slot {
        (self.sid.clone(), self.cid.clone(), lane_of(self.dir))
    }
}

fn lane_of(dir: PeekDir) -> Lane {
    if dir == PeekDir::Pinned { Lane::Pins } else { Lane::Scroll }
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
    by_key: HashMap<Slot, Peek>,
    /// Per channel, devices that vouch only from a point (their held_from).
    short: HashMap<Key, HashMap<String, i64>>,
    /// Per channel, devices that served a short page saying more: asked last.
    demoted: HashMap<Key, Vec<String>>,
    /// Devices that echoed a nonce of ours this session.
    named: HashSet<String>,
    /// When each device was last asked for a channel, and which cursor.
    recent: HashMap<(String, String, String), (PeekDir, Cursor, Instant)>,
    last_cmd: HashMap<Key, (Instant, Bucket)>,
    /// The last admitted command of each lane: the gap is per lane, so the pins panel's
    /// second page or a pins open during a scroll is not refused as busy (F5).
    lane_at: HashMap<Slot, Instant>,
    all: Option<Bucket>,
    /// What the live change gates read of the rows Dart shows (T5b).
    pub(crate) shown: ShownCache,
}

impl Peeks {
    /// The peek a page from `from` answers: its nonce, server, channel and device, within
    /// [`PEEK_TTL`]. One page per ask: the nonce is spent.
    pub(crate) fn take(&mut self, sid: &str, cid: &str, from: &str, nonce: u64, now: Instant) -> Option<Peek> {
        for lane in [Lane::Scroll, Lane::Pins] {
            let Some(peek) = self.by_key.get_mut(&(sid.to_string(), cid.to_string(), lane)) else { continue };
            if peek.nonce != Some(nonce) || peek.device.as_deref() != Some(from) || now.saturating_duration_since(peek.sent_at) >= PEEK_TTL {
                continue;
            }
            peek.nonce = None;
            return Some(peek.clone());
        }
        None
    }

    /// Whether a peek of this channel waits on `device`, which never echoed a nonce: a
    /// 0.14 app's nonce-less answer to it could pass for a fill's or catch-up's page.
    pub(crate) fn open_unnamed_to(&self, sid: &str, cid: &str, device: &str, now: Instant) -> bool {
        !self.named.contains(device)
            && [Lane::Scroll, Lane::Pins].iter().any(|lane| {
                self.by_key.get(&(sid.to_string(), cid.to_string(), *lane)).is_some_and(|p| {
                    p.nonce.is_some() && p.device.as_deref() == Some(device) && now.saturating_duration_since(p.sent_at) < PEEK_TTL
                })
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
        self.by_key.remove(&(sid.to_string(), cid.to_string(), Lane::Scroll));
        self.by_key.remove(&(sid.to_string(), cid.to_string(), Lane::Pins));
        self.short.remove(&key);
        self.demoted.remove(&key);
        self.shown.close(sid, cid);
    }

    /// The history window changed: every peek and what it learned goes.
    pub(crate) fn clear_all(&mut self) {
        self.by_key.clear();
        self.short.clear();
        self.demoted.clear();
        self.shown.clear_rows();
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self, sid: &str, cid: &str) -> bool {
        self.by_key.contains_key(&(sid.to_string(), cid.to_string(), Lane::Scroll))
    }

    #[cfg(test)]
    pub(crate) fn pins_open(&self, sid: &str, cid: &str) -> bool {
        self.by_key.contains_key(&(sid.to_string(), cid.to_string(), Lane::Pins))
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

    /// `Err(retry_ms)` when a command of `key` must wait: its lane's gap (unless `gap` is
    /// false), the channel's bucket, then all channels' bucket. A command allowed spends
    /// from both buckets.
    fn admit(&mut self, key: &Key, lane: Lane, gap: bool, now: Instant) -> Result<(), u32> {
        if self.last_cmd.len() >= LIMITED_MAX && !self.last_cmd.contains_key(key) {
            self.last_cmd.retain(|_, (at, _)| now.saturating_duration_since(*at) < Duration::from_secs(60));
            self.lane_at.retain(|_, at| now.saturating_duration_since(*at) < Duration::from_secs(60));
            if self.last_cmd.len() >= LIMITED_MAX {
                return Err(RETRY_MAX_MS);
            }
        }
        let slot = (key.0.clone(), key.1.clone(), lane);
        let gap_wait = self.lane_at.get(&slot).filter(|_| gap).map_or(Duration::ZERO, |at| PEEK_MIN_GAP.saturating_sub(now.saturating_duration_since(*at)));
        let mut bucket = self.last_cmd.get(key).map_or_else(|| Bucket::full(PEEK_PER_CHANNEL.1, now), |(_, b)| *b);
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
        self.lane_at.insert(slot, now);
        self.all = Some(all);
        Ok(())
    }
}

/// A scroll peek's page rides `ChannelOlderPage`, a pins ask's `ChannelPinnedPage`.
fn event_of(p: PeekPage) -> NetworkEvent {
    if p.dir == PeekDir::Pinned {
        NetworkEvent::ChannelPinnedPage(Box::new(p))
    } else {
        NetworkEvent::ChannelOlderPage(Box::new(p))
    }
}

fn page(peek: &Peek, rows: Vec<PeekRow>, next: Option<Cursor>, end: PeekEnd) -> NetworkEvent {
    let missing = if peek.dir == PeekDir::Pinned && end != PeekEnd::More {
        peek.want.iter().chain(&peek.unshown).cloned().collect()
    } else {
        Vec::new()
    };
    event_of(PeekPage {
        server_id: peek.sid.clone(),
        channel_id: peek.cid.clone(),
        request: peek.request,
        dir: peek.dir,
        rows,
        next,
        end,
        missing,
    })
}

fn verdict(cmd: &Command, end: PeekEnd) -> Out {
    Out::Emit(Box::new(told(cmd, end)))
}

/// A command's one verdict, nothing asked.
pub(crate) fn told(cmd: &Command, end: PeekEnd) -> NetworkEvent {
    event_of(PeekPage {
        server_id: cmd.sid.clone(),
        channel_id: cmd.cid.clone(),
        request: cmd.request,
        dir: cmd.dir,
        rows: Vec::new(),
        next: None,
        end,
        missing: Vec::new(),
    })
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
        changes_after: None, mids: None,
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
        changes_after: None, mids: None,
    }
}

/// The pins ask: these ids of the channel and nothing else; `since` = i64::MAX so an
/// older responder, which reads no `mids`, serves nothing.
pub(crate) fn pinned_request(sid: &str, cid: &str, mids: &[String], nonce: u64) -> HavenMessage {
    HavenMessage::ChannelSyncRequest {
        server_id: sid.to_string(),
        channel_id: cid.to_string(),
        since_timestamp: i64::MAX,
        sender_timestamps: HashMap::new(),
        gap: None,
        partial_ok: true,
        until: None,
        newest_first: false,
        limit: None,
        from_row: None,
        until_mid: None,
        after_mid: None,
        ask: Some(nonce),
        gap_after: None,
        changes: None,
        changes_after: None,
        mids: Some(mids.to_vec()),
    }
}

fn request_for(peek: &Peek, nonce: u64) -> HavenMessage {
    match peek.dir {
        PeekDir::Older => older_request(&peek.sid, &peek.cid, &peek.cursor, peek.since, nonce),
        PeekDir::Newer => newer_request(&peek.sid, &peek.cid, &peek.cursor, nonce),
        PeekDir::Pinned => pinned_request(&peek.sid, &peek.cid, &peek.asked, nonce),
    }
}

/// A pins ask's "cursor": its asked set, so the same-device gap tells two asks apart.
fn asked_cursor(ids: &[String]) -> Cursor {
    use std::hash::{Hash, Hasher};
    let mut sorted: Vec<&String> = ids.iter().collect();
    sorted.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sorted.hash(&mut h);
    (i64::MIN, format!("{:016x}", h.finish()))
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
    let pins = peek.dir == PeekDir::Pinned;
    let mut rest = asks.holder_order(&peek.sid, &peek.cid, &holders);
    if pins {
        // The devices whose answer can vouch go first: the wanted pins' pinners and their
        // posts' bound authors (F4); any other member's copy answers only a self-pin.
        let vouchers: Vec<String> = peek
            .want
            .iter()
            .flat_map(|m| [state.pin_author(&peek.cid, m), state.pin_post_author(&peek.cid, m).map(str::to_string)])
            .flatten()
            .collect();
        let (first, last): (Vec<String>, Vec<String>) =
            rest.into_iter().partition(|d| vouchers.iter().any(|v| super::resolver::same_identity(d, v)));
        rest = first;
        rest.extend(last);
    }
    let mut order = siblings;
    order.extend(rest);
    // A holder's held-from or a short scroll page says nothing of the posts a pins ask names.
    let demoted = asks.peeks.demoted.get(&key).filter(|_| !pins);
    if let Some(demoted) = demoted {
        let (last, first): (Vec<String>, Vec<String>) = order.into_iter().partition(|d| demoted.contains(d));
        order = first;
        order.extend(last);
    }
    let short = asks.peeks.short.get(&key).filter(|_| !pins);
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
                && (!peek.tried.contains(d) || (peek.again && peek.device.as_deref() == Some(d.as_str())))
                && !recent
                && (asks.peeks.named.contains(d) || !asks.has_open_ask(&peek.sid, &peek.cid, d, now))
        })
        .collect();
    (picked, skipped_short)
}

/// Ask the next device for the peek of `key`, or end it with its one verdict.
fn ask_next(asks: &mut ChannelAsks, state: &ServerState, room: &Room, key: &Slot, now: Instant) -> Vec<Out> {
    if let Some(p) = asks.peeks.by_key.get_mut(key).filter(|p| p.dir == PeekDir::Pinned) {
        p.asked = p.want.iter().take(super::sync_handler::PINNED_ASK_MAX).cloned().collect();
        p.cursor = asked_cursor(&p.asked);
    }
    let Some(peek) = asks.peeks.by_key.get(key).cloned() else { return Vec::new() };
    let deadline = peek.started_at + PEEK_SILENCE * PEEK_TRIES as u32;
    let (picked, skipped_short) = candidates(asks, state, room, &peek, now);
    // The device a cut by-id page said more of goes first, without spending a try.
    let again = peek.again.then(|| peek.device.clone()).flatten().filter(|d| picked.contains(d));
    let next = again.or_else(|| picked.into_iter().find(|d| !peek.tried.contains(d)).filter(|_| peek.tried.len() < PEEK_TRIES && now < deadline));
    let Some(device) = next else {
        let Some(peek) = asks.peeks.by_key.remove(key) else { return Vec::new() };
        if peek.dir == PeekDir::Pinned {
            // Someone answered without the rest: not kept by those online; else nobody.
            let end = if peek.short_seen { PeekEnd::NotKept } else { PeekEnd::Nobody };
            return pins_events(asks, peek, end).into_iter().map(|e| Out::Emit(Box::new(e))).collect();
        }
        let end = if peek.short_seen || skipped_short { PeekEnd::NotKept } else { PeekEnd::Nobody };
        return vec![Out::Emit(Box::new(page(&peek, Vec::new(), None, end)))];
    };
    let nonce = asks.next_nonce();
    if asks.peeks.recent.len() >= 256 {
        asks.peeks.recent.retain(|_, (_, _, at)| now.saturating_duration_since(*at) < PEEK_SAME_DEVICE_GAP);
    }
    asks.peeks.recent.insert((peek.sid.clone(), peek.cid.clone(), device.clone()), (peek.dir, peek.cursor.clone(), now));
    let Some(peek) = asks.peeks.by_key.get_mut(key) else { return Vec::new() };
    let spent = !(peek.again && peek.device.as_deref() == Some(device.as_str()));
    peek.again = false;
    peek.device = Some(device.clone());
    peek.nonce = Some(nonce);
    peek.sent_at = now;
    if spent {
        peek.tried.push(device.clone());
    }
    peek.short_seen |= skipped_short;
    peek.due = false;
    vec![Out::Ask { device, msg: Box::new(request_for(peek, nonce)) }]
}

/// The pinned post's author as the pin binds it (its companion, T5b F1), when it does:
/// `Some(true)` when `signed_author` (the master the row's signature verifies against,
/// "" for none) is that author, `Some(false)` when not. `None` for a pin with no bound
/// author, and false for anything not pinned.
fn bound_author_is(state: &ServerState, cid: &str, mid: &str, signed_author: &str) -> Option<bool> {
    let bound = state.pin_post_author(cid, mid)?;
    Some(!signed_author.is_empty() && super::resolver::same_identity(signed_author, bound))
}

/// Whether a served row whose signature names `author` answers the pin of `mid`. A pin
/// whose pinner bound the post's author takes only that author's row, from anyone, our
/// own devices included. Without one (a 0.14 pinner, or its companion not here yet): its
/// author pinned it, or a device of the pinner or of our own served it; a pin whose
/// pinner the fold no longer knows takes a row only from our own devices.
pub(crate) fn pin_vouched(state: Option<&ServerState>, cid: &str, mid: &str, author: &str, served_by: &str, local_master: &str) -> bool {
    let Some(state) = state.filter(|s| s.get_pinned_messages(cid).iter().any(|m| m == mid)) else { return false };
    if let Some(is) = bound_author_is(state, cid, mid, author) {
        return is;
    }
    let ours = super::resolver::same_identity(served_by, local_master);
    match state.pin_author(cid, mid) {
        Some(pinner) => ours || (!author.is_empty() && super::resolver::same_identity(author, &pinner)) || super::resolver::same_identity(served_by, &pinner),
        None => ours,
    }
}

/// Whether a row this device KEEPS under a pinned id, signed by `author` ("" for none),
/// is the pinned post. With a bound author, only that author's row. Without one: its
/// author pinned it, or it is dated no later than the pin (a post exists before it is
/// pinned), or the fold no longer knows the pinner.
pub(crate) fn stored_pin_vouched(state: &ServerState, cid: &str, mid: &str, author: &str, row_ts: i64) -> bool {
    if !state.get_pinned_messages(cid).iter().any(|m| m == mid) {
        return false;
    }
    if let Some(is) = bound_author_is(state, cid, mid, author) {
        return is;
    }
    // A pin whose pinner the fold no longer knows: the row this device keeps stands.
    let Some(pinner) = state.pin_author(cid, mid) else { return true };
    if !author.is_empty() && super::resolver::same_identity(author, &pinner) {
        return true;
    }
    let pinned_at = state.stamps.pins.get(cid).and_then(|m| m.get(mid)).map(|h| i64::try_from(h.physical_ms).unwrap_or(i64::MAX));
    pinned_at.is_some_and(|at| row_ts <= at)
}

/// The master a kept channel row's signature verifies against, over the fields a served
/// copy of it is verified over (`verify_sync_item_sig`); None when it does not verify.
pub(crate) fn held_row_signer(sid: &str, cid: &str, row: &crate::storage::messages::StoredChannelMessage) -> Option<String> {
    let lp = row.link_preview.as_ref().map(super::crypto_handler::link_preview_digest);
    let extras = super::crypto_handler::SignedExtras {
        mid: row.message_id.as_deref(),
        reply_to: row.reply_to_mid.as_deref(),
        file_id: row.file_id.as_deref(),
        order_us: row.order_us,
        lp_digest: lp.as_deref(),
        album: row.album_id.as_deref(),
        blob_pin: row.blob_pin.as_deref(),
        ext: row.ext.as_ref(),
    };
    // No date gate: the row's date was judged when it was kept, and only who signed it
    // is asked here (a row dated ahead when kept stays attributable).
    let payload = super::crypto_handler::message_signing_payload_v2(
        "ch", &format!("{sid}:{cid}"), &row.sender_id, row.edited_at.unwrap_or(row.timestamp), &extras, &row.text,
    );
    let signed = extras.well_formed()
        && super::crypto_handler::message_body_fits_with(&row.text, &extras)
        && super::crypto_handler::verify_message_signature_cached(
            &row.sender_id, row.signature.as_deref(), row.public_key.as_deref(), &payload, &mut super::crypto_handler::PkCache::new(),
        );
    signed.then(|| row.sender_id.clone())
}

/// The master who signed the post `mid` this device keeps in that channel: what a pin's
/// companion binds (T5b F1). None when it is not kept there or does not verify.
pub(crate) fn held_post_author(store: &crate::storage::MessageStore, sid: &str, cid: &str, mid: &str) -> Option<String> {
    let rows = store.load_channel_messages_by_ids(sid, cid, &[mid.to_string()]).ok()?;
    let row = rows.into_iter().find(|r| r.message_id.as_deref() == Some(mid))?;
    let signer = super::resolver::resolve(&held_row_signer(sid, cid, &row)?);
    super::witness::peer_id_shape(&signer).then_some(signer)
}

/// The pinned posts of a channel this device keeps, as the pins panel is handed them.
pub(crate) struct HeldPins {
    /// Kept rows the pin vouches for, newest pin first.
    pub(crate) rows: Vec<crate::storage::messages::StoredChannelMessage>,
    /// Pinned ids kept here (in this channel or under another) that are not the pin.
    pub(crate) not_shown: Vec<String>,
}

/// The newest 64 pins of a channel as this device's own rows answer them: each row only
/// as [`stored_pin_vouched`] judges it under its verified signer. The one verdict the
/// panel reads (Dart never judges a pin itself).
pub(crate) fn pinned_held(store: &crate::storage::MessageStore, state: &ServerState, sid: &str, cid: &str) -> HeldPins {
    let pins: Vec<String> = state.get_pinned_messages(cid).into_iter().rev().take(crate::storage::messages::BY_ID_MAX).collect();
    let rows = store.load_channel_messages_by_ids(sid, cid, &pins).unwrap_or_default();
    let (mut shown, mut refused): (Vec<_>, Vec<_>) = rows.into_iter().filter(|r| r.message_id.is_some()).partition(|r| {
        let mid = r.message_id.as_deref().unwrap_or_default();
        stored_pin_vouched(state, cid, mid, &held_row_signer(sid, cid, r).unwrap_or_default(), r.timestamp)
    });
    let at = |m: Option<&str>| pins.iter().position(|p| Some(p.as_str()) == m).unwrap_or(usize::MAX);
    shown.sort_by_key(|r| at(r.message_id.as_deref()));
    refused.sort_by_key(|r| at(r.message_id.as_deref()));
    let in_channel: HashSet<&str> = shown.iter().chain(&refused).filter_map(|r| r.message_id.as_deref()).collect();
    let mut not_shown: Vec<String> = refused.iter().filter_map(|r| r.message_id.clone()).collect();
    not_shown.extend(pins.iter().filter(|m| !in_channel.contains(m.as_str()) && store.channel_message_exists(m)).cloned());
    HeldPins { rows: shown, not_shown }
}

/// The pins ask's events: the rows found, cut to the event budget and sent in as many
/// events as they need (all but the last `More`), the last naming what is missing.
fn pins_events(asks: &mut ChannelAsks, mut peek: Peek, end: PeekEnd) -> Vec<NetworkEvent> {
    let mut rows = std::mem::take(&mut peek.found);
    rows.sort_by(|a, b| (a.0.timestamp, &a.0.message_id).cmp(&(b.0.timestamp, &b.0.message_id)));
    rows.retain(|(_, size)| *size <= PEEK_EVENT_BYTES);
    let mut events = Vec::new();
    let mut chunk: Vec<(PeekRow, usize)> = Vec::new();
    let mut used = 0usize;
    let mut chunks = Vec::new();
    for (row, size) in rows {
        if used + size > PEEK_EVENT_BYTES && !chunk.is_empty() {
            chunks.push(std::mem::take(&mut chunk));
            used = 0;
        }
        used += size;
        chunk.push((row, size));
    }
    chunks.push(chunk);
    let n = chunks.len();
    for (i, mut chunk) in chunks.into_iter().enumerate() {
        keep_thumbs(PeekDir::Newer, &mut chunk);
        let rows: Vec<PeekRow> = chunk.into_iter().map(|(row, _)| shown_in_event(asks, &mut peek.found_shown, row)).collect();
        events.push(page(&peek, rows, None, if i + 1 == n { end } else { PeekEnd::More }));
    }
    events
}

/// Keep the gates' copy of a row Dart is handed; a copy already held with a later
/// verified edit is the version both show (F10).
fn shown_in_event(asks: &mut ChannelAsks, shown: &mut HashMap<String, Shown>, mut row: PeekRow) -> PeekRow {
    if let Some(copy) = shown.remove(&row.message_id)
        && let Some(newer) = asks.peeks.shown.land(&row.message_id, copy)
    {
        row.text = newer.extras.text.clone().unwrap_or_default();
        row.edited_at = newer.edited_at;
    }
    row
}

/// Start a peek command: one ask out, or its one verdict (nothing sent).
#[allow(clippy::too_many_arguments)]
pub(crate) fn start(
    asks: &mut ChannelAsks,
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    room: &Room,
    hidden_here: bool,
    cmd: Command,
    now: Instant,
) -> Out {
    let now_ms = super::types::now_ms();
    let Some(state) = state.filter(|s| {
        !super::conference::is_conference_sid(&cmd.sid) && !hidden_here && super::sync_handler::fill_visible(s, &cmd.sid, room.local_master, &cmd.cid)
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
        PeekDir::Pinned => ((i64::MIN, String::new()), u16::try_from(super::sync_handler::PINNED_ASK_MAX).unwrap_or(u16::MAX)),
    };
    let key = (cmd.sid.clone(), cmd.cid.clone());
    let slot = (cmd.sid.clone(), cmd.cid.clone(), lane_of(cmd.dir));
    let mut want = Vec::new();
    if cmd.dir == PeekDir::Pinned {
        // A second pins command waits for the first (never replaces its ask).
        if asks.peeks.by_key.contains_key(&slot) {
            return verdict(&cmd, PeekEnd::Busy { retry_ms: 1_000 });
        }
        want = pins_wanted(store, state, &asks.peeks.shown.gone, &cmd.sid, &cmd.cid, cmd.page);
        if want.is_empty() {
            return verdict(&cmd, PeekEnd::Done);
        }
    }
    let others = asks.peeks.by_key.keys().filter(|k| **k != slot).count();
    if others >= PEEKS_IN_ALL {
        return verdict(&cmd, PeekEnd::Busy { retry_ms: 1_000 });
    }
    // A later page of the pins the panel just opened is that open's continuation (F5):
    // it skips the gap, never the buckets.
    let gap = !(cmd.dir == PeekDir::Pinned && cmd.page > 0);
    if let Err(retry_ms) = asks.peeks.admit(&key, lane_of(cmd.dir), gap, now) {
        return verdict(&cmd, PeekEnd::Busy { retry_ms });
    }
    // A re-send of the same ask keeps its hand-on chain, so it never restarts the clock.
    let (tried, started_at, short_seen) = match asks.peeks.by_key.remove(&slot) {
        Some(old) if old.dir == cmd.dir && old.cursor == cursor => (old.tried, old.started_at, old.short_seen),
        _ => (Vec::new(), now, false),
    };
    asks.peeks.by_key.insert(
        slot.clone(),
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
            want,
            asked: Vec::new(),
            found: Vec::new(),
            found_shown: HashMap::new(),
            unshown: Vec::new(),
            local_master: room.local_master.to_string(),
            again: false,
        },
    );
    ask_next(asks, state, room, &slot, now).into_iter().next().unwrap_or_else(|| verdict(&cmd, PeekEnd::Nobody))
}

/// The pinned ids a pins command asks: page `page` of the channel's pins, newest pin
/// first, that this device keeps no row of the pin vouches for (a squatter's row kept
/// under the id never hides the pin, F2) and saw no live delete of, 32 a page. From the
/// pin set and the store alone: never what Dart shows (which would say how far its user
/// read), never the clear (§65).
pub(crate) fn pins_wanted(store: &crate::storage::MessageStore, state: &ServerState, gone: &Gone, sid: &str, cid: &str, page: u8) -> Vec<String> {
    let held: HashSet<String> = pinned_held(store, state, sid, cid).rows.into_iter().filter_map(|r| r.message_id).collect();
    state
        .get_pinned_messages(cid)
        .into_iter()
        .rev()
        .filter(|m| crate::storage::messages::is_row_message_id(Some(m.as_str())) && !held.contains(m) && !gone.has(sid, cid, m))
        .skip(usize::from(page) * super::sync_handler::PINNED_ASK_MAX)
        .take(super::sync_handler::PINNED_ASK_MAX)
        .collect()
}

/// Move silent, gone or old-app peeks on and end those past their deadline, each with
/// exactly one event.
pub(crate) fn sweep<'s>(asks: &mut ChannelAsks, state_of: &dyn Fn(&str) -> Option<&'s ServerState>, room: &Room, now: Instant) -> Vec<Out> {
    for sid in asks.peeks.shown.gone.servers() {
        if !state_of(&sid).is_some_and(|s| s.is_member(room.local_master)) {
            asks.peeks.shown.gone.forget_server(&sid);
        }
    }
    let keys: Vec<Slot> = asks.peeks.by_key.keys().cloned().collect();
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
        PeekDir::Pinned => None,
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
        PeekDir::Pinned => {
            !page.newest_first
                && n <= peek.asked.len()
                && page.messages.iter().all(|m| m.mid.as_ref().is_some_and(|mid| peek.asked.contains(mid)))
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
    let slot = peek.slot();
    let device = peek.device.clone().unwrap_or_default();
    let hand_on = |asks: &mut ChannelAsks| {
        if let Some(p) = asks.peeks.by_key.get_mut(&slot) {
            p.due = true;
        }
        PageLanded::default()
    };
    if !fits(&peek, &page) || page.messages.len() > super::sync_handler::PAGE_ITEMS_MAX {
        hollow_log!("[HOLLOW-SECURITY] Dropped a peek page of {} from {device}: it reaches outside what we asked", peek.cid);
        return hand_on(asks);
    }
    if peek.dir == PeekDir::Pinned {
        return land_pins(store, state, asks, peek, page);
    }
    let held_from = page.held_from;
    if peek.dir == PeekDir::Newer
        && let Some(h) = held_from.filter(|h| *h > peek.cursor.0)
    {
        // It vouches only from above the cursor: its rows are not contiguous with ours.
        asks.peeks.note_short(&key, &device, h);
        if let Some(p) = asks.peeks.by_key.get_mut(&slot) {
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
            if let Some(p) = asks.peeks.by_key.get_mut(&slot) {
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
    let (mut rows, mut shown, _) = judge(store, state, &peek, &mut page.messages, &x, &asks.peeks.shown.gone, None, now_ms);
    let (cut, kept_end) = cut_to_budget(peek.dir, &mut rows);
    keep_thumbs(peek.dir, &mut rows);
    let rows: Vec<PeekRow> = rows
        .into_iter()
        .map(|(row, _)| shown_in_event(asks, &mut shown, row))
        .collect();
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
            // Pins land in `land_pins`, never here.
            PeekDir::Pinned => (None, PeekEnd::Done),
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
    asks.peeks.by_key.remove(&slot);
    PageLanded { events: vec![page_event(&peek, rows, next, end)], ..PageLanded::default() }
}

/// Land a page answering a pins ask: judged as every peek page; a row counts only as its
/// pinner vouches (F1). An id leaves `want` once a vouched row with a valid signature
/// came (shown, or judged out after it: deleted, cleared, outside retention), whatever
/// this device cleared, so who is asked next never shows the clear. A page its holder
/// cut asks that holder again for the rest, without spending a try.
fn land_pins(
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    asks: &mut ChannelAsks,
    peek: Peek,
    mut page: IncomingPage,
) -> PageLanded {
    let slot = peek.slot();
    let device = peek.device.clone().unwrap_or_default();
    let cap = super::sync_handler::cap_page_changes(&mut page.messages, false);
    let now_ms = super::types::now_ms();
    let mark = store.window_mark(&peek.sid, &peek.cid).unwrap_or(i64::MAX);
    let x = store.channel_oldest_row(&peek.sid, &peek.cid, mark).unwrap_or_else(|| peek.x.clone());
    let held: HashSet<String> =
        state.map(|s| pinned_held(store, s, &peek.sid, &peek.cid).rows.into_iter().filter_map(|r| r.message_id).collect()).unwrap_or_default();
    let (rows, mut shown, valid) = judge(store, state, &peek, &mut page.messages, &x, &asks.peeks.shown.gone, Some(&held), now_ms);
    // Each id under the signer of the copy `judge` verified, never a later copy's claim.
    let answered: HashSet<String> =
        valid.into_iter().filter(|(m, signer)| pin_vouched(state, &peek.cid, m, signer, &device, &peek.local_master)).map(|(m, _)| m).collect();
    let Some(p) = asks.peeks.by_key.get_mut(&slot) else { return PageLanded::default() };
    p.short_seen = true;
    for (row, size) in rows {
        if answered.contains(&row.message_id) && !p.found.iter().any(|(r, _)| r.message_id == row.message_id) {
            if let Some(copy) = shown.remove(&row.message_id) {
                p.found_shown.insert(row.message_id.clone(), copy);
            }
            p.found.push((row, size));
        }
    }
    for m in &answered {
        if !p.found.iter().any(|(r, _)| &r.message_id == m) && !p.unshown.contains(m) {
            p.unshown.push(m.clone());
        }
    }
    let before = p.want.len();
    p.want.retain(|m| !answered.contains(m));
    if p.want.is_empty() {
        let Some(peek) = asks.peeks.by_key.remove(&slot) else { return PageLanded::default() };
        return PageLanded { events: pins_events(asks, peek, PeekEnd::Done), ..PageLanded::default() };
    }
    // Cut by its budgets and still serving: the same holder has the rest.
    p.again = (page.has_more == Some(true) || cap.cut) && p.want.len() < before;
    p.due = true;
    PageLanded::default()
}

fn page_event(peek: &Peek, rows: Vec<PeekRow>, next: Option<Cursor>, end: PeekEnd) -> NetworkEvent {
    page(peek, rows, next, end)
}

/// What `judge` keeps: rows oldest first with their sizes, the gates' copy of each, and
/// the ids served with a valid signature, each with the master it verified against.
type Judged = (Vec<(PeekRow, usize)>, HashMap<String, Shown>, HashMap<String, String>);

/// Every gate a synced item passes, read only, in order (`land` has already capped the
/// page's changes, HOL-SEC-255): the author, device and post gates, then per item its id, its
/// signature, deletion (or a live delete seen this session), what this device cleared or
/// its server no longer keeps, rows we
/// hold, change stamps, the card's bounds, the file's own id and each reaction.
/// Returns rows oldest first with their sizes, and what the live change gates read of each.
#[allow(clippy::too_many_arguments)]
fn judge(
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    peek: &Peek,
    items: &mut Vec<SyncMessageItem>,
    x: &Cursor,
    gone: &Gone,
    pins_held: Option<&HashSet<String>>,
    now_ms: i64,
) -> Judged {
    use crate::storage::messages::StampLimit;
    super::crypto_handler::backfill_filter(state, &peek.cid, items);
    let limit = StampLimit::stored(now_ms);
    let mut pk_cache = super::crypto_handler::PkCache::new();
    let mut rows = Vec::new();
    let mut shown = HashMap::new();
    let mut valid = HashMap::new();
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
        valid.insert(mid.clone(), item.s.clone());
        if item.hidden_at.is_some() || gone.has(&peek.sid, &peek.cid, &mid) {
            continue;
        }
        if store.peek_refuses(&peek.sid, &peek.cid, item.ts, &mid, now_ms) {
            continue;
        }
        // A pinned post stands aside only for a kept row the pin vouches for: a squatter
        // kept under the id never hides it (F2). The kept row still owns the id's live
        // changes, so this peeked copy takes none (fail closed).
        let held = match pins_held {
            Some(vouched) => vouched.contains(&mid) || (!store.channel_message_exists(&mid) && (item.ts, mid.clone()) >= *x),
            None => (item.ts, mid.clone()) >= *x || store.channel_message_exists(&mid),
        };
        if held {
            continue;
        }
        if item.edited_at.is_some_and(|at| !limit.allows(at)) || item.lp_dev.as_ref().is_some_and(|p| !limit.allows(p.at)) {
            continue;
        }
        let link_preview = item.lp.as_deref().filter(|lp| super::link_preview::card_within_bounds(lp)).cloned();
        let file = item.file_id.as_deref().map(|fid| {
            let meta = super::file_commit::is_committed_id(fid)
                .then(|| super::file_handler::synced_file_meta(store, item.file_meta.as_ref(), Some(fid), Some(&mid), &item.s, &format!("{}:{}", peek.sid, peek.cid)))
                .flatten();
            match meta {
                Some(fm) => PeekFile::Named {
                    name: super::file_name::safe_file_name(&fm.name),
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
        shown.insert(mid.clone(), Shown::of_item(&peek.sid, &peek.cid, item));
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
    (rows, shown, valid)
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
        PeekDir::Newer | PeekDir::Pinned => rows.iter_mut().for_each(|(r, _)| strip(r)),
    }
}

// ── T5b: what the deletion and edit gates read of the rows Dart shows ──────────

/// Rows a channel's copy keeps: Dart's scroll cache and its pins.
pub(crate) const SHOWN_ROWS_PER_CHANNEL: usize = 2_000 + PINS_PER_CHANNEL;
pub(crate) const SHOWN_ROWS_IN_ALL: usize = 5_000 + PINS_IN_ALL;
/// The text's cost in Dart's unit (`ChannelPeekNotifier.bytesOf`: UTF-16 units x 2 + 64),
/// under Dart's caps plus its pins' (a copy never evicts before Dart does on text).
pub(crate) const SHOWN_BYTES_PER_CHANNEL: usize = 16 * 1024 * 1024 + PIN_BYTES_PER_CHANNEL;
pub(crate) const SHOWN_BYTES_IN_ALL: usize = 40 * 1024 * 1024 + PIN_BYTES_IN_ALL;
/// What Dart does not count (the signed fields besides the text), bounded on its own.
pub(crate) const SHOWN_FIELDS_PER_CHANNEL: usize = 8 * 1024 * 1024;
pub(crate) const SHOWN_FIELDS_IN_ALL: usize = 16 * 1024 * 1024;
/// Dart's pins cache.
pub(crate) const PINS_PER_CHANNEL: usize = 64;
pub(crate) const PINS_IN_ALL: usize = 256;
pub(crate) const PIN_BYTES_PER_CHANNEL: usize = 4 * 1024 * 1024;
pub(crate) const PIN_BYTES_IN_ALL: usize = 16 * 1024 * 1024;
/// Rows a verified live delete removed, remembered for the session.
pub(crate) const GONE_IN_ALL: usize = 1_024;

/// What the live deletion and edit gates read of one row shown from a peek: its owner and
/// the fields its signatures bind, the current text included. Never stored.
#[derive(Clone)]
pub(crate) struct Shown {
    pub(crate) owner: crate::storage::messages::ChannelRowOwner,
    pub(crate) extras: super::message_ops::RowExtras,
    pub(crate) edited_at: Option<i64>,
}

impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shown").field("channel", &self.owner.channel_id).field("edited_at", &self.edited_at).finish_non_exhaustive()
    }
}

impl Shown {
    pub(crate) fn of_item(sid: &str, cid: &str, item: &SyncMessageItem) -> Self {
        Self {
            owner: crate::storage::messages::ChannelRowOwner {
                server_id: sid.to_string(),
                channel_id: cid.to_string(),
                sender_id: item.s.clone(),
                public_key: item.pk.clone(),
            },
            extras: super::message_ops::RowExtras {
                text: Some(item.t.clone()),
                timestamp: Some(item.ts),
                reply_to: item.reply_to.clone(),
                file_id: item.file_id.clone(),
                order_us: item.order_us,
                lp_digest: super::crypto_handler::backfill_lp_digest(item.lp.as_deref(), item.lp_digest.as_deref()),
                album: item.album.clone(),
                blob_pin: item.blob_pin.as_deref().cloned(),
                ext: item.msg_ext.as_deref().cloned(),
            },
            edited_at: item.edited_at,
        }
    }

    fn text(&self) -> &str {
        self.extras.text.as_deref().unwrap_or_default()
    }

    /// The text in Dart's unit.
    fn cost(&self) -> usize {
        self.text().encode_utf16().count() * 2 + 64
    }

    /// Everything else it holds.
    fn fields(&self) -> usize {
        let o = &self.owner;
        let x = &self.extras;
        let opt = |v: &Option<String>| v.as_ref().map_or(0, String::len);
        o.server_id.len() + o.channel_id.len() + o.sender_id.len() + opt(&o.public_key)
            + opt(&x.reply_to) + opt(&x.file_id) + opt(&x.lp_digest) + opt(&x.album) + opt(&x.blob_pin)
            + x.ext.as_ref().map_or(0, |e| e.byte_len())
            + 128
    }

    /// Of two copies of one row, the one carrying the later edit (a stale holder never
    /// rolls back a verified edit).
    fn newer_than(&self, other: &Shown) -> bool {
        self.edited_at.unwrap_or(i64::MIN) > other.edited_at.unwrap_or(i64::MIN)
    }
}

#[derive(Default)]
struct ShownChannel {
    rows: HashMap<String, (Shown, u64)>,
    /// Landing sequence -> id, oldest first.
    order: std::collections::BTreeMap<u64, String>,
    cost: usize,
    fields: usize,
    last: u64,
}

/// The rows Dart shows from peeks, as the gates read them (T5b). Filled only by pages
/// answering our own asks; bounded like Dart's caches; dropped with them.
#[derive(Default)]
pub(crate) struct ShownCache {
    chans: HashMap<Key, ShownChannel>,
    /// Each channel's latest landing -> the channel, oldest first.
    by_landing: std::collections::BTreeMap<u64, Key>,
    rows: usize,
    cost: usize,
    fields: usize,
    seq: u64,
    pub(crate) gone: Gone,
}

impl ShownCache {
    pub(crate) fn get(&self, sid: &str, cid: &str, mid: &str) -> Option<&Shown> {
        self.chans.get(&(sid.to_string(), cid.to_string()))?.rows.get(mid).map(|(s, _)| s)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.rows
    }

    #[cfg(test)]
    pub(crate) fn channel_len(&self, sid: &str, cid: &str) -> usize {
        self.chans.get(&(sid.to_string(), cid.to_string())).map_or(0, |c| c.rows.len())
    }

    /// Keep `row` (landed now). A copy already held with a later edit stays; returns the
    /// copy kept when it is not `row`, so the event shows the same version.
    pub(crate) fn land(&mut self, mid: &str, row: Shown) -> Option<Shown> {
        let key = (row.owner.server_id.clone(), row.owner.channel_id.clone());
        self.seq += 1;
        let seq = self.seq;
        let old = self.take(&key, mid);
        let (kept, older_copy) = match old {
            Some(old) if old.newer_than(&row) => (old.clone(), Some(old)),
            _ => (row, None),
        };
        let chan = self.chans.entry(key.clone()).or_default();
        self.by_landing.remove(&chan.last);
        chan.last = seq;
        self.by_landing.insert(seq, key.clone());
        let (cost, fields) = (kept.cost(), kept.fields());
        chan.cost += cost;
        chan.fields += fields;
        chan.order.insert(seq, mid.to_string());
        chan.rows.insert(mid.to_string(), (kept, seq));
        self.rows += 1;
        self.cost += cost;
        self.fields += fields;
        self.keep_within(&key);
        older_copy
    }

    /// Replace a held row's text and edit date (a verified live edit).
    fn patch(&mut self, sid: &str, cid: &str, mid: &str, text: &str, edited_at: i64) {
        let key = (sid.to_string(), cid.to_string());
        let Some(mut row) = self.take(&key, mid) else { return };
        row.extras.text = Some(text.to_string());
        row.edited_at = Some(edited_at);
        self.land(mid, row);
    }

    /// Forget one row.
    pub(crate) fn remove(&mut self, sid: &str, cid: &str, mid: &str) {
        let key = (sid.to_string(), cid.to_string());
        let _ = self.take(&key, mid);
    }

    fn take(&mut self, key: &Key, mid: &str) -> Option<Shown> {
        let chan = self.chans.get_mut(key)?;
        let (row, seq) = chan.rows.remove(mid)?;
        chan.order.remove(&seq);
        let (cost, fields) = (row.cost(), row.fields());
        chan.cost -= cost;
        chan.fields -= fields;
        self.rows -= 1;
        self.cost -= cost;
        self.fields -= fields;
        if chan.rows.is_empty() {
            let last = chan.last;
            self.chans.remove(key);
            self.by_landing.remove(&last);
        }
        Some(row)
    }

    /// Forget a channel's rows (its tombstones stay for the session).
    pub(crate) fn close(&mut self, sid: &str, cid: &str) {
        let key = (sid.to_string(), cid.to_string());
        if let Some(chan) = self.chans.remove(&key) {
            self.by_landing.remove(&chan.last);
            self.rows -= chan.rows.len();
            self.cost -= chan.cost;
            self.fields -= chan.fields;
        }
    }

    /// Forget every row (a history window change); tombstones stay.
    pub(crate) fn clear_rows(&mut self) {
        self.chans.clear();
        self.by_landing.clear();
        self.rows = 0;
        self.cost = 0;
        self.fields = 0;
    }

    /// Over a cap: the channel's oldest landings go first; over a total, the channel
    /// landed least recently goes whole (as Dart's `_keepTotal`), else `key`'s oldest.
    fn keep_within(&mut self, key: &Key) {
        while let Some(chan) = self.chans.get(key) {
            if chan.rows.len() <= SHOWN_ROWS_PER_CHANNEL && chan.cost <= SHOWN_BYTES_PER_CHANNEL && chan.fields <= SHOWN_FIELDS_PER_CHANNEL {
                break;
            }
            let Some(mid) = chan.order.values().next().cloned() else { break };
            let _ = self.take(key, &mid);
        }
        while self.rows > SHOWN_ROWS_IN_ALL || self.cost > SHOWN_BYTES_IN_ALL || self.fields > SHOWN_FIELDS_IN_ALL {
            let other = self.by_landing.values().find(|k| *k != key).cloned();
            match other {
                Some(k) => {
                    let (sid, cid) = k;
                    self.close(&sid, &cid);
                }
                None => {
                    let Some(mid) = self.chans.get(key).and_then(|c| c.order.values().next().cloned()) else { break };
                    let _ = self.take(key, &mid);
                }
            }
        }
    }
}

type GoneKey = (String, String, String);

/// Rows a verified live delete removed, for the session: a holder that missed the
/// delete never shows them again. Bounded; the author holding the most goes first,
/// its oldest, one at a time (one author's run of deletes never wipes another's).
#[derive(Default)]
pub(crate) struct Gone {
    by_id: HashMap<GoneKey, (String, u64)>,
    by_author: HashMap<String, std::collections::BTreeMap<u64, GoneKey>>,
    /// (count, author), heaviest last.
    weight: std::collections::BTreeSet<(usize, String)>,
    seq: u64,
}

impl Gone {
    pub(crate) fn has(&self, sid: &str, cid: &str, mid: &str) -> bool {
        self.by_id.contains_key(&(sid.to_string(), cid.to_string(), mid.to_string()))
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_id.len()
    }

    fn reweigh(&mut self, author: &str, before: usize) {
        self.weight.remove(&(before, author.to_string()));
        let now = self.by_author.get(author).map_or(0, std::collections::BTreeMap::len);
        if now == 0 {
            self.by_author.remove(author);
        } else {
            self.weight.insert((now, author.to_string()));
        }
    }

    pub(crate) fn add(&mut self, sid: &str, cid: &str, mid: &str, author: &str) {
        let key = (sid.to_string(), cid.to_string(), mid.to_string());
        if self.by_id.contains_key(&key) {
            return;
        }
        while self.by_id.len() >= GONE_IN_ALL {
            let Some((_, heavy)) = self.weight.iter().next_back().cloned() else { break };
            self.evict_oldest_of(&heavy);
        }
        self.seq += 1;
        let before = self.by_author.get(author).map_or(0, std::collections::BTreeMap::len);
        self.by_author.entry(author.to_string()).or_default().insert(self.seq, key.clone());
        self.by_id.insert(key, (author.to_string(), self.seq));
        self.reweigh(author, before);
    }

    fn evict_oldest_of(&mut self, author: &str) {
        let Some(list) = self.by_author.get_mut(author) else { return };
        let before = list.len();
        let Some((_, key)) = list.pop_first() else { return };
        self.by_id.remove(&key);
        self.reweigh(author, before);
    }

    /// A server we left or lost: its tombstones go.
    pub(crate) fn forget_server(&mut self, sid: &str) {
        let keys: Vec<GoneKey> = self.by_id.keys().filter(|k| k.0 == sid).cloned().collect();
        for key in keys {
            if let Some((author, seq)) = self.by_id.remove(&key) {
                let before = self.by_author.get(&author).map_or(0, std::collections::BTreeMap::len);
                if let Some(list) = self.by_author.get_mut(&author) {
                    list.remove(&seq);
                }
                self.reweigh(&author, before);
            }
        }
    }

    fn servers(&self) -> HashSet<String> {
        self.by_id.keys().map(|k| k.0.clone()).collect()
    }
}

/// The swarm's view of the shown rows for one live change.
pub(crate) struct Peeked<'a> {
    pub(crate) shown: &'a mut ShownCache,
    pub(crate) local_master: &'a str,
}

/// `None` where no peek can exist (tests).
pub(crate) type PeekedRows<'a> = Option<Peeked<'a>>;

/// The row a live change names, if Dart shows it and may still show it: the channel is
/// still ours to read and nothing since (a clear, a retention) refuses the row.
fn shown_for(p: &mut Peeked<'_>, store: &crate::storage::MessageStore, state: &ServerState, c: &super::message_ops::LiveChange<'_>) -> Option<Shown> {
    let row = p.shown.get(c.sid, c.cid, c.mid)?.clone();
    if !super::sync_handler::fill_visible(state, c.sid, p.local_master, c.cid) {
        p.shown.close(c.sid, c.cid);
        return None;
    }
    if store.peek_refuses(c.sid, c.cid, row.extras.timestamp.unwrap_or(i64::MIN), c.mid, super::types::now_ms()) {
        p.shown.remove(c.sid, c.cid, c.mid);
        return None;
    }
    Some(row)
}

/// A live delete of a row this device does not keep: if Dart shows it from a peek and
/// the delete passes every gate a kept row's would, the row goes (and stays gone this
/// session). Writes nothing to the store.
pub(crate) fn live_delete(
    peeked: PeekedRows<'_>,
    store: &crate::storage::MessageStore,
    state: &ServerState,
    c: &super::message_ops::LiveChange<'_>,
) -> Option<NetworkEvent> {
    let mut p = peeked?;
    let row = shown_for(&mut p, store, state, c)?;
    if !super::message_ops::judge_live_delete(state, &row.owner, &row.extras, c) {
        return None;
    }
    p.shown.remove(c.sid, c.cid, c.mid);
    p.shown.gone.add(c.sid, c.cid, c.mid, &super::resolver::resolve(&row.owner.sender_id));
    Some(NetworkEvent::ChannelPeekedChanged(Box::new(PeekedChange {
        server_id: c.sid.to_string(),
        channel_id: c.cid.to_string(),
        message_id: c.mid.to_string(),
        change: PeekedChangeKind::Deleted { at: c.ts },
    })))
}

/// A live edit of a row this device does not keep (`live_change_dropped` already ran):
/// as [`live_delete`], the row's text and edit date change in place.
pub(crate) fn live_edit(
    peeked: PeekedRows<'_>,
    store: &crate::storage::MessageStore,
    state: &ServerState,
    c: &super::message_ops::LiveChange<'_>,
    new_text: &str,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
) -> Option<NetworkEvent> {
    let mut p = peeked?;
    let row = shown_for(&mut p, store, state, c)?;
    super::message_ops::judge_live_edit(state, &row.owner, &row.extras, row.edited_at, c, new_text, dev)?;
    p.shown.patch(c.sid, c.cid, c.mid, new_text, c.ts);
    Some(NetworkEvent::ChannelPeekedChanged(Box::new(PeekedChange {
        server_id: c.sid.to_string(),
        channel_id: c.cid.to_string(),
        message_id: c.mid.to_string(),
        change: PeekedChangeKind::Edited { text: new_text.to_string(), edited_at: c.ts },
    })))
}

/// A live change to a row Dart shows from a peek, verified as a kept row's would be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeekedChange {
    pub(crate) server_id: String,
    pub(crate) channel_id: String,
    pub(crate) message_id: String,
    pub(crate) change: PeekedChangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeekedChangeKind {
    Deleted { at: i64 },
    Edited { text: String, edited_at: i64 },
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
