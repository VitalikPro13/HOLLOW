//! Direct messages newest first (0.15.1, `reports/planned/relay-and-sync/DM_HISTORY_PLAN.md`):
//! the DM twin of the channel tail, hole and fill (`channel_asks`, `history_fill`).
//!
//! A conversation this device holds nothing of is asked for its newest page first (a
//! TAIL); what lies below stays a hole in the store (`dm_sync_holes`) that a paced filler
//! walks down, one page per conversation, two conversations at a time. Every
//! newest-first page lands only as the answer to an ask recorded here by nonce, inside
//! that ask, and moves the hole only to rows that landed. The book lives inside the
//! process-wide DM book (`DmChangeAsks::history`), so one lock covers both.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::types::*;
use crate::storage::messages::DmHole;
use crate::storage::MessageStore;

/// Rows a tail asks for.
pub(crate) const TAIL_LIMIT: u16 = 100;
/// Rows of a fill page.
pub(crate) const FILL_LIMIT: u16 = 200;
/// Conversations a sibling FILL ask may name.
pub(crate) const DESC_PER_ASK: usize = 8;
/// Conversations filling at once.
const FILL_CONVOS: usize = 2;
/// Open newest-first asks; full = no ask (a routine ask goes the old way instead).
const ASKS_MAX: usize = 64;
/// Conversations one sibling tail ask takes a page of.
const TAIL_ALL_MAX: usize = 4_096;
/// A tail or fill unanswered this long is silent: its holder is passed over.
const SILENT: Duration = Duration::from_secs(20);
/// A tail-all ask stands this long for its conversations' pages.
const TAIL_ALL_TTL: Duration = Duration::from_secs(2 * 60);
/// A holder short of a conversation (silent, `held_from`, no progress) is skipped this long.
const SHORT_TTL: Duration = Duration::from_secs(30 * 60);
const SHORT_MAX: usize = 64;
/// 0.15.0-interop: devices noted as old apps this session.
const OLD_MAX: usize = 256;
/// Holes are read again this often while any is open, and while none is.
const RESCAN: Duration = Duration::from_secs(5);
fn rescan_idle() -> Duration {
    if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(60) }
}
/// Holes a scan reads.
const HOLES_MAX: usize = 1_024;
/// Holders of one conversation's history noted for its change compare.
const SOURCES_MAX: usize = 8;
/// A first catch-up page offering more rows than this that we do not hold turns the
/// conversation newest first (A2, the channel threshold).
pub(crate) const DM_RETURN_MISSING: u32 = 2_000;
/// Conversations of routine asks counted for A2 at once, and how long a count waits
/// for its first page.
const COUNTED_MAX: usize = 4_096;
const COUNTED_TTL: Duration = Duration::from_secs(120);

fn mobile() -> bool {
    cfg!(any(target_os = "android", target_os = "ios"))
}

/// Between one fill page landing and the next ask of that conversation.
fn fill_gap(mobile: bool) -> Duration {
    match (cfg!(test), mobile) {
        (true, _) => Duration::from_millis(20),
        (false, false) => Duration::from_millis(100),
        (false, true) => Duration::from_millis(500),
    }
}

/// Fill pages' completions are batched: each makes Dart re-read the open pane.
fn flush_gap(mobile: bool) -> Duration {
    match (cfg!(test), mobile) {
        (true, _) => Duration::from_millis(500),
        (false, false) => Duration::from_secs(3),
        (false, true) => Duration::from_secs(5),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AskKind {
    /// The newest page of a conversation we held nothing of.
    Tail,
    /// A sibling's newest page of every conversation we held nothing of: `named` are
    /// those we held, `seen` those a page already came for.
    TailAll { named: HashSet<String>, seen: HashSet<String> },
    /// The page below a hole's top.
    Fill,
    /// 0.15.0-interop: the next page of an old app's ascending walk of a hole.
    Walk,
}

/// One newest-first ask we sent.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) device: String,
    /// Empty for a tail-all.
    pub(crate) convo: String,
    pub(crate) kind: AskKind,
    /// The stretch's floor: rows strictly after it.
    pub(crate) since: i64,
    /// Rows strictly below it; `None` = the newest.
    pub(crate) cursor: Option<(i64, String)>,
    pub(crate) at: Instant,
}

/// A routine catch-up ask counted for A2: what we held of its stretch.
#[derive(Clone, Debug)]
pub(crate) struct Counted {
    pub(crate) device: String,
    pub(crate) convo: String,
    pub(crate) since: i64,
    pub(crate) held: u32,
    /// The read serves rows strictly after `since` (both directions: a sibling's, or a
    /// friend asked by a device with siblings).
    pub(crate) strict: bool,
    /// Asked through a sibling backfill.
    pub(crate) sibling: bool,
    pub(crate) at: Instant,
}

/// One fill ask the tick sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) nonce: u64,
    pub(crate) device: String,
    pub(crate) convo: String,
    pub(crate) since: i64,
    pub(crate) cursor: (i64, String),
    /// Ask through a sibling FILL ask (our own device), else a friend-shaped one.
    pub(crate) sibling: bool,
}

/// A holder whose newest-first page carried rows of a conversation.
#[derive(Debug)]
struct Source {
    device: String,
    sibling: bool,
    parked: bool,
}

/// What the store shows of one conversation for the filler.
#[derive(Default)]
pub(crate) struct DmHistory {
    asks: HashMap<u64, Asked>,
    short: HashMap<(String, String), Instant>,
    old: HashMap<String, Instant>,
    holes: Vec<DmHole>,
    held_convos: Vec<String>,
    scanned_at: Option<Instant>,
    dirty: bool,
    landed_at: HashMap<String, Instant>,
    /// Per conversation, the devices whose newest-first pages carried rows here, whether
    /// each is our own sibling, and whether its compare was parked (see
    /// [`DmHistory::note_source`]).
    sources: HashMap<String, (Vec<Source>, Instant)>,
    done: HashMap<String, (u32, Instant)>,
    counted: HashMap<(u64, String), Counted>,
    /// Devices whose page carried the newest-first echo this session.
    new_apps: HashMap<String, Instant>,
    /// 0.14-interop: devices that answered a fill with no nonce; never asked again this
    /// session (each answer is the conversation from its start).
    deaf: HashMap<String, Instant>,
    /// Devices that echoed a nonce of ours this session: 0.15.0 or later, so a page of
    /// theirs without one is a routine chain's next page, never a 0.14 answer.
    echoed: HashMap<String, Instant>,
}

