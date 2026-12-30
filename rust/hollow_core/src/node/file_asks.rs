//! Honest file card states: the asker side of `FileRequest`.
//!
//! A file whose bytes are not on disk used to show a Download button that could
//! silently do nothing: the request went to ONE holder, and a holder that no
//! longer had the bytes said NOTHING, so the asker could not tell "they are
//! offline" from "they deleted it" and the card could not say either.
//!
//! This is the asset rail's [`super::emotes::PendingAsk`] applied to file bytes.
//! Every explicit pull becomes a [`PendingFileAsk`] that OUTLIVES the socket; a
//! holder that cannot serve answers `HavenMessage::FileUnavailable` instead of
//! staying silent and the walk rotates; a `FileUnavailable` from a device THIS ask
//! never asked changes nothing; and every state change is reported as
//! `NetworkEvent::FileAvailability`, so the card says what is happening.
//!
//! ONE holder is asked at a time. Every holder re-encrypts its stream under its
//! own AES key and the receiver kept exactly one `FileHeader` key, so two parallel
//! streams can only fail to decrypt.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::crypto_handler::{online_devices_for, ws_room_for_peer};
use super::types::{HavenMessage, NetworkEvent, Since};
use crate::crdt::server_state::ServerState;

/// Ceiling on outstanding pulls. Overflow evicts the oldest ask, so a burst of
/// undownloaded cards can never grow this without bound.
const MAX_PENDING_FILE_ASKS: usize = 256;

/// Distinct holders asked for one file per connection. After the last miss the
/// file waits for a reconnect, a new peer, or the user asking again.
const MAX_FILE_ASK_CANDIDATES: usize = 4;

/// Files one sweep may act on, bounding both the burst of frames a reconnect
/// can produce and the work the sweep does ON THE EVENT LOOP.
const MAX_FILE_ASKS_PER_SWEEP: usize = 8;

/// How long an ask sits unanswered before the retry sweep rotates it to the next
/// holder; the answering `FileHeader` arrives in seconds even for a large file, so
/// this only has to outlast a round trip. Shortened under `cfg(test)`.
pub(crate) const FILE_ASK_TIMEOUT_SECS: u64 = if cfg!(test) { 1 } else { 15 };

/// Where an ask may look for holders. Read off the file row once, at upsert.
pub(crate) enum FileAskContext {
    /// DM row: the conversation counterparty's MASTER.
    Dm { peer: String },
    /// Channel row: the server room is the candidate pool.
    Channel {
        server_id: String,
        channel_id: String,
    },
}

/// An explicit pull's receipt: when it was last stamped, and whether the person tapped
/// for the file (only a tap refills bytes the media budget took, S10).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FileReceipt {
    pub(crate) at: Instant,
    pub(crate) tapped: bool,
}

impl FileReceipt {
    pub(crate) fn now(tapped: bool) -> Self {
        Self { at: Instant::now(), tapped }
    }
}

/// Explicit-pull receipts by file id.
pub(crate) type FileReceipts = HashMap<String, FileReceipt>;

/// How long a receipt lets an answer past the size cap and the auto-download gate.
pub(crate) const RECEIPT_FRESH: Duration = Duration::from_secs(300);

/// TEST-ONLY: every receipt counts as stale, as after a wait longer than [`RECEIPT_FRESH`].
#[cfg(test)]
pub(crate) static RECEIPTS_STALE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The live receipt for `file_id`, if one was stamped within [`RECEIPT_FRESH`].
pub(crate) fn fresh_receipt(receipts: &FileReceipts, file_id: &str) -> Option<FileReceipt> {
    #[cfg(test)]
    if RECEIPTS_STALE.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    receipts.get(file_id).copied().filter(|r| r.at.elapsed() < RECEIPT_FRESH)
}

/// One outstanding pull for a file's bytes, kept ACROSS reconnects.
pub(crate) struct PendingFileAsk {
    pub(crate) context: FileAskContext,
    /// The row's sender MASTER (resolved). The preferred holder, and the name
    /// the "no longer has this file" state falls back to.
    pub(crate) sender: String,
    /// DEVICE ids asked on THIS connection.
    pub(crate) asked: HashSet<String>,
    /// The ONE outstanding request, as (device, sent at).
    pub(crate) in_flight: Option<(String, Instant)>,
    /// Devices that answered `FileUnavailable` on this connection, with reason.
    pub(crate) negatives: Vec<(String, String)>,
    pub(crate) first_asked_at: Instant,
    /// When this connection last asked: `LongAgo` once a new socket makes the ask due.
    pub(crate) last_asked_at: Since,
    /// The storage-node leg (S6).
    pub(crate) node: NodeAsk,
    /// A tap asked for this file; every dispatch stamps its receipt so (S10).
    pub(crate) tapped: bool,
}

/// The storage-node leg of one ask (storage nodes phase 1, S6). RAM only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NodeLeg {
    /// No leg: no bound ref, or a sweep above the auto-download size.
    Off,
    /// A plan found nothing to run; the card state it leaves, if any.
    NoPlan(Option<&'static str>),
    Ready,
    /// Waiting for a free fill slot: a node-only card, or after the peers came up empty.
    Queued,
    Running,
    Failed { tries: u32, due: Instant, no_space: bool },
    Gone,
    /// A 404 on a young post (S7, D10): the author's upload may not have finished. Retried
    /// with one probe per (author, node) at a time ([`pending_due`]); a tap re-arms it.
    Pending,
    /// The node answers with another key; `generation` is the author's offer generation then.
    Changed { generation: u64 },
    /// The author's node name resolves into a home network here (S9 BUG B): never dialled;
    /// a tap or a new offer (`generation` moves) tries again.
    Home { generation: u64 },
    /// The ref was stripped for good.
    Dead,
}

/// What an ask knows about its node leg.
#[derive(Clone, Debug)]
pub(crate) struct NodeAsk {
    pub(crate) leg: NodeLeg,
    pub(crate) node_only: bool,
    /// Some pull of it was a tap (sticky: a sweep never downgrades it).
    pub(crate) explicit: bool,
    /// The file is our own post (our node), else the author's.
    pub(crate) own: bool,
    /// No slot was free: the peers were asked first, the leg queues if they fail.
    pub(crate) waits_slot: bool,
    pub(crate) fill: Option<super::blob_fill::FillCtx>,
    /// The failed tries before the fill now Running, which the leg itself no longer holds.
    pub(crate) tries: u32,
    /// The generation of the fill now Running (`blob_fill::start_fill`).
    pub(crate) fill_gen: u64,
    /// Local ms until which a 404 reads as "not there yet" (0: never).
    pub(crate) young_until: i64,
    /// Over the send limit: no peer serves it, whoever holds it.
    pub(crate) large: bool,
    /// Our own post on a node we have not set: our node's generation then. The tick clears it
    /// once one is set, and the ask goes again.
    pub(crate) unset: Option<u64>,
    /// When its node last said a young post is not there: the waiting asks take turns.
    pub(crate) probed: Option<Instant>,
}

impl Default for NodeAsk {
    fn default() -> Self {
        NodeAsk {
            leg: NodeLeg::Off, node_only: false, explicit: false, own: false, waits_slot: false, fill: None, tries: 0, fill_gen: 0, young_until: 0,
            large: false, unset: None, probed: None,
        }
    }
}

impl NodeAsk {
    /// Whether we said anything about our node since this ask found none set: a removal too, so
    /// only the store tells whether one is set now.
    fn node_moved_since(&self, sender: &str) -> bool {
        self.unset.is_some_and(|generation| super::blob_fill::node_gen(sender) != generation)
    }
}

/// How long a post is young: its author's upload may still be under way (D10).
pub(crate) const YOUNG_MS: i64 = 7 * 86_400_000;
/// The steps between probes of a node a young post was not on yet, while no device of its
/// author is online and so nothing is being copied there; then hourly.
const PENDING_STEPS_MIN: [u64; 5] = [1, 5, 15, 30, 60];
/// While one is, the wait is this share of the time waited so far: no message says a copy
/// has ended, and a long one should not be asked about as often as a short one.
const PENDING_SHARE: u32 = 8;
const PENDING_WAIT: std::ops::RangeInclusive<Duration> = Duration::from_secs(15)..=Duration::from_secs(3600);

