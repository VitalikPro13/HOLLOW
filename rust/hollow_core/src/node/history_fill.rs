//! WHEN each descending page of channel history goes out (HISTORY_SYNC_PLAN §3.3):
//! the open channel's tail and scroll-up page at once, other channels' tails a few at a
//! time, confirmations of start claims, then the holes below them in the background,
//! paced and paused on a backgrounded phone. Pure state, fed by the swarm's 100 ms tick;
//! WHOM to ask and the asked-set live in `channel_asks`, the asks themselves in
//! `sync_handler`. Holes persist in `channel_sync_holes`, so a restart resumes them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Rows a tail asks for, and a scroll-up page.
pub(crate) const TAIL_LIMIT: u16 = 100;
/// Rows of a background fill page.
pub(crate) const FILL_LIMIT: u16 = 200;

const TAILS_PER_SERVER: usize = 4;
const TAILS_IN_ALL: usize = 16;
/// Servers filling their holes at once.
const FILL_SERVERS: usize = 2;
/// The scroll-up hook fires again after every merge of the pane.
const UP_REPEAT: Duration = Duration::from_millis(500);
/// A server's tails landing close together make one completion.
const FLUSH_TAILS: Duration = Duration::from_millis(300);
/// How often a server's channels are read again for what they need.
const RESCAN: Duration = Duration::from_secs(5);
/// A channel's "Loading older messages" line ends once nothing of its server landed for
/// this long while no fill of it is in flight: a stalled fill stops saying it loads.
pub(crate) const LINE_STALL: Duration = Duration::from_secs(15);
/// How often live lines are checked for an end no page reported: each check reads every
/// live line's hole, and a joiner holds one line per channel for the whole fill.
pub(crate) const LINE_SWEEP: Duration = Duration::from_secs(1);

/// Between one background page landing and the next ask of that server: a 200-row page
/// costs about 100 ms end to end in a debug node (T0), so the fill takes at most about
/// half of one node's sync time on a desktop and a sixth on a phone.
fn fill_gap(mobile: bool) -> Duration {
    match (cfg!(test), mobile) {
        (true, _) => Duration::from_millis(20),
        (false, false) => Duration::from_millis(100),
        (false, true) => Duration::from_millis(500),
    }
}

/// Completions of background pages are batched: each makes Dart re-read open panes.
fn flush_fill(mobile: bool) -> Duration {
    match (cfg!(test), mobile) {
        (true, _) => Duration::from_secs(1),
        (false, false) => Duration::from_secs(3),
        (false, true) => Duration::from_secs(5),
    }
}

type Key = (String, String);

/// What the scheduler wants sent for one channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Want {
    Tail,
    Up,
    Fill,
    Confirm,
    /// One catch-up from a person other than these masters, before any fill page (S1).
    CatchBut(Vec<String>),
    /// One catch-up from this device of ours: the sibling whose Welcome let us in.
    CatchFrom(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FillAsk {
    pub(crate) sid: String,
    pub(crate) cid: String,
    pub(crate) want: Want,
}

/// One channel as the store and the server state show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChannelView {
    pub(crate) cid: String,
    /// We may read it (member, can see, not a meeting).
    pub(crate) visible: bool,
    /// Taken from the top: no floor, no confirmed start, and an eager hole or nothing held.
    pub(crate) tail: bool,
    /// A hole below a finite top, nobody's claim on it.
    pub(crate) hole: bool,
}

/// How soon a landed page's completion is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Urgency {
    Background,
    Tail,
    /// The open channel's page.
    Now,
}

/// What batched completions say: the server and how many rows came in.
pub(crate) type Completion = (String, u32);

/// What one channel's "Loading older messages" line says while its newest-first fill
/// runs. Local state only: a peer's `total` never enters it, so no holder can make the
/// line jump or stall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FillLine {
    /// Rows this device took in since the line began; duplicates never count.
    pub(crate) rows: u32,
    /// How far the fill came down its span, 0 to 1, never lower than before;
    /// `None` when no lowest point is known.
    pub(crate) reached: Option<f64>,
    /// The fill ended or stalled: the line goes.
    pub(crate) done: bool,
}

struct LineState {
    rows: u32,
    /// The hole's top when the line began.
    top: i64,
    /// The highest point the fill stops at, if known.
    bottom: Option<i64>,
    reached: Option<f64>,
    at: Instant,
}

/// The share of `top..bottom` lying above `below` (the hole's top now), clamped: an
/// eager hole (`i64::MAX`) has come down nothing.
fn span_reached(top: i64, bottom: Option<i64>, below: i64) -> Option<f64> {
    let bottom = bottom.filter(|b| *b < top)?;
    let span = i128::from(top) - i128::from(bottom);
    let down = i128::from(top) - i128::from(below);
    Some((down as f64 / span as f64).clamp(0.0, 1.0))
}