impl DmHistory {
    /// Record an ask under `nonce`; `false` (nothing recorded) when the set is full.
    pub(crate) fn record(&mut self, nonce: u64, asked: Asked) -> bool {
        // One tail-all per sibling and one tail per device and conversation: a newer ask
        // takes the older one's place (that one may never have left: no Olm session yet).
        match asked.kind {
            AskKind::TailAll { .. } => self.asks.retain(|_, a| !(a.device == asked.device && matches!(a.kind, AskKind::TailAll { .. }))),
            AskKind::Tail => self.asks.retain(|_, a| !(a.device == asked.device && a.convo == asked.convo && a.kind == AskKind::Tail)),
            _ => {}
        }
        if self.asks.len() >= ASKS_MAX {
            return false;
        }
        self.asks.insert(nonce, asked);
        true
    }

    /// Drop the ask under `nonce` (it was never sent).
    pub(crate) fn forget(&mut self, nonce: u64) {
        self.asks.remove(&nonce);
    }

    /// The ask a newest-first page from `device` about `convo` answers, by its nonce. A
    /// tail-all takes one page per conversation it did not name; any other ask closes on
    /// its one page.
    pub(crate) fn take(&mut self, nonce: u64, device: &str, convo: &str) -> Option<Asked> {
        let asked = self.asks.get_mut(&nonce)?;
        if asked.device != device {
            return None;
        }
        if let AskKind::TailAll { named, seen } = &mut asked.kind {
            if named.contains(convo) || seen.contains(convo) || seen.len() >= TAIL_ALL_MAX {
                return None;
            }
            seen.insert(convo.to_string());
            let mut one = asked.clone();
            one.convo = convo.to_string();
            return Some(one);
        }
        if asked.convo != convo || asked.kind == AskKind::Walk {
            return None;
        }
        self.asks.remove(&nonce)
    }

    /// 0.15.0-interop: a page WITHOUT the newest-first echo naming one of our asks is an
    /// old app's ascending answer. Notes the device as old; returns the ask when it was a
    /// fill or a walk of `convo` (its pages then walk the hole the old way).
    pub(crate) fn take_legacy(&mut self, nonce: u64, device: &str, convo: &str, now: Instant) -> Option<Asked> {
        let asked = self.asks.get(&nonce)?;
        if asked.device != device {
            return None;
        }
        let walks = matches!(asked.kind, AskKind::Fill | AskKind::Walk) && asked.convo == convo;
        // A tail-all's named conversations come ascending from every app; an unnamed one
        // coming so is an old app's answer.
        let old = match &asked.kind {
            AskKind::TailAll { named, .. } => !named.contains(convo),
            _ => true,
        };
        if old {
            self.note_old(device, now);
        }
        if !walks {
            return None;
        }
        self.asks.remove(&nonce)
    }

    pub(crate) fn note_old(&mut self, device: &str, now: Instant) {
        if self.old.len() >= OLD_MAX && !self.old.contains_key(device) {
            return;
        }
        self.old.insert(device.to_string(), now);
    }

    pub(crate) fn is_old(&self, device: &str) -> bool {
        self.old.contains_key(device)
    }

    pub(crate) fn note_new(&mut self, device: &str, now: Instant) {
        if self.new_apps.len() >= OLD_MAX && !self.new_apps.contains_key(device) {
            return;
        }
        self.new_apps.insert(device.to_string(), now);
    }

    pub(crate) fn is_new(&self, device: &str) -> bool {
        self.new_apps.contains_key(device)
    }

    pub(crate) fn note_echo(&mut self, device: &str, now: Instant) {
        if self.echoed.len() < OLD_MAX || self.echoed.contains_key(device) {
            self.echoed.insert(device.to_string(), now);
        }
    }

    /// 0.14-interop: a page with NO nonce from `device` about `convo` while a fill or a
    /// walk of it to that device is out, from a device that never echoed a nonce of ours
    /// this session: an app that reads no newest-first ask answered it from the stretch's
    /// start. The ask ends and the device is never asked to fill again this session.
    /// Whether it was such an answer. (A device that echoes nonces sends next pages of a
    /// routine chain without one; with the echo book full nothing is judged deaf.)
    pub(crate) fn take_deaf(&mut self, device: &str, convo: &str, now: Instant) -> bool {
        if self.is_new(device) || self.echoed.contains_key(device) || self.echoed.len() >= OLD_MAX {
            return false;
        }
        let before = self.asks.len();
        self.asks.retain(|_, a| !(a.device == device && a.convo == convo && matches!(a.kind, AskKind::Fill | AskKind::Walk)));
        if self.asks.len() == before {
            return false;
        }
        if self.deaf.len() < OLD_MAX || self.deaf.contains_key(device) {
            self.deaf.insert(device.to_string(), now);
        }
        self.note_old(device, now);
        true
    }

    pub(crate) fn is_deaf(&self, device: &str) -> bool {
        self.deaf.contains_key(device)
    }