/// When `young_until` ends: the earlier of the card's first store and the signed post
/// time (clamped to now), so a sender's time can only shorten the wait and an old post
/// stored today reads gone at once (F8).
pub(crate) fn young_until(created_at: i64, post_ms: Option<i64>, now_ms: i64) -> i64 {
    let first = created_at_ms(created_at).min(post_ms.unwrap_or(i64::MAX).min(now_ms));
    first.saturating_add(YOUNG_MS)
}

/// The probes of one author's node.
#[derive(Clone, Copy)]
struct Probes {
    step: usize,
    /// When the last one ended; `None` from the start of a turn until the first of it ends.
    ended: Option<Instant>,
    /// Since when a device of the author is online; `None` while none is.
    online: Option<Instant>,
}

type PendingBook = std::sync::Mutex<HashMap<String, Probes>>;

fn pending_book() -> &'static PendingBook {
    static B: std::sync::OnceLock<PendingBook> = std::sync::OnceLock::new();
    B.get_or_init(Default::default)
}

fn step_wait(step: usize) -> Duration {
    Duration::from_secs(60 * PENDING_STEPS_MIN[step.min(PENDING_STEPS_MIN.len() - 1)])
}

/// A young post's node said 404: the author's next probes are the next step.
fn note_pending(author: &str) {
    let mut b = pending_book().lock().unwrap_or_else(|p| p.into_inner());
    let now = Some(Instant::now());
    match b.get_mut(author) {
        Some(Probes { ended: Some(_), .. }) => {}
        Some(p) => {
            p.step += 1;
            p.ended = now;
        }
        None => {
            b.insert(author.to_owned(), Probes { step: 0, ended: now, online: None });
        }
    }
}

/// The probe of `author`'s node ended some other way: the next one waits the same step.
fn pending_probe_ended(author: &str) {
    let mut b = pending_book().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(p) = b.get_mut(author) {
        p.ended.get_or_insert_with(Instant::now);
    }
}

/// Whether a device of `author` other than this one is in a room with us: only that one can
/// be copying the file.
fn author_online(ws_room_peers: &HashMap<String, HashSet<String>>, author: &str, local_device: &str) -> bool {
    online_devices_for(ws_room_peers, author).iter().any(|d| d != local_device)
}

/// How long after its last probe an author's node is asked again. While the author is
/// online the time waited counts from the newest thing that can have changed: they came
/// online, or another of their files was asked for.
fn pending_wait(p: &Probes, ended: Instant, newest_ask: Instant) -> Duration {
    match p.online {
        Some(online) => {
            let waited = ended.saturating_duration_since(online.max(newest_ask));
            (waited / PENDING_SHARE).clamp(*PENDING_WAIT.start(), *PENDING_WAIT.end())
        }
        None => step_wait(p.step),
    }
}

/// Files of one author asked for at once while they wait on its node: as many as load at once.
const PROBES_AT_ONCE: usize = super::blob_fill::FILLS_PER_DEVICE;