#[derive(Default)]
struct ServerFill {
    /// In CRDT order.
    views: Vec<ChannelView>,
    scanned_at: Option<Instant>,
    dirty: bool,
    /// The last scan this session: every channel it read and those visible then
    /// (`None` = none yet: a baseline).
    seen: Option<(HashSet<String>, HashSet<String>)>,
    last_page: Option<Instant>,
    rr: usize,
    /// The member whose Welcome let us in: first holder of its tails.
    prefer: Option<(String, String)>,
    /// Tails that ended this session; `Some(sig)` = nobody was left, retried when the
    /// server's holder set (`sig`) changes.
    settled: HashMap<String, Option<u64>>,
    /// Pending completion: rows, first unflushed landing, the most urgent page among them.
    pending: Option<(u32, Instant, Urgency)>,
    last_flush: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct HistoryFill {
    servers: HashMap<String, ServerFill>,
    focus: Option<Key>,
    up: HashMap<Key, (Instant, bool)>,
    /// S1: a catch-up from another person owed after a tail; when it was sent.
    catch_first: HashMap<Key, (Vec<String>, Option<Instant>)>,
    fill_turn: usize,
    /// B2: servers whose join completed in this process, until their first Welcome.
    joined_here: HashSet<String>,
    /// A catch-up owed by the sibling whose Welcome let us in, once the tail is answered:
    /// it holds every post sent before our leaf, and as our own identity no tail or S1
    /// ask ever reaches it.
    welcomer_owed: HashMap<Key, String>,
    lines: HashMap<Key, LineState>,
    line_swept: Option<Instant>,
}

/// Inputs of one tick; the module reads no global state.
pub(crate) struct Tick<'a> {
    pub(crate) now: Instant,
    pub(crate) mobile: bool,
    pub(crate) backgrounded: bool,
    /// The server's room is listed with a holder and we hold its MLS group.
    pub(crate) ready: &'a dyn Fn(&str) -> bool,
    pub(crate) on_screen: &'a dyn Fn(&str, &str) -> bool,
    pub(crate) catch_in_flight: &'a dyn Fn(&str, &str) -> bool,
    pub(crate) fill_in_flight: &'a dyn Fn(&str, &str) -> bool,
    /// The fill in flight is a tail.
    pub(crate) tail_in_flight: &'a dyn Fn(&str, &str) -> bool,
    pub(crate) claim_pending: &'a dyn Fn(&str, &str) -> bool,
    /// A fingerprint of who could answer for the server now.
    pub(crate) holders_sig: &'a dyn Fn(&str) -> u64,
}

impl HistoryFill {
    /// Servers whose channels need reading again (`scan`): never scanned this session,
    /// marked dirty, or not read for a while.
    pub(crate) fn scans_due(&self, now: Instant, ready: &dyn Fn(&str) -> bool, held: &[String]) -> Vec<String> {
        held.iter()
            .filter(|sid| ready(sid))
            .filter(|sid| {
                self.servers.get(*sid).is_none_or(|s| s.dirty || s.scanned_at.is_none_or(|at| now.saturating_duration_since(at) >= RESCAN))
            })
            .cloned()
            .collect()
    }

    /// The channels of a server as they stand now; the channels that became visible
    /// since the last scan of this session (never on the first: that is a baseline).
    /// Only a channel the last scan read hidden counts: one new since then has no
    /// history this device lacks, so none of its members takes it from the top.
    pub(crate) fn scan(&mut self, sid: &str, views: Vec<ChannelView>, now: Instant) -> Vec<String> {
        let s = self.servers.entry(sid.to_string()).or_default();
        let all: HashSet<String> = views.iter().map(|v| v.cid.clone()).collect();
        let visible: HashSet<String> = views.iter().filter(|v| v.visible).map(|v| v.cid.clone()).collect();
        let gained = match &s.seen {
            Some((read, before)) => visible.iter().filter(|c| read.contains(*c) && !before.contains(*c)).cloned().collect(),
            None => Vec::new(),
        };
        s.seen = Some((all, visible));
        s.views = views;
        s.scanned_at = Some(now);
        s.dirty = false;
        gained
    }

    /// Read this server's channels again at the next tick.
    pub(crate) fn dirty(&mut self, sid: &str) {
        self.servers.entry(sid.to_string()).or_default().dirty = true;
    }

    /// B2: our join of `sid` completed in this process.
    pub(crate) fn joined(&mut self, sid: &str) {
        self.joined_here.insert(sid.to_string());
        self.dirty(sid);
    }

    /// The server group's first Welcome after our join: whether it may open holes
    /// (only once, only after a join this process completed).
    pub(crate) fn take_joined(&mut self, sid: &str) -> bool {
        self.joined_here.remove(sid)
    }

    /// The member whose Welcome let us in is the first holder of its tails.
    pub(crate) fn prefer(&mut self, sid: &str, device: &str, master: &str) {
        let s = self.servers.entry(sid.to_string()).or_default();
        s.prefer = Some((device.to_string(), master.to_string()));
        s.dirty = true;
    }

    pub(crate) fn preferred(&self, sid: &str) -> Option<(String, String)> {
        self.servers.get(sid).and_then(|s| s.prefer.clone())
    }

    /// The channel on screen: its tail and scroll-up page go first.
    pub(crate) fn open(&mut self, sid: &str, cid: &str) {
        self.focus = Some((sid.to_string(), cid.to_string()));
        self.dirty(sid);
    }

    /// The pane reached the top of what it holds.
    pub(crate) fn want_older(&mut self, sid: &str, cid: &str, now: Instant) {
        let key = (sid.to_string(), cid.to_string());
        let fresh = self.up.get(&key).is_none_or(|(at, _)| now.saturating_duration_since(*at) >= UP_REPEAT);
        if fresh {
            self.up.insert(key, (now, false));
        }
        self.open(sid, cid);
    }

    /// The tail of a channel ended (`nobody` = nobody was left to ask, with the holder
    /// set it ended against): not tailed again this session unless that set changes.
    pub(crate) fn settle(&mut self, sid: &str, cid: &str, nobody: Option<u64>) {
        let s = self.servers.entry(sid.to_string()).or_default();
        s.settled.insert(cid.to_string(), nobody);
        s.dirty = true;
    }

    /// The channel's tail ended this session with an answer (not for want of a holder).
    pub(crate) fn tail_ended(&self, sid: &str, cid: &str) -> bool {
        self.servers.get(sid).is_some_and(|s| s.settled.get(cid).is_some_and(Option::is_none))
    }

    pub(crate) fn is_settled(&self, sid: &str, cid: &str) -> bool {
        self.servers.get(sid).is_some_and(|s| s.settled.contains_key(cid))
    }

    /// S1: a tail landed (or ended with nobody whole): one catch-up from a person other
    /// than `but` (the tail's holder: its newest rows may be stale) comes first.
    pub(crate) fn catch_after_tail(&mut self, sid: &str, cid: &str, but: &[String]) {
        self.catch_first.insert((sid.to_string(), cid.to_string()), (but.to_vec(), None));
        self.dirty(sid);
    }