    pub(crate) fn mark_short(&mut self, device: &str, convo: &str, now: Instant) {
        if self.short.len() >= SHORT_MAX
            && let Some(oldest) = self.short.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone())
        {
            self.short.remove(&oldest);
        }
        self.short.insert((device.to_string(), convo.to_string()), now);
    }

    fn is_short(&self, device: &str, convo: &str, now: Instant) -> bool {
        self.short.get(&(device.to_string(), convo.to_string())).is_some_and(|at| now.saturating_duration_since(*at) < SHORT_TTL)
    }

    fn in_flight(&self, convo: &str) -> bool {
        self.asks.values().any(|a| a.convo == convo && matches!(a.kind, AskKind::Fill | AskKind::Walk))
    }

    /// Whether a tail of `convo` to `device` is out.
    #[cfg(test)]
    pub(crate) fn tail_out(&self, device: &str, convo: &str) -> bool {
        self.asks.values().any(|a| a.device == device && a.convo == convo && a.kind == AskKind::Tail)
    }

    /// Drop asks past their time: a silent fill or walk marks its holder short of that
    /// conversation. A silent tail only expires: it rides a routine catch-up, often sent
    /// as a socket drops, and passing its holder over would stall that conversation's
    /// fill for [`SHORT_TTL`]; a holder that is really silent goes short on its fill.
    /// Returns what went silent.
    pub(crate) fn sweep(&mut self, now: Instant) -> Vec<(String, String)> {
        let mut silent = Vec::new();
        self.asks.retain(|_, a| {
            let ttl = if matches!(a.kind, AskKind::TailAll { .. }) { TAIL_ALL_TTL } else { SILENT };
            let live = now.saturating_duration_since(a.at) < ttl;
            if !live && matches!(a.kind, AskKind::Fill | AskKind::Walk) {
                silent.push((a.device.clone(), a.convo.clone()));
            }
            live
        });
        for (device, convo) in &silent {
            self.mark_short(device, convo, now);
        }
        self.short.retain(|_, at| now.saturating_duration_since(*at) < SHORT_TTL);
        self.counted.retain(|_, c| now.saturating_duration_since(c.at) < COUNTED_TTL);
        self.sources.retain(|_, (_, at)| now.saturating_duration_since(*at) < SHORT_TTL);
        silent
    }

    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether the tick reads the holes again now.
    pub(crate) fn rescan_due(&self, now: Instant) -> bool {
        match self.scanned_at {
            None => true,
            Some(at) => self.dirty || now.saturating_duration_since(at) >= if self.holes.is_empty() { rescan_idle() } else { RESCAN },
        }
    }

    pub(crate) fn set_holes(&mut self, holes: Vec<DmHole>, held_convos: Vec<String>, now: Instant) {
        self.holes = holes;
        self.held_convos = held_convos;
        self.scanned_at = Some(now);
        self.dirty = false;
    }

    pub(crate) fn held_convos(&self) -> &[String] {
        &self.held_convos
    }

    /// The holes as last read.
    pub(crate) fn holes(&self) -> &[DmHole] {
        &self.holes
    }

    /// Note that a page from `device` carried rows of `convo`, new here or not. Each
    /// holder's copy of a row can lack a change another holds (a card, an edit, a
    /// deletion it missed), and a first ask carries no change digest, so nothing compared
    /// the copies yet.
    pub(crate) fn note_source(&mut self, convo: &str, device: &str, sibling: bool, now: Instant) {
        if self.sources.len() >= HOLES_MAX && !self.sources.contains_key(convo) {
            return;
        }
        let (devices, at) = self.sources.entry(convo.to_string()).or_insert_with(|| (Vec::new(), now));
        *at = now;
        if devices.len() < SOURCES_MAX && !devices.iter().any(|s| s.device == device) {
            devices.push(Source { device: device.to_string(), sibling, parked: false });
        }
    }

    /// While `convo`'s history is whole here: the holders not compared yet, once its rows
    /// came from more than one (one holder's rows are its copy alone; the routine compares
    /// cover it). Kept until the TTL, so a holder whose page comes after the hole closed
    /// is still compared, each once.
    pub(crate) fn take_sources(&mut self, convo: &str) -> Vec<(String, bool)> {
        let Some((devices, _)) = self.sources.get_mut(convo).filter(|(d, _)| d.len() > 1) else { return Vec::new() };
        let mut due = Vec::new();
        for s in devices.iter_mut().filter(|s| !s.parked) {
            s.parked = true;
            due.push((s.device.clone(), s.sibling));
        }
        due
    }

    pub(crate) fn landed(&mut self, convo: &str, now: Instant) {
        self.landed_at.insert(convo.to_string(), now);
        if self.landed_at.len() > HOLES_MAX {
            self.landed_at.retain(|_, at| now.saturating_duration_since(*at) < SHORT_TTL);
        }
    }

    /// Count a fill page's new rows toward its conversation's batched completion.
    pub(crate) fn note_done(&mut self, convo: &str, rows: u32, now: Instant) {
        let e = self.done.entry(convo.to_string()).or_insert((0, now));
        e.0 = e.0.saturating_add(rows);
    }

    /// Completions whose batch is due, or every one once its conversation's fill ended.
    pub(crate) fn due_done(&mut self, now: Instant, mobile: bool) -> Vec<(String, u32)> {
        let holes: HashSet<&str> = self.holes.iter().map(|h| h.convo.as_str()).collect();
        let mut out = Vec::new();
        self.done.retain(|convo, (n, at)| {
            let due = now.saturating_duration_since(*at) >= flush_gap(mobile) || !holes.contains(convo.as_str());
            if due {
                out.push((convo.clone(), *n));
            }
            !due
        });
        out
    }

    /// The fill asks to send now, recorded under nonces `nonce` mints: per open hole with
    /// no ask out, after its page gap, at most [`FILL_CONVOS`] in flight; the holder is
    /// the first of `holders(convo)` (our siblings first) not short of it, an app this
    /// session found new before an old one.
    pub(crate) fn plan(
        &mut self,
        now: Instant,
        mobile: bool,
        holders: &dyn Fn(&str) -> Vec<(String, bool)>,
        nonce: &mut dyn FnMut() -> u64,
        friend_room: &mut dyn FnMut(&str) -> bool,
    ) -> Vec<Plan> {
        let mut flying = self.asks.values().filter(|a| matches!(a.kind, AskKind::Fill | AskKind::Walk)).map(|a| a.convo.clone()).collect::<HashSet<_>>().len();
        let mut out = Vec::new();
        let holes = self.holes.clone();
        for hole in holes {
            if flying >= FILL_CONVOS {
                break;
            }
            if self.in_flight(&hole.convo) || self.landed_at.get(&hole.convo).is_some_and(|at| now.saturating_duration_since(*at) < fill_gap(mobile)) {
                continue;
            }
            // 0.15.0-interop: an old app answers a probe with the whole conversation from
            // its start, page after page; a probe only asks apps that read the cursor.
            let passed_over = |d: &str| self.is_short(d, &hole.convo, now) || self.is_deaf(d) || (hole.probe && self.is_old(d));
            let mut candidates: Vec<(String, bool)> = holders(&hole.convo).into_iter().filter(|(d, _)| !passed_over(d)).collect();
            // An app that reads these asks first (plan L2), our own siblings next. A
            // friend's device takes a fill ask only while its identity's page window has
            // room (HOL-SEC-259): else the hole waits for the window, never cut.
            candidates.sort_by_key(|(d, sibling)| (self.is_old(d), !*sibling));
            let Some((device, sibling)) = candidates.into_iter().find(|(d, sibling)| *sibling || friend_room(d)) else { continue };
            let n = nonce();
            let cursor = (hole.below, hole.below_mid.clone());
            let since = hole.all_from.saturating_sub(1);
            let asked = Asked { device: device.clone(), convo: hole.convo.clone(), kind: AskKind::Fill, since, cursor: Some(cursor.clone()), at: now };
            if !self.record(n, asked) {
                break;
            }
            flying += 1;
            out.push(Plan { nonce: n, device, convo: hole.convo.clone(), since, cursor, sibling });
        }
        out
    }

    /// Count one conversation of a routine ask for A2; full = not counted (it stays
    /// ascending).
    pub(crate) fn count(&mut self, nonce: u64, counted: Counted) {
        if self.counted.len() >= COUNTED_MAX {
            return;
        }
        self.counted.insert((nonce, counted.convo.clone()), counted);
    }

    /// The counted routine ask the first page from `device` about `convo` answers; it is
    /// taken, so only a first page is ever judged.
    pub(crate) fn take_counted(&mut self, nonce: u64, device: &str, convo: &str) -> Option<Counted> {
        let key = (nonce, convo.to_string());
        if self.counted.get(&key)?.device != device {
            return None;
        }
        self.counted.remove(&key)
    }

    #[cfg(test)]
    pub(crate) fn asks_len(&self) -> usize {
        self.asks.len()
    }
}