/// The asks whose author's probes are due, marked running: at most [`PROBES_AT_ONCE`] per
/// author, those asked about longest ago, so a file that never comes holds back no other.
/// `online` = the author has a device online.
fn pending_due(pending: &HashMap<String, PendingFileAsk>, online: impl Fn(&str) -> bool, now: Instant) -> Vec<String> {
    let mut b = pending_book().lock().unwrap_or_else(|p| p.into_inner());
    b.retain(|author, _| pending.values().any(|a| a.sender == *author && a.node.leg == NodeLeg::Pending));
    let mut out = Vec::new();
    for (author, p) in b.iter_mut() {
        p.online = online(author).then(|| p.online.unwrap_or(now));
        let probing = |a: &&PendingFileAsk| {
            a.sender == *author && a.node.probed.is_some() && matches!(a.node.leg, NodeLeg::Ready | NodeLeg::Running | NodeLeg::Queued)
        };
        let running = pending.values().filter(probing).count();
        // One the person stopped, or that went another way, never says that it ended.
        if running == 0 {
            p.ended.get_or_insert(now);
        }
        let Some(ended) = p.ended else { continue };
        let asks = || pending.iter().filter(|(_, a)| a.sender == *author && a.node.leg == NodeLeg::Pending);
        let Some(newest) = asks().map(|(_, a)| a.first_asked_at).max() else { continue };
        if now < ended + pending_wait(p, ended, newest) {
            continue;
        }
        let mut turn: Vec<_> = asks().collect();
        turn.sort_by_key(|(_, a)| (a.node.probed, a.first_asked_at));
        turn.truncate(PROBES_AT_ONCE.saturating_sub(running));
        if !turn.is_empty() {
            p.ended = None;
            out.extend(turn.into_iter().map(|(f, _)| f.clone()));
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn pending_due_now_for_test(author: &str) {
    if let Some(p) = pending_book().lock().unwrap_or_else(|p| p.into_inner()).get_mut(author) {
        p.step = 0;
        p.ended = Some(Instant::now() - step_wait(0) - Duration::from_secs(1));
    }
}

#[cfg(test)]
pub(crate) fn forget_pending_for_test() {
    pending_book().lock().unwrap_or_else(|p| p.into_inner()).clear();
}

/// What `handle_request_file` read about a pull's node leg, in its one store lease.
#[derive(Clone, Debug)]
pub(crate) struct NodePull {
    /// A bound ref AND (a tap, or a size the auto-download setting takes): R-SN-22.
    pub(crate) leg: bool,
    pub(crate) node_only: bool,
    pub(crate) explicit: bool,
    pub(crate) own: bool,
    pub(crate) fill: super::blob_fill::FillCtx,
    /// See [`NodeAsk::young_until`].
    pub(crate) young_until: i64,
    /// See [`NodeAsk::large`].
    pub(crate) large: bool,
    /// See [`NodeAsk::unset`].
    pub(crate) unset: Option<u64>,
}

enum NodeStep {
    /// The node holds the ask: no peer is asked.
    Hold,
    /// A node-only card with nothing running: say why, ask no peer.
    NodeOnly,
    Peers,
}

/// Whether a storage node fills `file_id` on this device (`us`), or does once a slot is free.
pub(crate) fn node_brings(pending: &HashMap<String, PendingFileAsk>, us: &str, file_id: &str) -> bool {
    super::blob_fill::fills(us, file_id) || pending.get(file_id).is_some_and(|a| a.node.leg == NodeLeg::Queued)
}

fn playing(fill: &super::blob_fill::FillCtx, fid: &str) -> bool {
    super::blob_stream::find(&fill.device, fid).is_some_and(|s| s.playing())
}

/// The node leg goes first; while it runs (or waits for a slot on a node-only card) no peer
/// is asked: one holder at a time.
fn node_step(pending: &mut HashMap<String, PendingFileAsk>, file_id: &str, now: Instant) -> NodeStep {
    let Some(ask) = pending.get_mut(file_id) else { return NodeStep::Hold };
    let sender = ask.sender.clone();
    let n = &mut ask.node;
    if let NodeLeg::Changed { generation } | NodeLeg::Home { generation } = n.leg
        && super::blob_fill::node_gen(&sender) != generation
    {
        n.leg = NodeLeg::Ready;
    }
    let due = match n.leg {
        NodeLeg::Ready => true,
        // Every caller has cleared or skipped an ask with a peer in flight (R2 c).
        NodeLeg::Failed { tries, due, .. } => tries < super::blob_fill::MAX_TRIES && due <= now,
        _ => false,
    };
    if due {
        match n.fill.clone() {
            Some(fill) if super::blob_fill::available_for(&fill.device) => {
                if let Some(until) = super::blob_fill::author_down(&sender) {
                    // A node already known down: no request, the peers now.
                    let (tries, no_space) = match n.leg {
                        NodeLeg::Failed { tries, no_space, .. } => (tries, no_space),
                        _ => (0, false),
                    };
                    n.leg = NodeLeg::Failed { tries, due: until, no_space };
                } else if let Some(generation) = super::blob_fill::start_fill(&fill, file_id, playing(&fill, file_id)) {
                    n.fill_gen = generation;
                    n.tries = match n.leg {
                        NodeLeg::Failed { tries, .. } => tries,
                        _ => 0,
                    };
                    n.leg = NodeLeg::Running;
                    n.waits_slot = false;
                    return NodeStep::Hold;
                } else if n.node_only {
                    n.leg = NodeLeg::Queued;
                } else {
                    n.waits_slot = true;
                }
            }
            _ => n.leg = NodeLeg::Off,
        }
    }
    match n.leg {
        NodeLeg::Running | NodeLeg::Queued => NodeStep::Hold,
        _ if n.node_only => NodeStep::NodeOnly,
        _ => NodeStep::Peers,
    }
}

impl PendingFileAsk {
    /// Whether `device` is ours and this is another member's channel file. Our own devices are
    /// asked for one after every member: they neither use up [`MAX_FILE_ASK_CANDIDATES`] nor
    /// say, by having no copy, that the file is gone.
    fn last_resort(&self, device: &str, local_master: &str) -> bool {
        use super::resolver::same_identity;
        matches!(self.context, FileAskContext::Channel { .. })
            && same_identity(device, local_master)
            && !same_identity(&self.sender, local_master)
    }

    /// Whether as many holders were asked as one connection allows.
    fn budget_spent(&self, local_master: &str) -> bool {
        self.asked.iter().filter(|dev| !self.last_resort(dev, local_master)).count() >= MAX_FILE_ASK_CANDIDATES
    }

    /// The answers "I do not have it" that say something about the file: see [`Self::last_resort`].
    fn denials(&self, local_master: &str) -> Vec<&(String, String)> {
        self.negatives.iter().filter(|(dev, _)| !self.last_resort(dev, local_master)).collect()
    }

    /// The state to report when the walk has nobody left to ask: a walk that
    /// heard at least one "I do not have it" is a dead end (`gone`); one that
    /// simply found nobody reachable is still waiting.
    fn dead_end(&self, local_master: &str) -> (&'static str, String) {
        let node = self.node_state(local_master);
        match node {
            Some("gone") if self.denials(local_master).is_empty() && !self.node.node_only => {}
            Some(state) => return (state, self.sender.clone()),
            None => {}
        }
        self.peer_dead_end(local_master)
    }

    #[cfg(test)]
    pub(crate) fn dead_end_for_test(&self) -> (&'static str, String) {
        self.dead_end("")
    }

    /// What the node leg says when nothing else is running, named by the AUTHOR (whose node
    /// it is). `Some("gone")` is resolved by `dead_end`.
    fn node_state(&self, local_master: &str) -> Option<&'static str> {
        let own = self.node.own;
        let denied = !self.denials(local_master).is_empty();
        let pick = |mine: &'static str, theirs: &'static str| Some(if own { mine } else { theirs });
        match &self.node.leg {
            // Peers can still bring a smaller one, so it reads as they say until one denies it.
            NodeLeg::Off | NodeLeg::NoPlan(_)
                if self.node.unset.is_some() && (self.node.large || denied) =>
            {
                Some("own_node_unset")
            }
            NodeLeg::Off | NodeLeg::Ready | NodeLeg::Running | NodeLeg::Queued => None,
            NodeLeg::NoPlan(note) => *note,
            NodeLeg::Gone if self.node.node_only => pick("own_node_gone", "node_gone"),
            NodeLeg::Gone if denied => pick("own_node_gone", "node_gone"),
            NodeLeg::Gone => Some("gone"),
            // A card peers can still fill reads as the peers say while nobody denied it.
            NodeLeg::Pending if self.node.node_only || denied => pick("own_node_pending", "node_pending"),
            NodeLeg::Pending => Some("gone"),
            NodeLeg::Failed { no_space: true, .. } => Some("no_space"),
            NodeLeg::Failed { tries, .. } if *tries >= super::blob_fill::MAX_TRIES => {
                pick("own_node_unreachable", "node_unreachable")
            }
            NodeLeg::Failed { .. } => pick("own_node_waiting", "node_waiting"),
            NodeLeg::Changed { .. } => pick("own_node_changed", "node_changed"),
            // Our own node is dialled wherever it resolves, so only a friend's reads so.
            NodeLeg::Home { .. } => pick("own_node_unreachable", "node_home"),
            NodeLeg::Dead => Some("broken"),
        }
    }

    fn peer_dead_end(&self, local_master: &str) -> (&'static str, String) {
        let negatives = self.denials(local_master);
        if negatives.is_empty() {
            return match &self.context {
                FileAskContext::Dm { peer } => ("waiting", super::resolver::resolve(peer)),
                FileAskContext::Channel { .. } => ("waiting", String::new()),
            };
        }
        // Name the SENDER when one of its devices answered (that is the name
        // the card wants), otherwise the peer that answered most recently.
        let from_sender = negatives
            .iter()
            .any(|(dev, _)| super::resolver::resolve(dev) == self.sender);
        let who = if from_sender {
            self.sender.clone()
        } else {
            negatives
                .last()
                .map(|(dev, _)| super::resolver::resolve(dev))
                .unwrap_or_default()
        };
        ("gone", who)
    }
}

/// Every holder this ask could still try, best first and otherwise in ascending
/// device-id order so the walk is reproducible. Each entry carries the room the
/// send must go out through: a targeted send routes to its DETERMINISTIC room.
fn ask_candidates(
    ask: &PendingFileAsk,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    local_device: &str,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    match &ask.context {
        FileAskContext::Dm { peer } => {
            // Sends target a DEVICE; the row names a MASTER.
            let mut devices = online_devices_for(ws_room_peers, peer);
            devices.sort();
            for dev in devices {
                if let Some(room) = ws_room_for_peer(ws_room_peers, &dev) {
                    out.push((dev, room));
                }
            }
            // Our own siblings were fanned the same bytes at send time.
            let mut siblings = online_devices_for(ws_room_peers, local_master);
            siblings.sort();
            for dev in siblings {
                if dev == local_device {
                    continue;
                }
                if let Some(room) = ws_room_for_peer(ws_room_peers, &dev) {
                    out.push((dev, room));
                }
            }
        }
        FileAskContext::Channel {
            server_id,
            channel_id,
        } => {
            let of_identity = |identity: &str| {
                let mut devices = online_devices_for(ws_room_peers, identity);
                devices.sort();
                devices.into_iter().filter_map(|dev| {
                    let in_server_room = ws_room_peers.get(server_id).is_some_and(|peers| peers.contains(&dev));
                    let room = if in_server_room { Some(server_id.clone()) } else { ws_room_for_peer(ws_room_peers, &dev) };
                    room.map(|room| (dev, room))
                })
            };
            // The sender first: the one holder we know had the bytes.
            out.extend(of_identity(&ask.sender));
            // Then every other member that may LEGITIMATELY hold the bytes: full
            // replication put a copy on everyone the channel ladder allows.
            if let Some(state) = server_states.get(server_id) {
                for dev in super::file_handler::channel_holder_candidates(
                    state,
                    channel_id,
                    ws_room_peers,
                    local_master,
                ) {
                    out.push((dev, server_id.clone()));
                }
            }
            // Our own last: once the post is deleted, no member gives its file to another.
            out.extend(of_identity(local_master));
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    out.retain(|(dev, _)| {
        dev != local_master
            && dev != local_device
            && !ask.asked.contains(dev)
            && seen.insert(dev.clone())
    });
    out
}

/// The files a sweep will actually act on: longest-unanswered first, capped at
/// [`MAX_FILE_ASKS_PER_SWEEP`] so a backlog drains over several passes.
fn sweep_order(pending: &HashMap<String, PendingFileAsk>, mut ids: Vec<String>) -> Vec<String> {
    ids.sort_by_key(|f| pending.get(f).map(|a| a.last_asked_at));
    ids.truncate(MAX_FILE_ASKS_PER_SWEEP);
    ids
}

/// Drop the oldest asks once the table is full.
fn evict_overflow(pending: &mut HashMap<String, PendingFileAsk>) {
    while pending.len() > MAX_PENDING_FILE_ASKS {
        let Some(oldest) = pending
            .iter()
            .min_by_key(|(_, a)| a.first_asked_at)
            .map(|(f, _)| f.clone())
        else {
            return;
        };
        if let Some(ask) = pending.remove(&oldest)
            && let Some(fill) = ask.node.fill
        {
            super::blob_fill::cancel(&fill.device, &oldest);
        }
    }
}

/// Ask ONE holder, and tell the card who is being asked.
#[allow(clippy::too_many_arguments)]
async fn dispatch_one(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    file_id: &str,
    device: &str,
    room: &str,
) {
    // CRITICAL, and the load-bearing line of this module: the explicit-pull receipt
    // is CLEARED on `WsEvent::SessionLost` and CONSUMED at header time, so a retry
    // that does not re-stamp it has its own answer refused by the auto-download
    // gate. Same for the decline pin: a declined push is what a manual pull is for.
    let tapped = pending.get(file_id).is_some_and(|a| a.tapped);
    requested_file_receipts.insert(file_id.to_string(), FileReceipt::now(tapped));
    declined_file_ids.lift(file_id);

    super::olm_lane::carry(
        ws_cmd_tx,
        device,
        Some(room),
        &HavenMessage::FileRequest {
            file_id: file_id.to_string(),
            chunks: Vec::new(),
            offset: 0,
        },
        super::olm_lane::NoSession::Queue,
    );
    hollow_log!("[HOLLOW-FILE] Asking {device} for {file_id} in {room}");

    let now = Instant::now();
    if let Some(ask) = pending.get_mut(file_id) {
        ask.asked.insert(device.to_string());
        ask.in_flight = Some((device.to_string(), now));
        ask.last_asked_at = Since::At(now);
    }
    let _ = event_tx
        .send(NetworkEvent::FileAvailability {
            file_id: file_id.to_string(),
            state: "requesting".to_string(),
            peer_id: super::resolver::resolve(device),
        })
        .await;
}

/// Move one ask to its next holder. `announce_dead_end` is false for the
/// roster-driven retries, which run over every pending ask and must stay silent
/// about the ones they cannot help.
///
/// Boxed: the swarm's retry arms await it inline, and a Windows debug worker's 2 MiB stack
/// holds the event loop's largest arm.
#[allow(clippy::too_many_arguments)]
fn advance<'a>(
    ws_cmd_tx: &'a mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &'a HashMap<String, HashSet<String>>,
    server_states: &'a HashMap<String, ServerState>,
    event_tx: &'a mpsc::Sender<NetworkEvent>,
    pending: &'a mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &'a mut FileReceipts,
    declined_file_ids: &'a mut super::file_handler::DeclinedFiles,
    file_id: &'a str,
    prefer: Option<&'a str>,
    local_master: &'a str,
    local_device: &'a str,
    announce_dead_end: bool,
) -> super::swarm::BoxedStep<'a> {
    Box::pin(advance_inner(
        ws_cmd_tx, ws_room_peers, server_states, event_tx, pending, requested_file_receipts, declined_file_ids,
        file_id, prefer, local_master, local_device, announce_dead_end,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn advance_inner(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    file_id: &str,
    prefer: Option<&str>,
    local_master: &str,
    local_device: &str,
    announce_dead_end: bool,
) {
    match node_step(pending, file_id, Instant::now()) {
        NodeStep::Hold => return,
        NodeStep::NodeOnly => {
            if announce_dead_end
                && let Some(ask) = pending.get(file_id)
                && let Some(state) = ask.node_state(local_master)
            {
                let _ = event_tx
                    .send(NetworkEvent::FileAvailability {
                        file_id: file_id.to_string(),
                        state: state.to_string(),
                        peer_id: ask.sender.clone(),
                    })
                    .await;
            }
            return;
        }
        NodeStep::Peers => {}
    }
    let (picked, dead_end) = {
        let Some(ask) = pending.get(file_id) else {
            return;
        };
        let mut candidates = ask_candidates(ask, ws_room_peers, server_states, local_master, local_device);
        if ask.budget_spent(local_master) {
            candidates.retain(|(dev, _)| ask.last_resort(dev, local_master));
        }
        let picked = prefer
            .and_then(|p| candidates.iter().find(|(dev, _)| dev == p))
            .or_else(|| candidates.first())
            .cloned();
        let dead_end = ask.dead_end(local_master);
        (picked, dead_end)
    };
    match picked {
        Some((device, room)) => {
            dispatch_one(
                ws_cmd_tx,
                event_tx,
                pending,
                requested_file_receipts,
                declined_file_ids,
                file_id,
                &device,
                &room,
            )
            .await;
        }
        None if pending.get(file_id).is_some_and(|a| a.node.waits_slot && a.node.leg == NodeLeg::Ready) => {
            // The peers came up empty while no fill slot was free: the leg waits for one.
            if let Some(ask) = pending.get_mut(file_id) {
                ask.node.leg = NodeLeg::Queued;
            }
        }
        None if announce_dead_end => {
            let (state, who) = dead_end;
            let _ = event_tx
                .send(NetworkEvent::FileAvailability {
                    file_id: file_id.to_string(),
                    state: state.to_string(),
                    peer_id: who,
                })
                .await;
        }
        None => {}
    }
}

/// `NodeCommand::RequestFile` for a file we hold a ROW for: upsert the pending ask
/// and dispatch it. A young in-flight request is left alone (this is the dedup for
/// Dart's liberal sweeps); a SETTLED ask is the user asking again, so it restarts.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn upsert_and_advance(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    file_id: &str,
    context: FileAskContext,
    sender: String,
    prefer: Option<&str>,
    local_master: &str,
    local_device: &str,
    node: Option<NodePull>,
    tapped: bool,
) {
    let now = Instant::now();
    match pending.get_mut(file_id) {
        Some(ask) => {
            ask.tapped |= tapped;
            if let Some(pull) = node.as_ref() {
                refresh_node(&mut ask.node, pull);
            }
            if ask
                .in_flight
                .as_ref()
                .is_some_and(|(_, at)| now.duration_since(*at) < Duration::from_secs(FILE_ASK_TIMEOUT_SECS))
            {
                return;
            }
            ask.in_flight = None;
            ask.context = context;
            ask.sender = sender;
            let exhausted = !ask.negatives.is_empty()
                || ask_candidates(ask, ws_room_peers, server_states, local_master, local_device)
                    .is_empty();
            if exhausted {
                ask.asked.clear();
                ask.negatives.clear();
            }
        }
        None => {
            pending.insert(
                file_id.to_string(),
                PendingFileAsk {
                    context,
                    sender,
                    asked: HashSet::new(),
                    in_flight: None,
                    negatives: Vec::new(),
                    first_asked_at: now,
                    last_asked_at: Since::At(now),
                    node: node.as_ref().map(new_node).unwrap_or_default(),
                    tapped,
                },
            );
            evict_overflow(pending);
        }
    }
    advance(
        ws_cmd_tx,
        ws_room_peers,
        server_states,
        event_tx,
        pending,
        requested_file_receipts,
        declined_file_ids,
        file_id,
        prefer,
        local_master,
        local_device,
        true,
    )
    .await;
}

fn new_node(pull: &NodePull) -> NodeAsk {
    NodeAsk {
        leg: if pull.leg { NodeLeg::Ready } else { NodeLeg::Off },
        node_only: pull.node_only,
        explicit: pull.explicit,
        own: pull.own,
        waits_slot: false,
        fill: Some(pull.fill.clone()),
        tries: 0,
        fill_gen: 0,
        young_until: pull.young_until,
        large: pull.large,
        unset: pull.unset,
        probed: None,
    }
}

/// A new pull of a file already asked for. Only a TAP restarts a leg that backed off, found
/// nothing or was stopped (a sweep leaves it, so a dead node is not probed on every DM
/// sync); a stripped ref never restarts.
fn refresh_node(n: &mut NodeAsk, pull: &NodePull) {
    n.explicit |= pull.explicit;
    n.node_only |= pull.node_only;
    n.own = pull.own;
    n.fill = Some(pull.fill.clone());
    n.young_until = pull.young_until;
    n.large = pull.large;
    n.unset = pull.unset;
    if !pull.leg {
        return;
    }
    let restart = match n.leg {
        NodeLeg::Off => true,
        NodeLeg::Failed { .. } | NodeLeg::Gone | NodeLeg::Pending | NodeLeg::NoPlan(_) | NodeLeg::Changed { .. } | NodeLeg::Home { .. } => {
            pull.explicit
        }
        NodeLeg::Ready | NodeLeg::Queued | NodeLeg::Running | NodeLeg::Dead => false,
    };
    if restart {
        n.leg = NodeLeg::Ready;
    }
}

/// `files.created_at` is written in MILLISECONDS by every send and receive path.
/// Normalise anyway: a value below the year-2001 millisecond mark can only be a
/// seconds stamp from an older row, and a comparison in the wrong unit never fires.
fn created_at_ms(created_at: i64) -> i64 {
    if created_at < 100_000_000_000 {
        created_at.saturating_mul(1000)
    } else {
        created_at
    }
}

/// Whether OUR OWN row for `file_id` is genuinely past the server's retention
/// window. The gate on the one store write a remote answer can cause: a member
/// cannot expire someone else's file, because our own settings and row must agree.
fn retention_expired_locally(
    file_id: &str,
    server_states: &HashMap<String, ServerState>,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return false;
    };
    let Ok(Some(meta)) = store.get_file_metadata(file_id) else {
        return false;
    };
    // DM files have no retention policy to be past.
    if meta.context_type != "channel" {
        return false;
    }
    let Some(server_id) = meta.context_id.split(':').next() else {
        return false;
    };
    let Some(state) = server_states.get(server_id) else {
        return false;
    };
    let policy = crate::vault::adaptive::retention_for_tier(
        crate::vault::content_store::StorageTier::Standard,
        &state.settings,
    );
    let Some(days) = crate::vault::adaptive::parse_retention_days(&policy) else {
        return false; // permanent
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    created_at_ms(meta.created_at) < now_ms - (days as i64) * 86_400_000
}

/// Inbound `HavenMessage::FileUnavailable`: a holder we asked cannot serve.
///
/// The asked-set check is a HARD DROP, not a log line: a device this ask never
/// asked can neither steer the walk nor delete the ask.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_file_unavailable(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    peer_str: &str,
    file_id: String,
    reason: String,
    local_master: &str,
    local_device: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let Some(ask) = pending.get_mut(&file_id) else {
        return;
    };
    if !ask.asked.contains(peer_str) {
        return;
    }
    // Anything that is not the expiry claim is a plain miss.
    let reason = if reason == "expired" { "expired" } else { "gone" };
    ask.negatives.push((peer_str.to_string(), reason.to_string()));
    ask.in_flight = None;
    hollow_log!("[HOLLOW-FILE] {peer_str} cannot serve {file_id} ({reason})");

    if reason == "expired"
        && retention_expired_locally(&file_id, server_states, db_path, db_passphrase)
    {
        // Verified against OUR OWN settings and OUR OWN row: the retention
        // sweep would have marked this at its next tick anyway. A second store
        // open, and only on this rare verified path.
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
        if let Ok(cs) =
            crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir)
        {
            let _ = cs.mark_file_expired(&file_id, now_secs);
        }
        pending.remove(&file_id);
        let _ = event_tx
            .send(NetworkEvent::FileAvailability {
                file_id,
                state: "expired".to_string(),
                peer_id: super::resolver::resolve(peer_str),
            })
            .await;
        return;
    }

    // Not expired (or not ours to believe): rotate to the next holder.
    advance(
        ws_cmd_tx,
        ws_room_peers,
        server_states,
        event_tx,
        pending,
        requested_file_receipts,
        declined_file_ids,
        &file_id,
        None,
        local_master,
        local_device,
        true,
    )
    .await;
}

/// A holder appeared in a room (`WsEvent::PeerJoined`): ask it for anything
/// still pending that it could plausibly hold.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn retry_asks_for_peer(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    room: &str,
    peer_id: &str,
    local_master: &str,
    local_device: &str,
) {
    if pending.is_empty() || peer_id == local_device || peer_id == local_master {
        return;
    }
    let joiner_master = super::resolver::resolve(peer_id);
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, a)| {
            a.in_flight.is_none()
                && (!a.budget_spent(local_master) || a.last_resort(peer_id, local_master))
                && !a.asked.contains(peer_id)
        })
        .filter(|(_, a)| match &a.context {
            // Either the counterparty came back, or one of our own siblings did.
            FileAskContext::Dm { peer } => {
                super::resolver::resolve(peer) == joiner_master || joiner_master == local_master
            }
            FileAskContext::Channel { server_id, .. } => server_id == room,
        })
        .map(|(f, _)| f.clone())
        .collect();
    if ids.is_empty() {
        return;
    }
    for file_id in sweep_order(pending, ids) {
        advance(
            ws_cmd_tx,
            ws_room_peers,
            server_states,
            event_tx,
            pending,
            requested_file_receipts,
            declined_file_ids,
            &file_id,
            Some(peer_id),
            local_master,
            local_device,
            false,
        )
        .await;
    }
}