    /// Our own sibling welcomed us: it owes one catch-up of `cid` once the tail is answered.
    pub(crate) fn owe_welcomer(&mut self, sid: &str, cid: &str, device: &str) {
        self.welcomer_owed.insert((sid.to_string(), cid.to_string()), device.to_string());
        self.dirty(sid);
    }

    /// TEST-ONLY: channels owing a catch-up not sent yet (S1, a welcoming sibling's).
    #[cfg(test)]
    pub(crate) fn owed_catch_ups(&self) -> impl Iterator<Item = &Key> {
        self.catch_first.keys().chain(self.welcomer_owed.keys())
    }

    /// TEST-ONLY: channels still to be taken from the top.
    #[cfg(test)]
    pub(crate) fn tails_wanted(&self) -> impl Iterator<Item = Key> {
        self.servers.iter().flat_map(|(sid, s)| {
            let open = s.views.iter().filter(|v| v.visible && v.tail && !s.settled.contains_key(&v.cid));
            open.map(|v| (sid.clone(), v.cid.clone()))
        })
    }

    /// The owed catch-up could not go out (nobody else online): the residual.
    pub(crate) fn catch_unsent(&mut self, sid: &str, cid: &str) {
        self.catch_first.remove(&(sid.to_string(), cid.to_string()));
    }

    /// A descending page landed: pacing and batched completions.
    pub(crate) fn landed(&mut self, sid: &str, new_rows: u32, urgency: Urgency, now: Instant) {
        let s = self.servers.entry(sid.to_string()).or_default();
        s.last_page = Some(now);
        let (n, first, u) = s.pending.take().unwrap_or((0, now, Urgency::Background));
        s.pending = Some((n.saturating_add(new_rows), first, u.max(urgency)));
        s.dirty = true;
    }

    /// Completions due: an urgent page at once, tails after [`FLUSH_TAILS`], background
    /// pages at most once per [`flush_fill`] per server.
    pub(crate) fn flush(&mut self, now: Instant, mobile: bool) -> Vec<Completion> {
        let mut out = Vec::new();
        for (sid, s) in self.servers.iter_mut() {
            let Some((n, first, urgency)) = s.pending else { continue };
            let since_flush = s.last_flush.map_or(Duration::MAX, |at| now.saturating_duration_since(at));
            let waited = now.saturating_duration_since(first) >= FLUSH_TAILS;
            let due = match urgency {
                Urgency::Now => true,
                Urgency::Tail => waited,
                Urgency::Background => waited && since_flush >= flush_fill(mobile),
            };
            if due {
                s.pending = None;
                s.last_flush = Some(now);
                out.push((sid.clone(), n));
            }
        }
        out
    }