/// Every item of a newest-first page lies inside its ask: a well-formed id, after the
/// stretch's floor and strictly below the cursor. One outside drops the whole page.
pub(crate) fn page_fits(asked: &Asked, items: &[DmSyncItem]) -> bool {
    items.iter().all(|m| {
        let Some(mid) = m.mid.as_deref().filter(|mid| crate::storage::messages::is_row_message_id(Some(mid))) else { return false };
        m.ts > asked.since && asked.cursor.as_ref().is_none_or(|(ts, cm)| (m.ts, mid) < (*ts, cm.as_str()))
    })
}

/// What a landed newest-first page did to the conversation's hole.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Settled {
    pub(crate) opened: bool,
    pub(crate) lowered: bool,
    pub(crate) closed: bool,
    /// The holder has nothing more to give here: pass it over for this conversation.
    pub(crate) short: bool,
}

/// Move `convo`'s hole for a newest-first page that answered `asked`. Only rows that
/// LANDED in this conversation count, down a contiguous chain from the page's top. A
/// page that reached the stretch's start closes the hole only on a PARTY's word: a
/// device of the conversation's other identity, or ours in Saved messages. Our own
/// sibling's claim alone only passes the hole on (the friend confirms with a page
/// below it), since a sibling may hold part of a conversation with no hole of its own.
/// A tail opens a hole at the top (`+inf`) before anything else, so a page whose newest
/// row did not land still leaves what it lacks marked.
pub(crate) fn settle(store: &MessageStore, convo: &str, asked: &Asked, items: &[DmSyncItem], has_more: bool, held_from: Option<i64>, now_ms: i64) -> Settled {
    let mut bottom: Option<(i64, String)> = None;
    let mut whole = true;
    for m in items.iter().rev() {
        match m.mid.as_deref().filter(|mid| store.dm_row_held(convo, mid)) {
            Some(mid) => bottom = Some((m.ts, mid.to_string())),
            None => {
                whole = false;
                break;
            }
        }
    }
    let reached_start = whole && !has_more && held_from.is_none();
    let party = super::resolver::resolve(&asked.device) == convo;
    let mut out = Settled { short: held_from.is_some() || !whole, ..Settled::default() };
    if tail_marks_a_lack(asked, items) {
        out.opened = open_tail_hole(store, convo, now_ms);
    }
    let Some(hole) = store.dm_hole(convo) else { return out };
    let top = (hole.below, hole.below_mid.clone());
    // The page covers the hole's top only if it was asked from at or above it.
    if asked.cursor.as_ref().is_some_and(|c| *c < top) {
        return out;
    }
    if reached_start && asked.since < hole.all_from && party {
        match store.close_dm_hole_at_start(convo, now_ms) {
            Ok(()) => out.closed = true,
            Err(e) => hollow_log!("[HOLLOW-SYNC] {convo}: {e}"),
        }
    } else {
        if reached_start {
            out.short = true;
        }
        if let Some(b) = bottom.as_ref().filter(|b| **b < top) {
            match store.lower_dm_hole(convo, (b.0, b.1.as_str())) {
                Ok(moved) => out.lowered = moved,
                Err(e) => hollow_log!("[HOLLOW-SYNC] {convo}: {e}"),
            }
        }
    }
    if asked.kind == AskKind::Fill && !out.closed && !out.lowered {
        out.short = true;
    }
    out
}