/// The relay's authoritative roster for a room landed (`WsEvent::RoomMembers`).
/// This is what closes the boot-ordering race: after a reconnect the ask table
/// is full of entries whose holders were unreachable on the old socket, and
/// this is the first moment anybody is known to be reachable again.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn retry_asks_in_room(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    room: &str,
    local_master: &str,
    local_device: &str,
) {
    if pending.is_empty() {
        return;
    }
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, a)| a.in_flight.is_none() && !a.budget_spent(local_master))
        .filter(|(_, a)| match &a.context {
            FileAskContext::Dm { .. } => true,
            FileAskContext::Channel { server_id, .. } => server_id == room,
        })
        .filter(|(_, a)| {
            !ask_candidates(a, ws_room_peers, server_states, local_master, local_device).is_empty()
        })
        .map(|(f, _)| f.clone())
        .collect();
    if ids.is_empty() {
        return;
    }
    for file_id in sweep_order(pending, ids) {
        advance(
            ws_cmd_tx,
            ws_room_peers,
            server_states,
            event_tx,
            pending,
            requested_file_receipts,
            declined_file_ids,
            &file_id,
            None,
            local_master,
            local_device,
            false,
        )
        .await;
    }
}

/// Retry sweep: an ask that has gone quiet is a silent miss (a client predating
/// `FileUnavailable`, a row the holder never had, a dropped frame). Rotate it, and
/// when there is nobody left say so. Opens the store at most ONCE, and only when
/// something is actually stale.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn retry_stale_asks(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    local_master: &str,
    local_device: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if pending.is_empty() {
        return;
    }
    let now = Instant::now();
    let stale: Vec<String> = pending
        .iter()
        .filter(|(_, a)| {
            a.in_flight.as_ref().is_some_and(|(_, at)| {
                now.duration_since(*at) >= Duration::from_secs(FILE_ASK_TIMEOUT_SECS)
            })
        })
        .map(|(f, _)| f.clone())
        .collect();
    // Node legs whose backoff ran out, while no peer is in flight (R2 c).
    let due: Vec<String> = pending
        .iter()
        .filter(|(_, a)| {
            a.in_flight.is_none()
                && matches!(a.node.leg, NodeLeg::Failed { tries, due, .. } if tries < super::blob_fill::MAX_TRIES && due <= now)
        })
        .map(|(f, _)| f.clone())
        .collect();
    let mut due = due;
    for f in pending_due(pending, |author| author_online(ws_room_peers, author, local_device), now) {
        if let Some(a) = pending.get_mut(&f) {
            a.node.leg = NodeLeg::Ready;
        }
        due.push(f);
    }
    for file_id in sweep_order(pending, due) {
        advance(
            ws_cmd_tx,
            ws_room_peers,
            server_states,
            event_tx,
            pending,
            requested_file_receipts,
            declined_file_ids,
            &file_id,
            None,
            local_master,
            local_device,
            false,
        )
        .await;
    }
    for file_id in rearm_node_legs(pending, local_master, db_path, db_passphrase) {
        advance(
            ws_cmd_tx, ws_room_peers, server_states, event_tx, pending, requested_file_receipts,
            declined_file_ids, &file_id, None, local_master, local_device, true,
        )
        .await;
        // What `advance` leaves unsaid would keep the old reason on the card.
        let unsaid = pending.get(&file_id).filter(|a| a.in_flight.is_none()).and_then(|a| match a.node.leg {
            NodeLeg::Queued => Some(("requesting", a.sender.clone())),
            NodeLeg::Off if a.node.node_only => Some(a.dead_end(local_master)),
            _ => None,
        });
        if let Some((state, peer_id)) = unsaid {
            let _ = event_tx.send(NetworkEvent::FileAvailability { file_id, state: state.to_string(), peer_id }).await;
        }
    }
    if stale.is_empty() {
        return;
    }
    let stale = sweep_order(pending, stale);
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return;
    };
    let mut ready: Vec<String> = Vec::new();
    for file_id in stale {
        // The bytes may have landed by another route (a push, a sibling
        // backfill) — retire the ask instead of rotating it.
        let complete = store
            .get_file_metadata(&file_id)
            .ok()
            .flatten()
            .is_some_and(|m| m.completed_at.is_some());
        if complete {
            pending.remove(&file_id);
            continue;
        }
        ready.push(file_id);
    }
    drop(store);
    for file_id in ready {
        if let Some(ask) = pending.get_mut(&file_id) {
            ask.in_flight = None;
        }
        advance(
            ws_cmd_tx,
            ws_room_peers,
            server_states,
            event_tx,
            pending,
            requested_file_receipts,
            declined_file_ids,
            &file_id,
            None,
            local_master,
            local_device,
            true,
        )
        .await;
    }
}