    /// A descending page of `cid` landed `new_rows` new rows of the `served` it carried;
    /// `below` = the hole's top after it (`None` = no hole left: the fill ended). `span`
    /// gives a new line's (top, lowest point), read only when the line begins. `None` =
    /// no line to show (an empty page with none under way).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn line_page(
        &mut self,
        sid: &str,
        cid: &str,
        served: usize,
        new_rows: u32,
        below: Option<i64>,
        span: impl FnOnce() -> (i64, Option<i64>),
        now: Instant,
    ) -> Option<FillLine> {
        let key = (sid.to_string(), cid.to_string());
        if !self.lines.contains_key(&key) {
            if served == 0 {
                return None;
            }
            let (top, bottom) = span();
            self.lines.insert(key.clone(), LineState { rows: 0, top, bottom, reached: span_reached(top, bottom, top), at: now });
        }
        let line = self.lines.get_mut(&key)?;
        line.rows = line.rows.saturating_add(new_rows);
        line.at = now;
        let Some(below) = below else {
            let line = self.lines.remove(&key)?;
            return Some(FillLine { rows: line.rows, reached: line.reached.map(|_| 1.0), done: true });
        };
        let here = span_reached(line.top, line.bottom, below);
        line.reached = match (line.reached, here) {
            (Some(was), Some(here)) => Some(was.max(here)),
            (was, here) => was.or(here),
        };
        Some(FillLine { rows: line.rows, reached: line.reached, done: false })
    }

    /// Lines whose fill ended with no page saying so: the hole closed another way, or
    /// nothing of the server landed for [`LINE_STALL`] while no fill of the channel was
    /// in flight. Looks at most once per [`LINE_SWEEP`].
    pub(crate) fn lines_ended(
        &mut self,
        now: Instant,
        hole_open: &dyn Fn(&str, &str) -> bool,
        in_flight: &dyn Fn(&str, &str) -> bool,
    ) -> Vec<(String, String, FillLine)> {
        if self.line_swept.is_some_and(|at| now.saturating_duration_since(at) < LINE_SWEEP) {
            return Vec::new();
        }
        self.line_swept = Some(now);
        let servers = &self.servers;
        let ended: Vec<Key> = self
            .lines
            .iter()
            .filter(|((sid, cid), line)| {
                let last = servers.get(sid).and_then(|s| s.last_page).map_or(line.at, |at| at.max(line.at));
                let stalled = !in_flight(sid, cid) && now.saturating_duration_since(last) >= LINE_STALL;
                stalled || !hole_open(sid, cid)
            })
            .map(|(key, _)| key.clone())
            .collect();
        self.end_lines(ended)
    }

    /// The relay session ended: every server is read again once its room is back.
    pub(crate) fn went_away(&mut self) {
        for s in self.servers.values_mut() {
            s.scanned_at = None;
            s.dirty = true;
        }
    }

    /// Keep state only for the servers we still hold (left and deleted ones go). Returns
    /// the lines that go with them, ended, so the screen stops saying they load.
    pub(crate) fn retain_servers(&mut self, held: &[String]) -> Vec<(String, String, FillLine)> {
        self.servers.retain(|sid, _| held.contains(sid));
        self.joined_here.retain(|sid| held.contains(sid));
        self.up.retain(|(sid, _), _| held.contains(sid));
        self.catch_first.retain(|(sid, _), _| held.contains(sid));
        self.welcomer_owed.retain(|(sid, _), _| held.contains(sid));
        let gone: Vec<Key> = self.lines.keys().filter(|(sid, _)| !held.contains(sid)).cloned().collect();
        if self.focus.as_ref().is_some_and(|(sid, _)| !held.contains(sid)) {
            self.focus = None;
        }
        self.end_lines(gone)
    }

    fn end_lines(&mut self, keys: Vec<Key>) -> Vec<(String, String, FillLine)> {
        keys.into_iter()
            .filter_map(|key| {
                let line = self.lines.remove(&key)?;
                Some((key.0, key.1, FillLine { rows: line.rows, reached: line.reached, done: true }))
            })
            .collect()
    }

    /// One tick: the asks to send now, in priority order.
    pub(crate) fn tick(&mut self, t: &Tick) -> Vec<FillAsk> {
        let paused = t.mobile && t.backgrounded;
        let mut out = Vec::new();
        let ask = |out: &mut Vec<FillAsk>, sid: &str, cid: &str, want: Want| out.push(FillAsk { sid: sid.into(), cid: cid.into(), want });
        // Tails the holder set may answer again.
        for (sid, s) in self.servers.iter_mut() {
            let sig = (t.holders_sig)(sid);
            s.settled.retain(|_, nobody| nobody.is_none_or(|at| at == sig));
        }
        // 1 + 2: the open channel, never paused.
        if let Some((sid, cid)) = self.focus.clone()
            && (t.ready)(&sid)
            && let Some(view) = self.view(&sid, &cid).cloned()
            && view.visible
        {
            let busy = (t.fill_in_flight)(&sid, &cid) || (t.catch_in_flight)(&sid, &cid);
            if view.tail && !self.is_settled(&sid, &cid) && !busy {
                ask(&mut out, &sid, &cid, Want::Tail);
            } else if view.hole
                && !busy
                // A start claim's next ask is its confirmation: below its top the claimant
                // has already said there is nothing.
                && !(t.claim_pending)(&sid, &cid)
                && let Some((_, sent)) = self.up.get_mut(&(sid.clone(), cid.clone())).filter(|(_, sent)| !*sent)
            {
                *sent = true;
                ask(&mut out, &sid, &cid, Want::Up);
            }
        }
        let asked: HashSet<Key> = out.iter().map(|a| (a.sid.clone(), a.cid.clone())).collect();
        // S1: owed catch-ups go out at once; they wait for nothing.
        for ((sid, cid), (but, sent)) in self.catch_first.iter_mut() {
            if sent.is_none() && (t.ready)(sid) && !(t.catch_in_flight)(sid, cid) {
                *sent = Some(t.now);
                ask(&mut out, sid, cid, Want::CatchBut(but.clone()));
            }
        }
        // Sent this tick, it is not in flight yet (the swarm sends after the tick): it
        // still holds the channel's fill back until a later tick sees it end.
        self.catch_first.retain(|(sid, cid), (_, sent)| sent.is_none_or(|at| at == t.now || (t.catch_in_flight)(sid, cid)));
        let owed: HashSet<Key> = self.catch_first.keys().cloned().collect();
        // The welcoming sibling's catch-up, once the channel no longer waits for its tail
        // (as `catch_up_wanted` judges; the send checks it again) and no catch-up is under way.
        let catching: HashSet<Key> = out.iter().filter(|a| matches!(a.want, Want::CatchBut(_))).map(|a| (a.sid.clone(), a.cid.clone())).collect();
        let due: Vec<Key> = self
            .welcomer_owed
            .keys()
            .filter(|(sid, cid)| {
                let answered = self.view(sid, cid).is_some_and(|v| !v.tail) || self.is_settled(sid, cid) || (t.claim_pending)(sid, cid);
                answered && (t.ready)(sid) && !catching.contains(&(sid.clone(), cid.clone())) && !(t.catch_in_flight)(sid, cid)
            })
            .cloned()
            .collect();
        for key in due {
            if let Some(device) = self.welcomer_owed.remove(&key) {
                ask(&mut out, &key.0, &key.1, Want::CatchFrom(device));
            }
        }
        // 3 + 4: tails of other channels and confirmations of start claims.
        let mut in_flight_all: usize = 0;
        let mut sids: Vec<String> = self.servers.keys().cloned().collect();
        sids.sort();
        if let Some((focus_sid, _)) = &self.focus
            && let Some(at) = sids.iter().position(|s| s == focus_sid)
        {
            let first = sids.remove(at);
            sids.insert(0, first);
        }
        let tails_of = |sid: &str, views: &[ChannelView]| views.iter().filter(|v| (t.tail_in_flight)(sid, &v.cid)).count();
        for sid in &sids {
            in_flight_all += self.servers.get(sid).map_or(0, |s| tails_of(sid, &s.views));
        }
        for sid in &sids {
            if !(t.ready)(sid) {
                continue;
            }
            let Some(s) = self.servers.get(sid) else { continue };
            let mut in_server = tails_of(sid, &s.views);
            let mut views: Vec<&ChannelView> = s.views.iter().collect();
            views.sort_by_key(|v| !(t.on_screen)(sid, &v.cid));
            for v in views {
                let key = (sid.clone(), v.cid.clone());
                if !v.visible || asked.contains(&key) || (t.fill_in_flight)(sid, &v.cid) {
                    continue;
                }
                if (t.claim_pending)(sid, &v.cid) {
                    ask(&mut out, sid, &v.cid, Want::Confirm);
                    continue;
                }
                if !v.tail || s.settled.contains_key(&v.cid) || paused || (t.catch_in_flight)(sid, &v.cid) {
                    continue;
                }
                if in_server >= TAILS_PER_SERVER || in_flight_all >= TAILS_IN_ALL {
                    continue;
                }
                in_server += 1;
                in_flight_all += 1;
                ask(&mut out, sid, &v.cid, Want::Tail);
            }
        }
        if paused {
            return out;
        }
        // 5: background fill, servers with no tail left, two at a time, round-robin.
        let filling = |s: &ServerFill, sid: &str| s.views.iter().any(|v| (t.fill_in_flight)(sid, &v.cid));
        let mut busy_servers = sids.iter().filter(|sid| self.servers.get(*sid).is_some_and(|s| filling(s, sid))).count();
        if !sids.is_empty() {
            let start = self.fill_turn % sids.len();
            self.fill_turn = self.fill_turn.wrapping_add(1);
            for i in 0..sids.len() {
                if busy_servers >= FILL_SERVERS {
                    break;
                }
                let sid = &sids[(start + i) % sids.len()];
                if !(t.ready)(sid) {
                    continue;
                }
                let Some(s) = self.servers.get_mut(sid) else { continue };
                let tails_left = s.views.iter().any(|v| v.visible && v.tail && !s.settled.contains_key(&v.cid));
                if tails_left || filling(s, sid) || s.last_page.is_some_and(|at| t.now.saturating_duration_since(at) < fill_gap(t.mobile)) {
                    continue;
                }
                let holes: Vec<String> = s
                    .views
                    .iter()
                    .filter(|v| v.visible && v.hole && !(t.claim_pending)(sid, &v.cid))
                    .filter(|v| !owed.contains(&(sid.clone(), v.cid.clone())) && !(t.catch_in_flight)(sid, &v.cid))
                    .map(|v| v.cid.clone())
                    .collect();
                if holes.is_empty() {
                    continue;
                }
                let cid = holes[s.rr % holes.len()].clone();
                s.rr = s.rr.wrapping_add(1);
                busy_servers += 1;
                ask(&mut out, sid, &cid, Want::Fill);
            }
        }
        out
    }

    fn view(&self, sid: &str, cid: &str) -> Option<&ChannelView> {
        self.servers.get(sid).and_then(|s| s.views.iter().find(|v| v.cid == cid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(cid: &str, tail: bool, hole: bool) -> ChannelView {
        ChannelView { cid: cid.into(), visible: true, tail, hole }
    }

    struct World {
        ready: bool,
        mobile: bool,
        backgrounded: bool,
        on_screen: Option<(String, String)>,
        catch: HashSet<Key>,
        fill: HashSet<Key>,
        tails: HashSet<Key>,
        claims: HashSet<Key>,
        sig: u64,
    }

    impl Default for World {
        fn default() -> Self {
            Self {
                ready: true,
                mobile: false,
                backgrounded: false,
                on_screen: None,
                catch: HashSet::new(),
                fill: HashSet::new(),
                tails: HashSet::new(),
                claims: HashSet::new(),
                sig: 1,
            }
        }
    }

    fn tick(h: &mut HistoryFill, w: &World, now: Instant) -> Vec<FillAsk> {
        let k = |s: &str, c: &str| (s.to_string(), c.to_string());
        h.tick(&Tick {
            now,
            mobile: w.mobile,
            backgrounded: w.backgrounded,
            ready: &|_| w.ready,
            on_screen: &|s, c| w.on_screen.as_ref() == Some(&k(s, c)),
            catch_in_flight: &|s, c| w.catch.contains(&k(s, c)),
            fill_in_flight: &|s, c| w.fill.contains(&k(s, c)) || w.tails.contains(&k(s, c)),
            tail_in_flight: &|s, c| w.tails.contains(&k(s, c)),
            claim_pending: &|s, c| w.claims.contains(&k(s, c)),
            holders_sig: &|_| w.sig,
        })
    }

    fn wants(asks: &[FillAsk]) -> Vec<(String, Want)> {
        asks.iter().map(|a| (format!("{}/{}", a.sid, a.cid), a.want.clone())).collect()
    }

    #[test]
    fn the_open_channels_tail_goes_first_and_ignores_the_caps() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        let views: Vec<ChannelView> = (0..6).map(|i| v(&format!("c{i}"), true, false)).collect();
        h.scan("s", views, now);
        h.open("s", "c5");
        let out = tick(&mut h, &World::default(), now);
        assert_eq!(out[0], FillAsk { sid: "s".into(), cid: "c5".into(), want: Want::Tail });
        assert_eq!(out.len(), 1 + TAILS_PER_SERVER, "{:?}", wants(&out));
    }

    #[test]
    fn at_most_4_tails_per_server_16_in_all() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        for s in 0..6 {
            h.scan(&format!("s{s}"), (0..10).map(|i| v(&format!("c{i}"), true, false)).collect(), now);
        }
        let out = tick(&mut h, &World::default(), now);
        assert_eq!(out.len(), TAILS_IN_ALL);
        for s in 0..6 {
            assert!(out.iter().filter(|a| a.sid == format!("s{s}")).count() <= TAILS_PER_SERVER);
        }
        let w = World { tails: out.iter().map(|a| (a.sid.clone(), a.cid.clone())).collect(), ..World::default() };
        assert!(tick(&mut h, &w, now).iter().all(|a| a.want != Want::Tail), "more tails while 16 were in flight");
    }

    #[test]
    fn tails_go_in_crdt_order_and_settled_ones_never_again() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("b", true, false), v("a", true, false)], now);
        let out = tick(&mut h, &World::default(), now);
        assert_eq!(wants(&out), vec![("s/b".into(), Want::Tail), ("s/a".into(), Want::Tail)]);
        h.settle("s", "b", None);
        h.settle("s", "a", Some(1));
        assert!(tick(&mut h, &World::default(), now).is_empty());
        let w = World { sig: 2, ..World::default() };
        assert_eq!(wants(&tick(&mut h, &w, now)), vec![("s/a".into(), Want::Tail)], "a tail with nobody left waits for new holders");
    }

    #[test]
    fn one_fill_page_per_server_two_servers_and_they_take_turns() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        for s in ["s1", "s2", "s3"] {
            h.scan(s, vec![v("x", false, true), v("y", false, true)], now);
        }
        let first = tick(&mut h, &World::default(), now);
        assert_eq!(first.len(), FILL_SERVERS);
        assert!(first.iter().all(|a| a.want == Want::Fill));
        let second = tick(&mut h, &World::default(), now);
        let firsts: HashSet<String> = first.iter().map(|a| a.sid.clone()).collect();
        assert!(second.iter().any(|a| !firsts.contains(&a.sid)), "servers never took turns: {first:?} {second:?}");
        let w = World { fill: first.iter().map(|a| (a.sid.clone(), a.cid.clone())).collect(), ..World::default() };
        let third = tick(&mut h, &w, now);
        assert!(third.iter().all(|a| !firsts.contains(&a.sid)), "two pages of one server in flight");
    }

    #[test]
    fn fill_waits_for_the_gap_for_tails_and_for_catch_up() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("h", false, true), v("t", true, false)], now);
        let out = tick(&mut h, &World::default(), now);
        assert_eq!(wants(&out), vec![("s/t".into(), Want::Tail)], "a fill page while a tail was owed");
        h.settle("s", "t", None);
        h.landed("s", 1, Urgency::Background, now);
        assert!(tick(&mut h, &World::default(), now).is_empty(), "no gap after a page");
        let later = now + fill_gap(false);
        let mut w = World::default();
        w.catch.insert(("s".into(), "h".into()));
        assert!(tick(&mut h, &w, later).is_empty(), "a fill page beside the channel's catch-up");
        assert_eq!(wants(&tick(&mut h, &World::default(), later)), vec![("s/h".into(), Want::Fill)]);
    }

    /// A start claim's next ask is its confirmation: the hole below its top gets no fill
    /// page from the claimant meanwhile (it already said there is nothing there).
    #[test]
    fn a_pending_claim_holds_its_channels_fill_back() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("h", false, true)], now);
        let mut w = World::default();
        w.claims.insert(("s".into(), "h".into()));
        assert_eq!(wants(&tick(&mut h, &w, now)), vec![("s/h".into(), Want::Confirm)], "a fill page beside a pending claim");
        assert_eq!(wants(&tick(&mut h, &World::default(), now)), vec![("s/h".into(), Want::Fill)]);
        // Scrolling up in the open channel waits for the claim too, then goes out.
        let mut h = HistoryFill::default();
        h.scan("s", vec![v("h", false, true)], now);
        h.open("s", "h");
        h.want_older("s", "h", now);
        assert_eq!(wants(&tick(&mut h, &w, now)), vec![("s/h".into(), Want::Confirm)], "an older page beside a pending claim");
        assert_eq!(tick(&mut h, &World::default(), now)[0].want, Want::Up, "the scroll-up was lost to the claim");
    }

    #[test]
    fn mobile_pauses_while_backgrounded_desktop_never() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("h", false, true), v("t", true, false)], now);
        let phone = World { mobile: true, backgrounded: true, ..World::default() };
        assert!(tick(&mut h, &phone, now).is_empty());
        let desktop = World { mobile: false, backgrounded: true, ..World::default() };
        assert!(!tick(&mut h, &desktop, now).is_empty());
    }

    #[test]
    fn up_is_asked_once_and_deduped() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("h", false, true)], now);
        h.want_older("s", "h", now);
        let out = tick(&mut h, &World::default(), now);
        assert_eq!(out[0].want, Want::Up);
        h.want_older("s", "h", now + Duration::from_millis(100));
        assert!(tick(&mut h, &World::default(), now).iter().all(|a| a.want != Want::Up), "a second Up within the repeat window");
        h.want_older("s", "h", now + UP_REPEAT);
        assert!(tick(&mut h, &World::default(), now + UP_REPEAT).iter().any(|a| a.want == Want::Up));
    }

    #[test]
    fn round_robin_across_holes() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("a", false, true), v("b", false, true)], now);
        let mut seen = HashSet::new();
        for i in 0..4u32 {
            for a in tick(&mut h, &World::default(), now + fill_gap(false) * (i + 1) * 2) {
                seen.insert(a.cid);
            }
        }
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn a_visibility_gain_is_told_and_the_first_scan_is_a_baseline() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        let hidden = ChannelView { visible: false, ..v("r", true, false) };
        assert!(h.scan("s", vec![v("a", false, false), hidden.clone()], now).is_empty(), "a baseline scan opened holes");
        assert_eq!(h.scan("s", vec![v("a", false, false), v("r", true, false)], now), vec!["r".to_string()]);
        assert!(h.scan("s", vec![v("a", false, false), v("r", true, false)], now).is_empty());
    }

    /// B1: a channel made since the last scan is no gain, so nobody online when it was
    /// made (its creator included) takes it from the top.
    #[test]
    fn a_channel_new_since_the_last_scan_is_no_gain() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        assert!(h.scan("s", vec![v("a", false, false)], now).is_empty());
        assert!(h.scan("s", vec![v("a", false, false), v("fresh", true, false)], now).is_empty(), "a new channel counted as a gain");
        let hidden = ChannelView { visible: false, ..v("late", true, false) };
        assert!(h.scan("s", vec![v("a", false, false), v("fresh", true, false), hidden], now).is_empty(), "a new hidden channel counted as a gain");
        assert_eq!(h.scan("s", vec![v("a", false, false), v("fresh", true, false), v("late", true, false)], now), vec!["late".to_string()]);
    }

    #[test]
    fn stale_tail_queues_one_catch_up_from_another_identity_before_the_fill() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("c", false, true)], now);
        h.catch_after_tail("s", "c", &["m1".to_string()]);
        let out = tick(&mut h, &World::default(), now);
        assert_eq!(wants(&out), vec![("s/c".into(), Want::CatchBut(vec!["m1".into()]))]);
        let mut w = World::default();
        w.catch.insert(("s".into(), "c".into()));
        assert!(tick(&mut h, &w, now + fill_gap(false)).is_empty(), "a fill page before the owed catch-up ended");
        assert_eq!(wants(&tick(&mut h, &World::default(), now + fill_gap(false) * 2)), vec![("s/c".into(), Want::Fill)]);
    }

    /// t14c: the sibling of ours whose Welcome let us in owes one catch-up per channel,
    /// sent only once the channel no longer waits for its tail (never beside it, never
    /// while another catch-up is under way) and only once.
    #[test]
    fn the_welcoming_siblings_catch_up_waits_for_the_tail() {
        let k = |c: &str| ("s".to_string(), c.to_string());
        let from = |c: &str| (format!("s/{c}"), Want::CatchFrom("d1".into()));
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("c", true, false), v("held", false, false), v("claimed", true, false)], now);
        for c in ["c", "held", "claimed"] {
            h.owe_welcomer("s", c, "d1");
        }
        h.catch_after_tail("s", "held", &["m1".to_string()]);
        let busy = World { catch: [k("held")].into(), tails: [k("c"), k("claimed")].into(), ..World::default() };
        assert!(tick(&mut h, &busy, now).is_empty(), "the welcomer was asked beside a catch-up under way");
        assert_eq!(
            wants(&tick(&mut h, &World::default(), now)),
            vec![("s/held".into(), Want::CatchBut(vec!["m1".into()])), ("s/c".into(), Want::Tail), ("s/claimed".into(), Want::Tail)],
            "the welcomer was asked in the tick an S1 catch-up went out, or beside a tail",
        );
        let claimed = World { catch: [k("held")].into(), claims: [k("claimed")].into(), tails: [k("c")].into(), ..World::default() };
        assert_eq!(wants(&tick(&mut h, &claimed, now)), vec![from("claimed"), ("s/claimed".into(), Want::Confirm)], "a claimed start no longer waits");
        let quiet = World { fill: [k("claimed")].into(), tails: [k("c")].into(), ..World::default() };
        assert_eq!(wants(&tick(&mut h, &quiet, now)), vec![from("held")], "a channel holding rows waits for no tail");
        h.settle("s", "c", None);
        let quiet = World { fill: [k("claimed")].into(), ..World::default() };
        assert_eq!(wants(&tick(&mut h, &quiet, now)), vec![from("c")], "a settled tail");
        assert!(tick(&mut h, &quiet, now).is_empty(), "the welcomer was asked twice");
        h.owe_welcomer("gone", "c", "d1");
        h.retain_servers(&["s".to_string()]);
        h.scan("gone", vec![v("c", false, false)], now);
        assert!(tick(&mut h, &quiet, now).is_empty(), "a server we left still owed its welcomer");
    }

    #[test]
    fn confirmations_go_out_at_once() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("c", false, false)], now);
        let mut w = World::default();
        w.claims.insert(("s".into(), "c".into()));
        assert_eq!(wants(&tick(&mut h, &w, now)), vec![("s/c".into(), Want::Confirm)]);
    }

    #[test]
    fn completions_batch_per_server_and_the_open_channel_flushes_now() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.landed("s", 5, Urgency::Background, now);
        h.landed("s", 7, Urgency::Tail, now);
        assert!(h.flush(now, false).is_empty());
        assert_eq!(h.flush(now + FLUSH_TAILS, false), vec![("s".to_string(), 12)]);
        h.landed("s", 3, Urgency::Background, now + FLUSH_TAILS);
        assert!(h.flush(now + FLUSH_TAILS * 2, false).is_empty(), "two background completions inside the batch window");
        h.landed("s", 1, Urgency::Now, now + FLUSH_TAILS * 2);
        assert_eq!(h.flush(now + FLUSH_TAILS * 2, false), vec![("s".to_string(), 4)], "an open channel's page waited");
    }

    #[test]
    fn a_tail_with_nobody_left_never_blocks_the_servers_fill() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.scan("s", vec![v("t", true, false), v("h", false, true)], now);
        h.settle("s", "t", Some(1));
        assert_eq!(wants(&tick(&mut h, &World::default(), now)), vec![("s/h".into(), Want::Fill)]);
    }

    #[test]
    fn scans_wait_for_a_ready_room_and_a_session_loss_reads_again() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        let held = vec!["s".to_string()];
        assert!(h.scans_due(now, &|_| false, &held).is_empty(), "scanned before the room had a holder");
        assert_eq!(h.scans_due(now, &|_| true, &held), held);
        h.scan("s", vec![], now);
        assert!(h.scans_due(now, &|_| true, &held).is_empty());
        h.went_away();
        assert_eq!(h.scans_due(now, &|_| true, &held), held);
    }

    // e15-fillbar
    fn page(h: &mut HistoryFill, served: usize, new_rows: u32, below: Option<i64>, now: Instant) -> Option<FillLine> {
        h.line_page("s", "c", served, new_rows, below, || panic!("a line under way read its span again"), now)
    }

    #[test]
    fn a_fill_line_counts_new_rows_and_comes_down_its_span() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        let first = h.line_page("s", "c", 200, 200, Some(9_000), || (10_000, Some(0)), now);
        assert_eq!(first, Some(FillLine { rows: 200, reached: Some(0.1), done: false }));
        let next = page(&mut h, 200, 150, Some(5_000), now);
        assert_eq!(next, Some(FillLine { rows: 350, reached: Some(0.5), done: false }), "rows add up and the span is read once");
    }

    #[test]
    fn rows_a_page_brought_again_never_count() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.line_page("s", "c", 100, 100, Some(9_000), || (10_000, Some(0)), now);
        assert_eq!(page(&mut h, 100, 0, Some(9_000), now).map(|l| l.rows), Some(100), "a page of rows already held counted");
    }

    #[test]
    fn a_fill_line_never_goes_backwards() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.line_page("s", "c", 10, 10, Some(4_000), || (10_000, Some(0)), now);
        assert_eq!(page(&mut h, 10, 10, Some(8_000), now).and_then(|l| l.reached), Some(0.6), "a higher top moved the line back");
        assert_eq!(page(&mut h, 10, 10, Some(i64::MAX), now).and_then(|l| l.reached), Some(0.6), "an eager top moved the line back");
        assert_eq!(page(&mut h, 10, 10, Some(-5_000), now).and_then(|l| l.reached), Some(1.0), "a top below the span passed the end");
    }

    #[test]
    fn no_lowest_point_means_no_fraction() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        let line = h.line_page("s", "c", 10, 10, Some(9_000), || (10_000, None), now);
        assert_eq!(line, Some(FillLine { rows: 10, reached: None, done: false }));
        let mut h = HistoryFill::default();
        let line = h.line_page("s", "c", 10, 10, Some(9_000), || (10_000, Some(10_000)), now);
        assert_eq!(line.and_then(|l| l.reached), None, "a lowest point at the top is no span");
        let mut h = HistoryFill::default();
        let line = h.line_page("s", "c", 10, 10, Some(i64::MAX), || (10_000, Some(0)), now);
        assert_eq!(line.and_then(|l| l.reached), Some(0.0), "an eager hole came down some way");
    }

    #[test]
    fn an_empty_page_starts_no_line_and_a_closed_hole_ends_it() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        assert_eq!(h.line_page("s", "c", 0, 0, Some(9_000), || (10_000, Some(0)), now), None);
        h.line_page("s", "c", 5, 5, Some(9_000), || (10_000, Some(0)), now);
        assert_eq!(page(&mut h, 3, 3, None, now), Some(FillLine { rows: 8, reached: Some(1.0), done: true }));
        let again = h.line_page("s", "c", 4, 4, Some(9_500), || (9_800, None), now);
        assert_eq!(again, Some(FillLine { rows: 4, reached: None, done: false }), "the next fill starts afresh");
    }

    /// `lines_ended` with its once-a-second gate open.
    fn sweep(h: &mut HistoryFill, now: Instant, open: &dyn Fn(&str, &str) -> bool, flight: &dyn Fn(&str, &str) -> bool) -> Vec<(String, String, FillLine)> {
        h.line_swept = None;
        h.lines_ended(now, open, flight)
    }

    #[test]
    fn a_stalled_or_closed_fill_ends_its_line() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.line_page("s", "c", 5, 5, Some(9_000), || (10_000, Some(0)), now);
        let open = |_: &str, _: &str| true;
        let idle = |_: &str, _: &str| false;
        assert!(sweep(&mut h, now + LINE_STALL - Duration::from_millis(1), &open, &idle).is_empty(), "ended before the stall");
        assert!(sweep(&mut h, now + LINE_STALL, &open, &|_, _| true).is_empty(), "a fill in flight ended");
        h.landed("s", 1, Urgency::Background, now + Duration::from_secs(10));
        assert!(sweep(&mut h, now + LINE_STALL, &open, &idle).is_empty(), "the server's fill went on, yet the line ended");
        let ended = sweep(&mut h, now + Duration::from_secs(10) + LINE_STALL, &open, &idle);
        assert_eq!(ended, vec![("s".to_string(), "c".to_string(), FillLine { rows: 5, reached: Some(0.1), done: true })]);
        h.line_page("s", "c", 5, 5, Some(9_000), || (10_000, Some(0)), now);
        assert_eq!(sweep(&mut h, now, &|_, _| false, &|_, _| true).len(), 1, "a hole closed another way kept its line");
        assert!(sweep(&mut h, now, &|_, _| false, &|_, _| true).is_empty(), "an ended line ended twice");
    }

    #[test]
    fn live_lines_are_swept_at_most_once_a_second() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.line_page("s", "c", 5, 5, Some(9_000), || (10_000, Some(0)), now);
        let reads = std::cell::Cell::new(0);
        let closed = |_: &str, _: &str| {
            reads.set(reads.get() + 1);
            false
        };
        let busy = |_: &str, _: &str| true;
        assert_eq!(h.lines_ended(now, &|_, _| true, &busy), vec![], "an open hole in flight ended");
        assert!(h.lines_ended(now + LINE_SWEEP - Duration::from_millis(1), &closed, &busy).is_empty(), "swept again within the second");
        assert_eq!(reads.get(), 0, "the store was read between sweeps");
        assert_eq!(h.lines_ended(now + LINE_SWEEP, &closed, &busy).len(), 1, "the next sweep missed the closed hole");
    }

    #[test]
    fn a_server_no_longer_held_ends_its_lines() {
        let mut h = HistoryFill::default();
        let now = Instant::now();
        h.line_page("kept", "c", 5, 5, Some(9_000), || (10_000, Some(0)), now);
        h.line_page("gone", "a", 7, 7, Some(9_000), || (10_000, None), now);
        let ended = h.retain_servers(&["kept".to_string()]);
        assert_eq!(ended, vec![("gone".to_string(), "a".to_string(), FillLine { rows: 7, reached: None, done: true })], "a left server's line stayed on screen");
        assert!(h.retain_servers(&["kept".to_string()]).is_empty(), "a held server's line ended, or one ended twice");
        let kept = h.line_page("kept", "c", 1, 1, Some(8_000), || panic!("the kept line began again"), now);
        assert_eq!(kept.map(|l| l.rows), Some(6), "the kept line was touched");
    }
}