/// Whether a page answering `asked` opens a tail's hole: a tail whose page carries rows.
/// An empty page lands nothing, and a device that holds nothing vouches for nothing
/// anyway; a hole opened on it would leave every row arriving later unvouched, and two
/// new friends' copies would each wait for the other's word forever.
fn tail_marks_a_lack(asked: &Asked, items: &[DmSyncItem]) -> bool {
    matches!(asked.kind, AskKind::Tail | AskKind::TailAll { .. }) && !items.is_empty()
}

/// A tail's hole: everything of `convo` may be missing until its page lands. Whether
/// one opened (none when the conversation has a real hole already; a probe gives way).
pub(crate) fn open_tail_hole(store: &MessageStore, convo: &str, now_ms: i64) -> bool {
    if store.dm_hole(convo).is_some_and(|h| h.probe)
        && let Err(e) = store.drop_dm_probe(convo)
    {
        hollow_log!("[HOLLOW-SYNC] {convo}: {e}");
    }
    match store.open_dm_hole(convo, (i64::MAX, ""), 0, false, now_ms) {
        Ok(opened) => opened,
        Err(e) => {
            hollow_log!("[HOLLOW-SYNC] {convo}: {e}");
            false
        }
    }
}

/// Whether `peer` may answer a newest-first ask about `convo`: our own unrevoked device,
/// or a device the conversation's identity counts (never a revoked key, a bare master
/// or a blocked identity).
pub(crate) fn desc_sender_ok(peer: &str, convo: &str, local_master: &str) -> bool {
    use super::resolver;
    if resolver::is_own_unrevoked_device(peer, local_master) {
        return true;
    }
    !resolver::same_identity(peer, local_master)
        && resolver::resolve(peer) == convo
        && !resolver::is_revoked(peer)
        && !resolver::is_bare_master(peer)
        && !super::blocklist::is_blocked(convo)
}

// ── Asks ────────────────────────────────────────────────────────────────────

/// A friend-shaped newest-first ask: both directions, no digest.
pub(crate) fn friend_desc_ask(since: i64, cursor: Option<&(i64, String)>, limit: u16, nonce: u64) -> HavenMessage {
    HavenMessage::DmSyncRequest {
        since_timestamp: since,
        both_directions: true,
        gap: None,
        changes: None,
        changes_after: None,
        gap_after: None,
        ask: Some(nonce),
        newest_first: true,
        limit: Some(limit),
        until: cursor.map(|c| c.0),
        until_mid: cursor.map(|c| c.1.clone()),
        refs: Vec::new(),
    }
}

/// A sibling FILL ask for one conversation. A 0.15.0 sibling reads only
/// `per_convo_since`: every other conversation we hold is named past its end, this one
/// from the stretch's floor, so it walks exactly that stretch ascending. `for_old` =
/// the sibling may be such an app; one whose page showed it reads `desc` gets none of
/// that list (it can name thousands of conversations).
pub(crate) fn sibling_fill_ask(held: &[String], convo: &str, since: i64, cursor: &(i64, String), nonce: u64, for_old: bool) -> HavenMessage {
    let mut per_convo_since: Vec<(String, i64)> = if for_old { held.iter().filter(|c| c.as_str() != convo).map(|c| (c.clone(), i64::MAX)).collect() } else { Vec::new() };
    per_convo_since.push((convo.to_string(), since));
    HavenMessage::DmSiblingSyncRequest {
        per_convo_since,
        gaps: HashMap::new(),
        changes: HashMap::new(),
        changes_after: HashMap::new(),
        gap_after: HashMap::new(),
        ask: Some(nonce),
        tails: false,
        limit: Some(FILL_LIMIT),
        desc: HashMap::from([(convo.to_string(), DescCursor { since, until: Some(RowCursor { ts: cursor.0, mid: cursor.1.clone() }) })]),
        refs: Vec::new(),
    }
}

// ── Responder ───────────────────────────────────────────────────────────────

/// One newest-first page as a responder serves it.
pub(crate) struct DescPage {
    pub(crate) items: Vec<DmSyncItem>,
    pub(crate) has_more: Option<bool>,
    pub(crate) held_from: Option<i64>,
}

/// The newest `limit` rows of `convo` after `since` and strictly below `cursor`, from
/// where this device vouches (`dm_held_from`), packed newest first so the budgets cut
/// the OLDEST end, sent oldest first. `held_from` rides only the page that reached X,
/// when the stretch reached below it. A malformed cursor id gets no page.
#[allow(clippy::too_many_arguments)]
pub(crate) fn desc_page(store: &MessageStore, convo: &str, mine_only: bool, since: i64, cursor: Option<(i64, &str)>, limit: Option<u16>, local_master: &str, asker: &str) -> Option<DescPage> {
    if cursor.is_some_and(|(_, mid)| !mid.is_empty() && !super::crypto_handler::is_signed_id_shape(mid)) {
        return None;
    }
    let limit = usize::from(limit.unwrap_or(TAIL_LIMIT).clamp(20, FILL_LIMIT));
    // A device holding nothing of the conversation vouches for nothing: its empty page is
    // never the conversation's start.
    let held = store.dm_held_from(convo).or_else(|| (!store.dm_holds_any(convo)).then_some(i64::MAX));
    let read = match store.dm_page_before(convo, mine_only, since, held.unwrap_or(i64::MIN), cursor, limit) {
        Ok(read) => read,
        Err(e) => {
            hollow_log!("[HOLLOW-SYNC] DM newest-first page of {convo} not read: {e}");
            return None;
        }
    };
    let super::sync_handler::SyncPage { mut items, truncated } = super::sync_handler::dm_sync_items_for(store, &read.rows, local_master, Some(asker));
    items.reverse();
    let has_more = truncated || read.more_below;
    let held_from = held.filter(|x| !has_more && since.saturating_add(1) < *x);
    Some(DescPage { items, has_more: has_more.then_some(true), held_from })
}