/// Re-arms the settled asks whose node leg may go again, and names them: our storage node was
/// set since they found none, or the ref of a file a tap asked for landed since (R-SN-22: never
/// of one only a sweep asked for).
fn rearm_node_legs(pending: &mut HashMap<String, PendingFileAsk>, local_master: &str, db_path: &str, db_passphrase: &str) -> Vec<String> {
    let settled = |a: &PendingFileAsk| a.in_flight.is_none();
    let refless = |a: &PendingFileAsk| {
        a.node.leg == NodeLeg::Off && a.node.explicit && a.node.fill.as_ref().is_some_and(|f| super::blob_fill::available_for(&f.device))
    };
    let mut moved: HashSet<String> =
        pending.iter().filter(|(_, a)| settled(a) && a.node.node_moved_since(&a.sender)).map(|(f, _)| f.clone()).collect();
    if moved.is_empty() && !pending.values().any(|a| settled(a) && refless(a)) {
        return Vec::new();
    }
    // Read before the store: a node set meanwhile moves it again, and the next tick sees it.
    let generation = super::blob_fill::node_gen(local_master);
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return Vec::new() };
    if !moved.is_empty() && super::node_offer::own_node(&store, local_master).is_none() {
        // What moved was a removal: the cause stands.
        for f in moved.drain() {
            if let Some(ask) = pending.get_mut(&f) {
                ask.node.unset = Some(generation);
            }
        }
    }
    let landed: HashSet<String> = pending
        .iter()
        .filter(|(f, a)| settled(a) && refless(a) && (a.node.unset.is_none() || moved.contains(*f)))
        .filter(|(f, _)| super::blob_ref::bound_blob(&store, local_master, f).is_some())
        .map(|(f, _)| f.clone())
        .collect();
    drop(store);
    let again = sweep_order(pending, moved.union(&landed).cloned().collect());
    for f in &again {
        if let Some(ask) = pending.get_mut(f) {
            ask.node.unset = None;
            if landed.contains(f) || matches!(ask.node.leg, NodeLeg::NoPlan(_)) {
                ask.node.leg = NodeLeg::Ready;
            }
        }
    }
    again
}

/// A new socket means a fresh set of holders: keep every ask, drop only what the
/// dead connection told us. `last_asked_at` is stamped stale so the next roster
/// snapshot dispatches at once rather than waiting out a dead socket's window.
pub(crate) fn reset_on_disconnect(pending: &mut HashMap<String, PendingFileAsk>) {
    for ask in pending.values_mut() {
        ask.asked.clear();
        ask.negatives.clear();
        ask.in_flight = None;
        ask.last_asked_at = Since::LongAgo;
    }
}

/// The answering `FileHeader` arrived: this ask is over. Dart clears the card's
/// availability state on the progress/complete events that follow.
pub(crate) fn retire(pending: &mut HashMap<String, PendingFileAsk>, file_id: &str) {
    pending.remove(file_id);
}

/// "Stop waiting for this file": drop the queued ask so nothing retries it, and
/// drop its explicit-pull receipt with it.
///
/// The receipt goes on purpose. It is what makes an answering header bypass the
/// size cap and the auto-download gate, and a withdrawn request has no business
/// bypassing either. `declined_file_ids` is deliberately untouched: it records
/// what the auto-download SETTING did to a push, not what the user did to a request.
pub(crate) fn cancel(
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    file_id: &str,
) {
    if let Some(ask) = pending.remove(file_id)
        && let Some(fill) = ask.node.fill
    {
        super::blob_fill::cancel(&fill.device, file_id);
    }
    requested_file_receipts.remove(file_id);
}

/// "Clear downloads": every ask of `file_ids` (all of them: `None`) ends as a cancel does.
pub(crate) fn forget(
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    file_ids: Option<&[String]>,
) {
    let ids: Vec<String> = match file_ids {
        Some(ids) => ids.to_vec(),
        None => pending.keys().chain(requested_file_receipts.keys()).cloned().collect(),
    };
    for fid in ids {
        cancel(pending, requested_file_receipts, &fid);
    }
}