/// Put where a catch-up page's responder vouches from, and its `total`, on the page.
pub(crate) fn stamp_meta(page: &mut MessageEnvelope, held: Option<i64>, count: Option<u32>) {
    if let MessageEnvelope::DmSyncBatch { held_from, total, .. } | MessageEnvelope::DmSiblingSyncBatch { held_from, total, .. } = page {
        (*held_from, *total) = (held, count);
    }
}

// ── Landing ─────────────────────────────────────────────────────────────────

/// A newest-first page from `peer` about `convo` (either DM batch arm, after its own
/// sender, size and credit gates). `invert` = a friend's `mine`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn receive_desc_page(
    event_tx: &tokio::sync::mpsc::Sender<NetworkEvent>,
    db_path: &str,
    db_passphrase: &str,
    peer_str: &str,
    local_master: &str,
    convo: &str,
    mut items: Vec<DmSyncItem>,
    has_more: Option<bool>,
    held_from: Option<i64>,
    ask: Option<u64>,
    invert: bool,
) {
    if !desc_sender_ok(peer_str, convo, local_master) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a newest-first DM page of {convo} from {peer_str}: not a party's device");
        return;
    }
    let now = Instant::now();
    let Some(asked) = ask.and_then(|n| super::dm_change_asks::with(db_path, |a| a.history.take(n, peer_str, convo))) else {
        hollow_log!("[HOLLOW-SECURITY] Dropped a newest-first DM page of {convo} from {peer_str}: it answers no ask of ours");
        return;
    };
    if !page_fits(&asked, &items) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a newest-first DM page of {convo} from {peer_str}: a row lies outside our ask");
        super::dm_change_asks::with(db_path, |a| a.history.mark_short(peer_str, convo, now));
        return;
    }
    super::dm_change_asks::with(db_path, |a| a.history.note_new(peer_str, now));
    let cut = super::dm_sync::cap_dm_page_changes(&mut items);
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    // Before any row lands: a crash between the landing and `settle` leaves what we
    // lack marked.
    let opened = tail_marks_a_lack(&asked, &items) && open_tail_hole(&store, convo, super::types::now_ms());
    let landed = super::dm_sync::land_dm_items(&store, &items, convo, local_master, invert, peer_str, cut);
    let mut settled = settle(&store, convo, &asked, &items, has_more == Some(true), held_from, super::types::now_ms());
    settled.opened |= opened;
    let whole = store.dm_hole(convo).is_none();
    drop(store);
    hollow_log!(
        "[HOLLOW-SYNC] Newest-first DM page of {convo} from {peer_str}: {} row(s), {} new ({:?}, more={has_more:?}, held_from={held_from:?}, {settled:?})",
        items.len(), landed.new_count, asked.kind
    );
    let tail = matches!(asked.kind, AskKind::Tail | AskKind::TailAll { .. });
    super::dm_change_asks::with(db_path, |a| {
        let h = &mut a.history;
        if settled.short {
            h.mark_short(peer_str, convo, now);
        }
        if settled.opened || settled.lowered || settled.closed {
            h.mark_dirty();
        }
        h.landed(convo, now);
        if !tail {
            h.note_done(convo, landed.new_count, now);
        }
        if !items.is_empty() {
            h.note_source(convo, peer_str, !invert, now);
        }
        // Rows from two holders: compare each one's changes with what we now hold.
        let compare = if whole { h.take_sources(convo) } else { Vec::new() };
        for (device, sibling) in compare {
            hollow_log!("[HOLLOW-SYNC] {convo} came from more than one holder: comparing its changes with {device}");
            a.park_ask(&device, convo, super::dm_change_asks::ParkedAsk { both: true, sibling, at: now });
        }
    });
    for ev in landed.events {
        let _ = event_tx.send(ev).await;
    }
    if tail && landed.new_count > 0 {
        let _ = event_tx.send(NetworkEvent::DmSyncCompleted { peer_id: convo.to_string(), new_message_count: landed.new_count }).await;
    }
}

/// 0.15.0-interop: an old app's ascending answer to our fill (or the next page of its
/// walk) landed. With more to come the walk goes on under a fresh nonce; at its end the
/// hole closes only on a party's word ([`settle`]'s rule) from a holder that vouched for
/// the whole stretch (`held_from` none). Whether the page's next page was asked here.
#[allow(clippy::too_many_arguments)]
pub(crate) fn walk_on(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    db_path: &str,
    db_passphrase: &str,
    peer_str: &str,
    local_master: &str,
    convo: &str,
    walk: &Asked,
    items: &[DmSyncItem],
    has_more: bool,
    held_from: Option<i64>,
    sibling: bool,
) -> bool {
    let now = Instant::now();
    if !desc_sender_ok(peer_str, convo, local_master) {
        return false;
    }
    if held_from.is_some() {
        // A partial holder's walk proves nothing about the stretch below where it holds.
        super::dm_change_asks::with(db_path, |a| a.history.mark_short(peer_str, convo, now));
        return false;
    }
    if has_more && MessageStore::lease(db_path, db_passphrase).is_ok_and(|s| s.dm_hole(convo).is_some_and(|h| h.probe)) {
        // A probe never walks an old app through the whole conversation again.
        return false;
    }
    if !has_more {
        let party = super::resolver::resolve(peer_str) == convo;
        if let Ok(store) = MessageStore::lease(db_path, db_passphrase)
            && store.dm_hole(convo).is_some_and(|h| walk.since < h.all_from)
        {
            if !party {
                hollow_log!("[HOLLOW-SYNC] Our own {peer_str} walked {convo} to its end: the friend confirms the start");
                super::dm_change_asks::with(db_path, |a| a.history.mark_short(peer_str, convo, now));
            } else {
                match store.close_dm_hole_at_start(convo, super::types::now_ms()) {
                    Ok(()) => hollow_log!("[HOLLOW-SYNC] An older app's walk of {convo} from {peer_str} reached its end: the hole closed"),
                    Err(e) => hollow_log!("[HOLLOW-SYNC] {convo}: {e}"),
                }
            }
        }
        super::dm_change_asks::with(db_path, |a| a.history.mark_dirty());
        return false;
    }
    let Some(since) = super::sync_handler::dm_next_page_since(items, true) else { return false };
    let msg = super::dm_change_asks::with(db_path, |a| {
        let nonce = a.next_nonce();
        let next = Asked { device: peer_str.to_string(), convo: convo.to_string(), kind: AskKind::Walk, since: walk.since, cursor: None, at: now };
        if !a.history.record(nonce, next) {
            return None;
        }
        if sibling {
            a.grant_sibling(peer_str, now);
            let held = a.history.held_convos().to_vec();
            let mut ask = super::sync_handler::sibling_next_page_request_from(&held, convo, since);
            if let HavenMessage::DmSiblingSyncRequest { ask: n, .. } = &mut ask {
                *n = Some(nonce);
            }
            Some(ask)
        } else {
            // HOL-SEC-259: paced per friend identity; with no room the walk ends here and
            // the filler asks again from the hole once the window frees.
            if !a.fill_ask_fits(peer_str, now) {
                a.history.forget(nonce);
                return None;
            }
            a.grant_pages(peer_str, 1, now);
            let mut ask = super::dm_sync::dm_next_page_request(since, true);
            if let HavenMessage::DmSyncRequest { ask: n, .. } = &mut ask {
                *n = Some(nonce);
            }
            Some(ask)
        }
    });
    let Some(msg) = msg else { return false };
    hollow_log!("[HOLLOW-SYNC] Asking older app {peer_str} for the next page of its walk of {convo} since {since}");
    super::olm_lane::carry(ws_cmd_tx, peer_str, None, &msg, super::olm_lane::NoSession::Queue);
    true
}