/// `NodeCommand::NodeFillEnded`: a fill finished. Its slot is free (the fill's own book
/// freed it), so the best queued leg of that device starts; then this ask moves on by the
/// outcome: done, its card state, or the peers.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn node_fill_ended(
    ws_cmd_tx: &mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    pending: &mut HashMap<String, PendingFileAsk>,
    requested_file_receipts: &mut FileReceipts,
    declined_file_ids: &mut super::file_handler::DeclinedFiles,
    file_id: &str,
    outcome: super::blob_fill::Outcome,
    generation: u64,
    local_master: &str,
    local_device: &str,
) {
    use super::blob_fill::{NoPlan, Outcome, BACKOFF};
    let mut retire = false;
    let done = matches!(outcome, Outcome::Complete | Outcome::DoneElsewhere | Outcome::NoPlan(NoPlan::DoneAlready));
    // Only the fill this leg runs decides it: a late end of an earlier (cancelled or evicted)
    // fill finds the new ask Queued or Ready, or Running a newer fill of another generation.
    let ours = |a: &PendingFileAsk| a.node.leg == NodeLeg::Running && a.node.fill_gen == generation;
    if let Some(ask) = pending.get_mut(file_id).filter(|a| done || ours(a)) {
        let n = &mut ask.node;
        let tries = n.tries;
        let backoff = |tries: u32| Instant::now() + BACKOFF[(tries.saturating_sub(1) as usize).min(BACKOFF.len() - 1)];
        match outcome {
            Outcome::Complete | Outcome::DoneElsewhere | Outcome::NoPlan(NoPlan::DoneAlready) => retire = true,
            Outcome::Cancelled | Outcome::Stopped => n.leg = NodeLeg::NoPlan(None),
            Outcome::Ref | Outcome::NoPlan(NoPlan::Dead) => n.leg = NodeLeg::Dead,
            Outcome::Gone if super::types::now_ms() < n.young_until => {
                n.leg = NodeLeg::Pending;
                n.probed = Some(Instant::now());
                note_pending(&ask.sender);
            }
            Outcome::Gone => n.leg = NodeLeg::Gone,
            Outcome::Changed | Outcome::NoPlan(NoPlan::Changed) => {
                n.leg = NodeLeg::Changed { generation: super::blob_fill::node_gen(&ask.sender) };
            }
            Outcome::HomeNetwork => n.leg = NodeLeg::Home { generation: super::blob_fill::node_gen(&ask.sender) },
            Outcome::NoSpace => {
                n.leg = NodeLeg::Failed { tries: tries + 1, due: backoff(tries + 1), no_space: true };
            }
            Outcome::Unreachable | Outcome::Local => {
                let t = tries + 1;
                n.leg = NodeLeg::Failed { tries: t, due: backoff(t), no_space: false };
                let step = BACKOFF[(t.saturating_sub(1) as usize).min(BACKOFF.len() - 1)];
                super::blob_fill::note_backoff(&ask.sender, n.own, step);
            }
            Outcome::NoPlan(NoPlan::Down) => {
                let due = super::blob_fill::author_down(&ask.sender).unwrap_or_else(|| backoff(tries.max(1)));
                n.leg = NodeLeg::Failed { tries, due, no_space: false };
            }
            Outcome::NoPlan(NoPlan::NoOwnNode) => {
                n.unset = Some(super::blob_fill::node_gen(&ask.sender));
                n.leg = NodeLeg::NoPlan(None);
            }
            Outcome::NoPlan(NoPlan::NeedsAccept) => n.leg = NodeLeg::NoPlan(Some("node_offer")),
            Outcome::NoPlan(NoPlan::NoRef) if n.node_only => {
                n.leg = NodeLeg::NoPlan(Some(if n.own { "own_node_waiting" } else { "node_waiting" }));
            }
            Outcome::NoPlan(_) => n.leg = NodeLeg::NoPlan(None),
        }
    }
    let author = pending.get(file_id).map(|a| a.sender.clone());
    if let Some(author) = author.as_deref().filter(|_| !matches!(outcome, Outcome::Gone)) {
        pending_probe_ended(author);
    }
    let mut rearmed = Vec::new();
    if retire {
        // The node has it now: every young ask of that author goes again at once.
        if let Some(author) = pending.get(file_id).map(|a| a.sender.clone()) {
            pending_book().lock().unwrap_or_else(|p| p.into_inner()).remove(&author);
            for (f, a) in pending.iter_mut().filter(|(f, a)| *f != file_id && a.sender == author && a.node.leg == NodeLeg::Pending) {
                a.node.leg = NodeLeg::Ready;
                rearmed.push(f.clone());
            }
        }
        pending.remove(file_id);
        requested_file_receipts.remove(file_id);
    }
    for f in rearmed {
        advance(
            ws_cmd_tx, ws_room_peers, server_states, event_tx, pending, requested_file_receipts,
            declined_file_ids, &f, None, local_master, local_device, true,
        )
        .await;
    }
    // The freed slot goes to the best queued leg: played, then tapped, then oldest.
    let next = pending
        .iter()
        .filter(|(_, a)| a.node.leg == NodeLeg::Queued && a.node.fill.as_ref().is_some_and(|f| f.device == local_device))
        .max_by_key(|(f, a)| {
            let played = a.node.fill.as_ref().is_some_and(|fill| playing(fill, f));
            (played, a.node.explicit, std::cmp::Reverse(a.first_asked_at))
        })
        .map(|(f, _)| f.clone());
    if let Some(next) = next {
        if let Some(a) = pending.get_mut(&next) {
            a.node.leg = NodeLeg::Ready;
        }
        advance(
            ws_cmd_tx, ws_room_peers, server_states, event_tx, pending, requested_file_receipts,
            declined_file_ids, &next, None, local_master, local_device, true,
        )
        .await;
    }
    if !retire && pending.contains_key(file_id) {
        advance(
            ws_cmd_tx, ws_room_peers, server_states, event_tx, pending, requested_file_receipts,
            declined_file_ids, file_id, None, local_master, local_device, true,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A retry asks again for a file whose push was declined anew while the ask waited
    /// (the receipt went with a lost session): it un-declines through `lift`, so the
    /// push's bytes still on their way are known as the push's when the answer comes.
    #[tokio::test]
    async fn a_retry_lifts_a_push_declined_again_while_its_ask_waited() {
        let (ws_cmd_tx, _ws_cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, _event_rx) = mpsc::channel(8);
        let mut pending = HashMap::new();
        let mut receipts = HashMap::new();
        let mut declined = super::super::file_handler::DeclinedFiles::default();
        declined.insert("fid", "alice-dev", Default::default());
        dispatch_one(&ws_cmd_tx, &event_tx, &mut pending, &mut receipts, &mut declined, "fid", "alice-dev", "room").await;
        assert!(!declined.contains("fid") && receipts.contains_key("fid"), "the retry left the push declined");
        assert!(declined.take_lifted("fid", "alice-dev").is_some(), "the retry forgot that the declined push's bytes were still owed");
    }

    /// Our own other devices come after every member for another member's channel file, stand
    /// outside the four asks of one connection, and their having no copy proves nothing.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn our_own_devices_are_asked_last_and_outside_the_budget() {
        let _g = super::super::resolver::test_lock();
        let keys = crate::crdt::testkeys::keys;
        let (me, author) = (keys(1).1, keys(2).1);
        let (mut state, _) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let members: Vec<String> = (2..=7).map(|n| keys(n).1).collect();
        for id in &members {
            let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded { peer_id: id.clone(), display_name: "m".into(), follow: None, ask: None });
            state.apply_op(&op).unwrap();
        }
        // Sorts before every member's id, so only the order of the walk puts it last.
        super::super::resolver::update("0-second", &me);
        let mut there: HashSet<String> = members.iter().cloned().collect();
        there.insert("0-second".into());
        let rooms = HashMap::from([("srv".to_string(), there)]);
        let states = HashMap::from([("srv".to_string(), state)]);
        let ask = |context: FileAskContext, sender: &str| PendingFileAsk {
            context, sender: sender.to_string(), asked: HashSet::new(), in_flight: None, negatives: Vec::new(),
            first_asked_at: Instant::now(), last_asked_at: Since::At(Instant::now()), node: NodeAsk::default(), tapped: false,
        };
        let channel = || FileAskContext::Channel { server_id: "srv".into(), channel_id: "srv-general".into() };
        let walk = |a: &PendingFileAsk| -> Vec<String> { ask_candidates(a, &rooms, &states, &me, "first").into_iter().map(|(dev, _)| dev).collect() };

        let mut a = ask(channel(), &author);
        let all = walk(&a);
        assert_eq!((all.len(), all.first(), all.last().map(String::as_str)), (7, Some(&author), Some("0-second")));
        a.asked.insert("0-second".into());
        a.negatives.push(("0-second".into(), "gone".into()));
        assert_eq!(a.dead_end(&me).0, "waiting", "our own device's miss ended the wait for the members");
        a.asked.extend(members[..3].iter().cloned());
        assert!(!a.budget_spent(&me), "our own device took a member's place");
        a.asked.insert(members[3].clone());
        assert!(a.budget_spent(&me));
        a.negatives.insert(0, (members[3].clone(), "gone".into()));
        assert_eq!(a.dead_end(&me), ("gone", members[3].clone()), "the member who has none is named");

        // Four members were asked and have none. Whatever moves the ask, no fifth is asked;
        // our own device is, unless only a member list came.
        let (ws_tx, _ws_rx) = mpsc::unbounded_channel();
        let (event_tx, _events) = mpsc::channel(32);
        let spent = || {
            let mut a = ask(channel(), &author);
            a.asked = members[..4].iter().cloned().collect();
            a.negatives = members[..4].iter().map(|m| (m.clone(), "gone".to_string())).collect();
            HashMap::from([("fid".to_string(), a)])
        };
        let now_with = |p: &HashMap<String, PendingFileAsk>| p["fid"].in_flight.as_ref().map(|(dev, _)| dev.clone());
        let (mut receipts, mut declined) = (HashMap::new(), super::super::file_handler::DeclinedFiles::default());
        let mut p = spent();
        advance(&ws_tx, &rooms, &states, &event_tx, &mut p, &mut receipts, &mut declined, "fid", None, &me, "first", true).await;
        assert_eq!(now_with(&p).as_deref(), Some("0-second"));
        for (joined, asked) in [("0-second", Some("0-second")), (members[5].as_str(), None)] {
            let mut p = spent();
            retry_asks_for_peer(&ws_tx, &rooms, &states, &event_tx, &mut p, &mut receipts, &mut declined, "srv", joined, &me, "first").await;
            assert_eq!(now_with(&p).as_deref(), asked, "{joined} came into the room");
        }
        let mut p = spent();
        retry_asks_in_room(&ws_tx, &rooms, &states, &event_tx, &mut p, &mut receipts, &mut declined, "srv", &me, "first").await;
        assert_eq!(now_with(&p), None);

        // Our own file: our other device is its sender, as before.
        let mut ours = ask(channel(), &me);
        ours.negatives.push(("0-second".into(), "gone".into()));
        assert_eq!((walk(&ours).first().map(String::as_str), ours.dead_end(&me)), (Some("0-second"), ("gone", me.clone())));
        let dm = ask(FileAskContext::Dm { peer: author.clone() }, &author);
        assert!(!dm.last_resort("0-second", &me), "a DM's walk changed");
    }
}

#[cfg(test)]
mod s7_pending_tests {
    use super::*;

    fn young(author: &str, at: Instant) -> PendingFileAsk {
        PendingFileAsk {
            context: FileAskContext::Dm { peer: author.to_owned() },
            sender: author.to_owned(),
            asked: HashSet::new(),
            in_flight: None,
            negatives: Vec::new(),
            first_asked_at: at,
            last_asked_at: Since::At(at),
            node: NodeAsk { leg: NodeLeg::Pending, node_only: true, explicit: true, ..NodeAsk::default() },
            tapped: false,
        }
    }

    /// A second young post's 404 while its author's probe already waits never brings that
    /// probe forward: one schedule per author, whatever the number of posts.
    #[test]
    fn s7_a_second_404_never_brings_a_waiting_probe_forward() {
        let author = "s7-pending-author";
        forget_pending_for_test();
        let now = Instant::now();
        let pending: HashMap<String, PendingFileAsk> =
            [("a".repeat(64), young(author, now)), ("b".repeat(64), young(author, now))].into_iter().collect();
        note_pending(author);
        note_pending(author);
        let away = |_: &str| false;
        assert!(pending_due(&pending, away, Instant::now()).is_empty(), "the first step's wait still holds");
        assert_eq!(pending_due(&pending, away, Instant::now() + step_wait(0) + Duration::from_secs(1)).len(), 2, "then both are asked for");
        forget_pending_for_test();
    }

    /// Walks the retry tick over `ask` in simulated time until `until`, every probe answered
    /// "not there" at once; when each was sent, in seconds after `t0`.
    fn probes(author: &str, mut pending: HashMap<String, PendingFileAsk>, t0: Instant, online: impl Fn(u64) -> bool, until: u64) -> Vec<(u64, String)> {
        let set = |at: Instant, step: Option<usize>| {
            let mut b = pending_book().lock().unwrap_or_else(|p| p.into_inner());
            let p = b.entry(author.to_owned()).or_insert(Probes { step: 0, ended: None, online: None });
            p.ended = Some(at);
            p.step = step.unwrap_or(p.step + 1);
        };
        set(t0, Some(0));
        let mut out = Vec::new();
        for s in (0..until).step_by(5) {
            let now = t0 + Duration::from_secs(s);
            for f in pending_due(&pending, |_| online(s), now) {
                pending.get_mut(&f).unwrap().node.probed = Some(now);
                set(now, None);
                out.push((s, f));
            }
        }
        out
    }

    /// Our other device asked before the copy to the box had ended: with the device that
    /// copies online, it asks again after an eighth of the time waited so far, so the file
    /// comes soon after the copy ends and a week of waiting stays about 200 small asks.
    #[test]
    fn e16fix2_a_waiting_file_is_asked_for_soon_after_its_copy_ends_while_its_author_is_online() {
        let author = "e16fix2-pending-online";
        let t0 = Instant::now();
        let one = || HashMap::from([("a".repeat(64), young(author, t0))]);
        let week = 7 * 86_400;
        let asked = probes(author, one(), t0, |_| true, week);
        for w in asked.windows(2) {
            let (from, to) = (w[0].0, w[1].0);
            assert!(to - from >= 15, "asked twice within 15 s: {from} {to}");
            assert!(to - from <= (from / 8).clamp(15, 3600) + 5, "a copy that ended at {from} s waited until {to} s");
        }
        assert!(asked[0].0 <= 20, "the first retry came after {} s", asked[0].0);
        assert!(asked.len() < 230, "{} asks in a week", asked.len());
        // Nobody copies while no device of the author is there: the slow steps, as before.
        let slow: Vec<u64> = probes(author, one(), t0, |_| false, 8 * 3600).iter().map(|p| p.0 / 60).collect();
        assert_eq!(slow[..5], [1, 6, 21, 51, 111]);
        // Back after an hour away: asked at once, then again as a fresh copy.
        let back = probes(author, one(), t0, |s| s >= 8 * 3600, 9 * 3600);
        let after: Vec<u64> = back.iter().map(|p| p.0).filter(|s| *s >= 8 * 3600).collect();
        assert!(after[0] <= 8 * 3600 + 15 && after[1] <= after[0] + 20, "after the return: {:?}", &after[..2]);
        forget_pending_for_test();
    }

    /// Our own post waits on our OTHER devices: this one being online copies nothing.
    #[test]
    fn e16fix2_only_another_device_of_the_author_counts_as_online() {
        let rooms = |who: &str| HashMap::from([("room".to_owned(), HashSet::from([who.to_owned()]))]);
        assert!(!author_online(&rooms("e16fix2-me"), "e16fix2-me", "e16fix2-me"));
        assert!(author_online(&rooms("e16fix2-other"), "e16fix2-other", "e16fix2-me"));
        assert!(!author_online(&rooms("e16fix2-other"), "e16fix2-third", "e16fix2-me"));
    }

    /// Ten files wait on one box: each look asks for as many as can load at once, those asked
    /// about longest ago first, and never for more while they are being asked for.
    #[test]
    fn e16fix2_the_files_waiting_on_one_box_are_asked_for_two_at_a_time() {
        let author = "e16fix2-pending-many";
        let t0 = Instant::now();
        let mut pending: HashMap<String, PendingFileAsk> = (0..10u64)
            .map(|i| (format!("{i:0>64}"), young(author, t0 + Duration::from_millis(i))))
            .collect();
        note_pending(author);
        let mut asked: Vec<String> = Vec::new();
        for turn in 1..=5u64 {
            let now = Instant::now() + Duration::from_secs(120 * turn);
            let mut due = pending_due(&pending, |_| true, now);
            due.sort();
            assert_eq!(due.len(), 2, "turn {turn}");
            assert!(due.iter().all(|f| !asked.contains(f)), "asked again before the others had their turn: {due:?}");
            for f in &due {
                let n = &mut pending.get_mut(f).unwrap().node;
                (n.leg, n.probed) = (NodeLeg::Running, Some(now));
            }
            assert!(pending_due(&pending, |_| true, now + Duration::from_secs(3600)).is_empty(), "no more while both run");
            // One ends: one place is free.
            pending.get_mut(&due[0]).unwrap().node.leg = NodeLeg::Pending;
            note_pending(author);
            assert_eq!(pending_due(&pending, |_| true, now + Duration::from_secs(3600)).len(), 1, "turn {turn}");
            pending.get_mut(&due[1]).unwrap().node.leg = NodeLeg::Pending;
            note_pending(author);
            asked.extend(due);
        }
        assert_eq!(asked.len(), 10);
        forget_pending_for_test();
    }

    /// Stopping the downloads a retry started does not end the retries of the author's other
    /// waiting files.
    #[test]
    fn e16fix2_stopping_a_retried_download_leaves_the_other_files_their_turn() {
        let author = "e16fix2-pending-stopped";
        let t0 = Instant::now();
        let mut pending: HashMap<String, PendingFileAsk> = (0..5u64)
            .map(|i| (format!("{i:0>64}"), young(author, t0 + Duration::from_millis(i))))
            .collect();
        note_pending(author);
        let now = Instant::now() + Duration::from_secs(120);
        let due = pending_due(&pending, |_| true, now);
        assert!(!due.is_empty(), "premise");
        for f in &due {
            let n = &mut pending.get_mut(f).unwrap().node;
            (n.leg, n.probed) = (NodeLeg::Running, Some(now));
        }
        for f in &due {
            cancel(&mut pending, &mut HashMap::new(), f);
        }
        // Noticed at the next look, asked for the usual wait after it.
        let _ = pending_due(&pending, |_| true, now + Duration::from_secs(20));
        let next = pending_due(&pending, |_| true, now + Duration::from_secs(3 * 3600));
        assert!(!next.is_empty() && next.iter().all(|f| !due.contains(f)), "nothing asks for the others: {next:?}");
        forget_pending_for_test();
    }

    /// One file whose copy never comes does not keep the author's other files waiting: the
    /// asks take turns, and a new one brings the short waits back.
    #[test]
    fn e16fix2_the_files_waiting_on_one_box_take_turns() {
        let author = "e16fix2-pending-turns";
        let t0 = Instant::now();
        let (stuck, fresh) = ("a".repeat(64), "b".repeat(64));
        let hours = 4 * 3600;
        let mut pending = HashMap::from([(stuck.clone(), young(author, t0))]);
        pending.insert(fresh.clone(), young(author, t0 + Duration::from_secs(hours)));
        pending.get_mut(&stuck).unwrap().node.probed = Some(t0);
        pending.get_mut(&fresh).unwrap().node.probed = Some(t0 + Duration::from_secs(1));
        let asked = probes(author, pending, t0, |_| true, hours + 120);
        let late: Vec<&(u64, String)> = asked.iter().filter(|p| p.0 >= hours).collect();
        assert!(late.len() >= 6, "the new file is asked for often: {}", late.len());
        for w in late.windows(2) {
            assert_ne!(w[0].1, w[1].1, "one file asked for twice in a row while the other waits");
        }
        forget_pending_for_test();
    }
}