/// A2: the first page of a routine catch-up we counted offers more than
/// [`DM_RETURN_MISSING`] rows we do not hold and has more to come: open a return hole from
/// where that page ended to our clock and ask the same device for the newest page now.
/// The page decides only whether; the floor is the page's own end (the cursor its next
/// ascending page would take, never below our own anchor) and the top our clock. Whether
/// it turned (the ascending chain then stops).
#[allow(clippy::too_many_arguments)]
pub(crate) fn turn_to_newest(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    db_path: &str,
    db_passphrase: &str,
    peer_str: &str,
    convo: &str,
    counted: &Counted,
    items: &[DmSyncItem],
    total: u32,
) -> bool {
    if total.saturating_sub(counted.held) <= DM_RETURN_MISSING {
        return false;
    }
    let Some(next) = super::sync_handler::dm_next_page_since(items, counted.strict) else { return false };
    let all_from = if counted.strict { next.saturating_add(1) } else { next }.max(counted.since);
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return false };
    let top = super::types::now_ms();
    if store.dm_hole(convo).is_some_and(|h| h.probe)
        && let Err(e) = store.drop_dm_probe(convo)
    {
        hollow_log!("[HOLLOW-SYNC] {convo}: {e}");
    }
    match store.open_dm_hole(convo, (top, ""), all_from, true, top) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            hollow_log!("[HOLLOW-SYNC] {convo}: {e}");
            return false;
        }
    }
    drop(store);
    let now = Instant::now();
    let cursor = (top, String::new());
    let since = all_from.saturating_sub(1);
    let msg = super::dm_change_asks::with(db_path, |a| {
        a.history.mark_dirty();
        let nonce = a.next_nonce();
        let asked = Asked { device: peer_str.to_string(), convo: convo.to_string(), kind: AskKind::Fill, since, cursor: Some(cursor.clone()), at: now };
        if !a.history.record(nonce, asked) {
            return None;
        }
        if counted.sibling {
            a.grant_sibling(peer_str, now);
            Some(sibling_fill_ask(a.history.held_convos(), convo, since, &cursor, nonce, !a.history.is_new(peer_str)))
        } else if a.fill_ask_fits(peer_str, now) {
            a.grant_pages(peer_str, 1, now);
            Some(friend_desc_ask(since, Some(&cursor), TAIL_LIMIT, nonce))
        } else {
            // HOL-SEC-259: the window is full; the filler asks from the hole once it frees.
            a.history.forget(nonce);
            None
        }
    });
    hollow_log!("[HOLLOW-SYNC] {convo}: {peer_str} offers {total} row(s) past {}, {} held: taking the rest newest first", counted.since, counted.held);
    if let Some(msg) = msg {
        super::olm_lane::carry(ws_cmd_tx, peer_str, None, &msg, super::olm_lane::NoSession::Queue);
    }
    true
}

// ── The tick ────────────────────────────────────────────────────────────────

/// Every device present in a room right now.
fn online(ws_room_peers: &HashMap<String, HashSet<String>>) -> HashSet<String> {
    ws_room_peers.values().flatten().cloned().collect()
}

/// Who may fill `convo`, online now: our own siblings (`true`) first, then the
/// friend's devices; never this device.
fn holders(convo: &str, online: &HashSet<String>, local_master: &str, device: &str) -> Vec<(String, bool)> {
    use super::resolver;
    let mut out: Vec<(String, bool)> = resolver::devices_for(local_master)
        .into_iter()
        .filter(|d| d != device && online.contains(d) && resolver::is_own_unrevoked_device(d, local_master))
        .map(|d| (d, true))
        .collect();
    if convo != local_master && !super::blocklist::is_blocked(convo) {
        let mut theirs = resolver::devices_for(convo);
        if theirs.is_empty() {
            theirs.push(convo.to_string());
        }
        out.extend(theirs.into_iter().filter(|d| online.contains(d) && desc_sender_ok(d, convo, local_master)).map(|d| (d, false)));
    }
    out.sort();
    out
}

/// The filler's step on the dispatch tick: expire silent asks, tell batched
/// completions, read the holes when due (off the loop) and send the fill asks due.
pub(crate) async fn tick(
    event_tx: &tokio::sync::mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    local_master: &str,
    device_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let now = Instant::now();
    let mobile = mobile();
    let (done, rescan) = super::dm_change_asks::with(db_path, |a| {
        let h = &mut a.history;
        for (device, convo) in h.sweep(now) {
            hollow_log!("[HOLLOW-SYNC] {device} left our newest-first DM ask of {convo} unanswered: passing it over");
        }
        (h.due_done(now, mobile), h.rescan_due(now))
    });
    for (convo, n) in &done {
        let _ = event_tx.send(NetworkEvent::DmSyncCompleted { peer_id: convo.clone(), new_message_count: *n }).await;
    }
    if rescan {
        let (path, pass) = (db_path.to_string(), db_passphrase.to_string());
        let read = tokio::task::spawn_blocking(move || {
            let store = MessageStore::lease(&path, &pass).ok()?;
            // Rows no party's word covers (a live row came first, a crash before a page
            // settled, an older copy) are probed below their oldest row.
            match store.open_dm_probes(super::types::now_ms()) {
                Ok(0) => {}
                Ok(n) => hollow_log!("[HOLLOW-SYNC] Probing below the oldest row of {n} DM conversation(s)"),
                Err(e) => hollow_log!("[HOLLOW-SYNC] {e}"),
            }
            let holes = store.dm_holes(HOLES_MAX);
            let held = if holes.is_empty() { Vec::new() } else { store.get_dm_peer_ids() };
            Some((holes, held))
        })
        .await
        .ok()
        .flatten();
        let Some((holes, held)) = read else { return };
        super::dm_change_asks::with(db_path, |a| a.history.set_holes(holes, held, now));
    }
    let asked = if mobile && super::ws_client::backgrounded() { Vec::new() } else { ask_fills(ws_cmd_tx, ws_room_peers, local_master, device_peer_id, db_path, now, mobile) };
    let lines = super::dm_change_asks::with(db_path, |a| super::dm_fill_progress::steps(db_path, a.history.holes(), &done, &asked, rescan, now));
    for ev in lines {
        let _ = event_tx.send(ev).await;
    }
}

/// Send the fill asks due now; the conversations they ask about.
pub(crate) fn ask_fills(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    local_master: &str,
    device_peer_id: &str,
    db_path: &str,
    now: Instant,
    mobile: bool,
) -> Vec<String> {
    let online = online(ws_room_peers);
    let plans = super::dm_change_asks::with(db_path, |a| {
        // At most FILL_CONVOS plans: their nonces are minted before the book is lent out.
        let pool: Vec<u64> = (0..FILL_CONVOS).map(|_| a.next_nonce()).collect();
        let mut pool = pool.into_iter();
        let mut next = || pool.next().unwrap_or(0);
        let plans = a.plan_fills(now, mobile, &|convo| holders(convo, &online, local_master, device_peer_id), &mut next);
        let held = a.history.held_convos().to_vec();
        plans
            .into_iter()
            .map(|p| {
                let msg = if p.sibling {
                    sibling_fill_ask(&held, &p.convo, p.since, &p.cursor, p.nonce, !a.history.is_new(&p.device))
                } else {
                    friend_desc_ask(p.since, Some(&p.cursor), FILL_LIMIT, p.nonce)
                };
                (p.device, p.convo, msg)
            })
            .collect::<Vec<_>>()
    });
    let mut asked = Vec::with_capacity(plans.len());
    for (device, convo, msg) in plans {
        hollow_log!("[HOLLOW-SYNC] Asking {device} for an older DM page");
        super::olm_lane::carry(ws_cmd_tx, &device, None, &msg, super::olm_lane::NoSession::Queue);
        asked.push(convo);
    }
    asked
}

/// Test only: devices that answer DM sync asks as a 0.15.0 app does (no newest-first,
/// tails, fill asks or cursor; pages carry no echo, `held_from` or `total`).
#[cfg(test)]
static OLD_APPS: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn act_as_old_app(device: &str, old: bool) {
    let mut apps = OLD_APPS.lock().unwrap_or_else(|p| p.into_inner());
    if old {
        apps.insert(device.to_string());
    } else {
        apps.remove(device);
    }
}

#[cfg(test)]
pub(crate) fn acts_old(device: &str) -> bool {
    OLD_APPS.lock().unwrap_or_else(|p| p.into_inner()).contains(device)
}

/// Test only: a page as a 0.15.0 app sends it.
#[cfg(test)]
pub(crate) fn as_old_page(page: &mut MessageEnvelope) {
    if let MessageEnvelope::DmSyncBatch { newest_first, held_from, total, .. } | MessageEnvelope::DmSiblingSyncBatch { newest_first, held_from, total, .. } = page {
        (*newest_first, *held_from, *total) = (false, None, None);
    }
}

#[cfg(test)]
mod x2_sources_tests {
    use super::*;

    /// x2-flaky F4: a holder whose page comes after the hole closed is still compared,
    /// with every holder not compared yet, each once; one holder alone is never compared.
    #[test]
    fn a_late_holder_is_compared_each_holder_once() {
        let mut h = DmHistory::default();
        let now = Instant::now();
        h.note_source("c", "friend", false, now);
        assert!(h.take_sources("c").is_empty(), "one holder alone");
        h.note_source("c", "friend", false, now);
        assert!(h.take_sources("c").is_empty(), "the same holder again");
        h.note_source("c", "sibling", true, now);
        let mut both = h.take_sources("c");
        both.sort();
        assert_eq!(both, vec![("friend".to_string(), false), ("sibling".to_string(), true)], "a late holder compares both");
        assert!(h.take_sources("c").is_empty(), "each holder once");
        h.note_source("c", "third", true, now);
        assert_eq!(h.take_sources("c"), vec![("third".to_string(), true)], "only the new holder");
        assert!(h.take_sources("other").is_empty());
    }
}
