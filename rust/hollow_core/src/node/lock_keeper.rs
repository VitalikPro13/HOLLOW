//! A member's side of the join lock (`join_lock`): the owner makes the first lock,
//! an owner, admin or mod moves it when someone who held a key lost the right to (a
//! member left or lost its rank, or one device of a member identity was removed),
//! every member puts the chain back on a relay that forgot it, the owner compacts
//! it and resets a fork, and whoever holds the change key hands it to every counted
//! device of every owner, admin and mod that lacks it. Every link we make carries
//! our device's proof, so the relay judges it by server authority over our rosters.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::crdt::operations::{CrdtPayload, JoinSecret};
use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use super::join_lock::{self, LockLink, NewLock};
use super::types::{ServerStates, Since, WsCmdTx, WsRoomPeers};
use super::ws_client::WsCommand;

/// How long the relay's chain as we last read it is good enough to build on.
const VIEW_FRESH: Duration = Duration::from_secs(30);
/// How often we read it again anyway: a fork someone else put there shows up.
const VIEW_REFRESH: Duration = Duration::from_secs(600);
/// Between two asks for one server's chain.
const ASK_GAP: Duration = Duration::from_secs(10);
/// An offer the relay has not answered by then is given up on.
const PUT_TIMEOUT: Duration = Duration::from_secs(30);
/// Before the owner resets a lock nobody here can move, or a mod extends the one
/// before it: an op for a lock the relay took reaches us far sooner.
#[cfg(not(test))]
const RESET_GRACE: Duration = Duration::from_secs(60);
#[cfg(test)]
const RESET_GRACE: Duration = Duration::from_secs(5);
/// Each online owner, admin or mod waits its place times this before moving a due
/// lock, so one of them does it rather than all at once.
const STAGGER: Duration = Duration::from_secs(3);
/// Between two grant ops for one server.
#[cfg(not(test))]
const GRANT_GAP: Duration = Duration::from_secs(60);
#[cfg(test)]
const GRANT_GAP: Duration = Duration::from_secs(8);
/// After the relay refused a new lock, and after it refused our chain.
const RETRY_LOCK: Duration = Duration::from_secs(5);
const RETRY_CHAIN: Duration = Duration::from_secs(60);
/// After the relay refused our extension of an older lock: its newest is alive.
#[cfg(not(test))]
const RETRY_FORK: Duration = Duration::from_secs(600);
#[cfg(test)]
const RETRY_FORK: Duration = Duration::from_secs(3);
/// The longest wait between offers the relay keeps not holding: each miss in a row
/// doubles the wait, so a relay that never keeps our lock (one that drops the device
/// proof, or refuses it for any reason) hears one offer per this, not one per answer.
const RETRY_MAX: Duration = Duration::from_secs(600);
/// Between two lock moves one identity's device removals cause in one server, so a
/// member linking and removing its own devices cannot churn the lock. A mod's move
/// ahead of removing its own device never waits for it (N12b).
#[cfg(not(test))]
pub(crate) const REMOVAL_GAP: Duration = Duration::from_secs(600);
#[cfg(test)]
pub(crate) const REMOVAL_GAP: Duration = Duration::from_secs(8);
/// Between two owner re-signings of a base the relay holds without a counted proof.
const RESIGN_GAP: Duration = Duration::from_secs(600);
/// Device removals noted in one loop turn before the keeper reads them.
const NOTED_MAX: usize = 4096;
/// A door set before this moves once more where a member lost a device: the builds before
/// kept no due move over a stop, and nothing stored tells which servers that hit. The
/// first day after the release of 0.16, the first build that keeps them (2027-01-02 UTC). Not
/// before the release: too early leaves servers out, too late costs one needless move.
#[cfg_attr(test, allow(dead_code))]
const ONCE_FROM_MS: u64 = 1_798_848_000_000;
/// The staff apps of one server spread that move over this, so one of them makes it.
#[cfg(not(test))]
const ONCE_SPREAD: Duration = Duration::from_secs(1800);
#[cfg(test)]
const ONCE_SPREAD: Duration = Duration::from_secs(1);
/// `app_settings` prefix of the servers whose one move is made, by server.
pub(crate) const ONCE_PREFIX: &str = "lock_once:";

/// TEST-ONLY: [`ONCE_FROM_MS`] for this process; 0 = no door is old enough.
#[cfg(test)]
pub(crate) static ONCE_FROM_FOR_TEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
fn once_from_ms() -> u64 {
    ONCE_FROM_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed)
}
#[cfg(not(test))]
fn once_from_ms() -> u64 {
    ONCE_FROM_MS
}

/// The keys a member moves the lock with: the master signs owner bases and stands
/// for the identity, the device proves which device made a link and opens its grants.
#[derive(Clone, Copy)]
pub(crate) struct LockKeys<'a> {
    pub master: &'a NativeKeypair,
    pub device: &'a NativeKeypair,
}

/// A removed device, and the identity it left when the roster path knows it (a
/// recovery drops devices without a removal, so no resolver mark names their identity).
type Noted = (Option<String>, String);

/// Per node loop: our device key for signing outside the keeper, and the device
/// removals the roster paths noted since the last tick.
struct LoopLocal {
    device: NativeKeypair,
    noted: RefCell<Vec<Noted>>,
}

tokio::task_local! {
    static LOOP_LOCAL: LoopLocal;
}

/// Run a node's event loop with its device key and removal notes in scope.
pub(crate) fn with_loop_device<F: std::future::Future>(device: NativeKeypair, loop_: F) -> impl std::future::Future<Output = F::Output> {
    LOOP_LOCAL.scope(LoopLocal { device, noted: RefCell::new(Vec::new()) }, loop_)
}

/// Devices a roster fold just removed: each member identity's servers move their lock.
pub(crate) fn note_removed_devices(devices: &[String]) {
    note(devices.iter().map(|d| (None, d.clone())));
}

/// Devices a recovery of `master` stopped counting (DEVICE_PROOF section 12 item 9):
/// they move the lock as a removal does.
pub(crate) fn note_dropped_devices(master: &str, devices: &[String]) {
    note(devices.iter().map(|d| (Some(master.to_string()), d.clone())));
}

fn note(devices: impl Iterator<Item = Noted>) {
    let _ = LOOP_LOCAL.try_with(|l| {
        let mut noted = l.noted.borrow_mut();
        let room = NOTED_MAX.saturating_sub(noted.len());
        noted.extend(devices.take(room));
    });
}

/// Run `f` with a loop scope of its own and hand back what it noted. Tests only.
#[cfg(test)]
pub(crate) async fn noted_while<F: std::future::Future>(f: F) -> (F::Output, Vec<(Option<String>, String)>) {
    let device = NativeKeypair::from_secret_bytes(&[0xee; 32]);
    LOOP_LOCAL.scope(LoopLocal { device, noted: RefCell::new(Vec::new()) }, async { (f.await, take_noted()) }).await
}

fn take_noted() -> Vec<Noted> {
    LOOP_LOCAL.try_with(|l| std::mem::take(&mut *l.noted.borrow_mut())).unwrap_or_default()
}

/// The device id of the node whose loop runs this task. Tests only.
#[cfg(test)]
pub(crate) fn loop_device_id() -> Option<String> {
    LOOP_LOCAL.try_with(|l| l.device.peer_id()).ok()
}

fn loop_device() -> Option<NativeKeypair> {
    LOOP_LOCAL.try_with(|l| l.device.clone()).ok()
}

/// What we offered the relay and wait to hear about.
enum Offer {
    /// A new lock: its secrets become the op once the relay takes it.
    Lock(NewLock),
    /// A new lock extending an older one past a dead newest lock (`join_lock::relay_put`).
    Fork(NewLock),
    /// The chain our state holds: nothing to write after.
    Chain,
    /// The owner's signature on the newest lock: written as an op once taken, so
    /// every member republishes the short chain.
    Compact(LockLink),
}

struct InFlight {
    offer: Offer,
    at: Instant,
}

/// Device removals of member identities a server's lock has not moved past yet. A
/// door minted while the device's MLS leaf was still in a group of the server reached
/// it, so only a door newer than the one we held once no group listed its leaf counts.
struct RemovalDue {
    /// Per removed device: that newest door, `None` while a group still lists its leaf.
    devices: BTreeMap<String, Option<u64>>,
    /// The same for every device past `DUE_DEVICES_MAX`, judged by any leaf a due
    /// identity's roster removed; `Some(None)` again on each one noted.
    overflow: Option<Option<u64>>,
    masters: BTreeSet<String>,
    /// No move for them before this (`REMOVAL_GAP` per identity).
    not_before: Instant,
    /// Our offer in flight is this entry's.
    asked: bool,
    /// Moves made for this entry that left it open.
    landed: u32,
}

/// Removed devices one server's entry names; more fall into its overflow.
const DUE_DEVICES_MAX: usize = 256;

/// `app_settings` key of the due removals per server, so a stop during the wait for a
/// leaf or for `REMOVAL_GAP` forgets none. This device's own, never in a copy.
pub(crate) const DUE_SETTING: &str = "lock_due";

/// A [`RemovalDue`] as stored. Its wait is not: a restart moves a ready lock at once.
#[derive(Default, Serialize, Deserialize)]
struct StoredDue {
    #[serde(default)]
    devices: BTreeMap<String, Option<u64>>,
    #[serde(default)]
    masters: BTreeSet<String>,
    /// Devices past `DUE_DEVICES_MAX` were due: read back, they wait for a leaf anew.
    #[serde(default)]
    overflow: bool,
}

impl From<&RemovalDue> for StoredDue {
    fn from(due: &RemovalDue) -> Self {
        Self { devices: due.devices.clone(), masters: due.masters.clone(), overflow: due.overflow.is_some() }
    }
}

impl From<StoredDue> for RemovalDue {
    fn from(stored: StoredDue) -> Self {
        Self {
            devices: stored.devices,
            overflow: stored.overflow.then_some(None),
            masters: stored.masters,
            ..Self::new(Instant::now())
        }
    }
}

/// Whether a lock moved past `door_n` after the removed leaf was out.
fn door_settled(door_n: &Option<u64>, newest: u64) -> bool {
    door_n.is_some_and(|n| newest > n)
}

impl RemovalDue {
    fn new(now: Instant) -> Self {
        Self { devices: BTreeMap::new(), overflow: None, masters: BTreeSet::new(), not_before: now, asked: false, landed: 0 }
    }

    /// A move made for this entry landed. Whatever keeps it open, from the second on it
    /// gets one per `REMOVAL_GAP`: an entry nothing settles never takes the lock's every
    /// turn from the owner's compaction and the moves a kick, ban or reset needs.
    fn move_landed(&mut self) {
        self.landed = self.landed.saturating_add(1);
        if self.landed >= 2 {
            self.not_before = self.not_before.max(Instant::now() + REMOVAL_GAP);
        }
    }

    /// The devices noted here that a due identity counts again, while no due identity
    /// that removed them still leaves them out: a recovery brought them back, or a mutual
    /// removal went their way. They hold their door by right.
    fn counted_again(&self, authorities: &mut Authorities) -> BTreeSet<String> {
        let mut back = BTreeSet::new();
        for master in &self.masters {
            let counted = authorities.counted(master).unwrap_or_default();
            back.extend(counted.iter().filter(|d| self.devices.contains_key(*d)).cloned());
        }
        back.retain(|d| !super::resolver::revokers_of(d).iter().any(|m| self.masters.contains(m) && authorities.uncounted(m, d)));
        back
    }

    /// How many still wait for a leaf to leave.
    fn waiting(&self) -> usize {
        self.devices.values().chain(self.overflow.as_ref()).filter(|n| n.is_none()).count()
    }

    /// A removed device joins the due, waiting for its leaf to leave again if noted before.
    fn note(&mut self, device: &str) {
        if self.devices.len() < DUE_DEVICES_MAX || self.devices.contains_key(device) {
            self.devices.insert(device.to_string(), None);
        } else {
            self.overflow = Some(None);
        }
    }

    /// Against the newest door we hold and the server's MLS leaves (`removed_leaf` = a leaf
    /// a due identity's roster removed): whether every removal is settled, and whether
    /// one waits on a move now that its leaf is out.
    fn judge(&mut self, newest: u64, listed: &[String], removed_leaf: impl Fn(&str) -> bool) -> (bool, bool) {
        for (device, door_n) in self.devices.iter_mut() {
            if door_n.is_none() && !listed.contains(device) {
                *door_n = Some(newest);
            }
        }
        if self.overflow == Some(None) && !listed.iter().any(|leaf| removed_leaf(leaf)) {
            self.overflow = Some(Some(newest));
        }
        let moved = self.devices.values().chain(self.overflow.as_ref()).all(|n| door_settled(n, newest));
        let ready = self.devices.values().chain(self.overflow.as_ref()).any(|n| n.is_some() && !door_settled(n, newest));
        (moved, ready)
    }
}

#[derive(Default)]
pub(crate) struct LockKeeper {
    /// The relay's chain per server as we last verified it (empty = none), and when.
    views: HashMap<String, (Vec<LockLink>, Instant)>,
    asked: HashMap<String, Instant>,
    in_flight: HashMap<String, InFlight>,
    due_since: HashMap<String, Since>,
    stuck_since: HashMap<String, Since>,
    granted_at: HashMap<String, Instant>,
    /// No offer to the relay for a server before this.
    quiet_until: HashMap<String, Instant>,
    removal_due: HashMap<String, RemovalDue>,
    /// `removal_due` as last read or written under [`DUE_SETTING`]: empty = no row,
    /// `None` = not read yet.
    due_saved: Option<String>,
    /// `removal_due` moved on from `due_saved`.
    due_changed: bool,
    /// (identity, device) a recovery dropped, noted here and still stored as unnoted.
    dropped_noted: Vec<(String, String)>,
    /// Servers whose door is older than [`ONCE_FROM_MS`], each with when its one move is
    /// due and the newest door when that wait began.
    once: BTreeMap<String, Option<(Instant, u64)>>,
    /// Those whose wait is over, as last looked at.
    once_ready: BTreeSet<String>,
    /// Who had lost a device when this run started ([`lost_identities`]), once read.
    once_lost: Arc<OnceLock<HashMap<String, i64>>>,
    /// (server, identity) -> when a lock move for that identity's device removals landed.
    removal_moved: HashMap<(String, String), Instant>,
    /// Servers where our move ahead of removing a device of ours waits on the relay.
    pre_removal: BTreeSet<String>,
    resigned_at: HashMap<String, Instant>,
    /// Offers in a row the relay did not end up holding, the relay's newest lock number
    /// at the first of them, and when the last one's wait ends.
    misses: HashMap<String, (u32, u64, Instant)>,
    authorities: Authorities,
    /// Servers a fresh install of ours restores from witnesses (F5 note 3.3).
    restoring: BTreeSet<String>,
}

/// Server authority per identity over its stored roster (`Roster::authority`): who the
/// relay lets write lock links, and so who gets a change key. Read again only once that
/// identity's stored roster changed (`roster_book::revision`), so a busy resolver costs
/// no store reads.
#[derive(Default)]
struct Authorities {
    store: Option<(String, String)>,
    /// master -> (roster revision, last use, counted devices best rank first);
    /// `None` = no roster held.
    held: HashMap<String, (u64, u64, Option<Vec<String>>)>,
    uses: u64,
    /// Store reads so far.
    loads: u64,
}

/// Identities [`Authorities`] keeps at once; past it the least recently used goes.
const AUTHORITIES_HELD: usize = 1024;

impl Authorities {
    fn counted(&mut self, master: &str) -> Option<&[String]> {
        let revision = super::roster_book::revision(master);
        self.uses += 1;
        let uses = self.uses;
        match self.held.get_mut(master) {
            Some((at, used, _)) if *at == revision => *used = uses,
            _ => {
                self.loads += 1;
                let stored = self.store.as_ref().and_then(|(db, pass)| {
                    crate::storage::MessageStore::lease(db, pass).ok()?.load_roster(master).ok().flatten()
                });
                let counted = stored.filter(|r| r.master == master).map(|r| r.reverified().counted_by_rank());
                if self.held.len() >= AUTHORITIES_HELD
                    && !self.held.contains_key(master)
                    && let Some(oldest) = self.held.iter().min_by_key(|(_, (_, used, _))| *used).map(|(m, _)| m.clone())
                {
                    self.held.remove(&oldest);
                }
                self.held.insert(master.to_string(), (revision, uses, counted));
            }
        }
        self.held.get(master).and_then(|(_, _, c)| c.as_deref())
    }

    /// Whether a lock link `device` made for `master` stopped counting: by the stored
    /// roster's authority, else by the resolver's removals.
    fn uncounted(&mut self, master: &str, device: &str) -> bool {
        match self.counted(master) {
            Some(counted) => !counted.iter().any(|d| d == device),
            None => super::resolver::is_revoked_by(master, device),
        }
    }

    /// The devices of `master` a change key is sealed to, at most `GRANT_DEVICES`, best
    /// rank first: those authority counts, else (no roster held) those our resolver
    /// places, the master's own id only when its roster counts it a device (G1), never a
    /// removed device.
    fn grant_devices(&mut self, master: &str) -> Vec<String> {
        if let Some(counted) = self.counted(master) {
            return counted.iter().take(join_lock::GRANT_DEVICES).cloned().collect();
        }
        grant_devices(master)
    }
}

/// The owner id the relay keys a server's chain by.
fn lookup_owner(state: &ServerState) -> Option<String> {
    state.anchor_owner()
}

impl LockKeeper {
    /// Judge devices by the rosters stored here (a keeper without a store judges by the
    /// resolver alone).
    pub(crate) fn read_rosters(&mut self, db_path: &str, db_passphrase: &str) {
        self.authorities.store = Some((db_path.to_string(), db_passphrase.to_string()));
    }

    /// The relay did not end up holding what we offered `server_id`: no offer before a
    /// wait that doubles with each miss in a row, from `base` up to `RETRY_MAX`. A streak
    /// with no miss for `RETRY_MAX` after its wait ended is forgotten.
    fn missed(&mut self, server_id: &str, base: Duration) {
        let now = Instant::now();
        if self.misses.get(server_id).is_some_and(|(_, _, until)| now >= *until + RETRY_MAX) {
            self.misses.remove(server_id);
        }
        let tip_n = self.relay_tip(server_id).map_or(0, |t| t.n);
        let (count, _, until) = self.misses.entry(server_id.to_string()).or_insert((0, tip_n, now));
        let wait = base.saturating_mul(1u32 << (*count).min(16)).min(RETRY_MAX.max(base));
        *count = count.saturating_add(1);
        *until = now + wait;
        self.quiet_until.insert(server_id.to_string(), now + wait);
    }

    /// A new relay connection: it may hold nothing we saw before, so read it afresh.
    pub(crate) fn on_connected(&mut self, server_states: &ServerStates, local_master: &str, ws_cmd_tx: &WsCmdTx) {
        self.views.clear();
        self.in_flight.clear();
        self.asked.clear();
        // Another relay, or this one restarted: what it refused before says nothing now.
        self.misses.clear();
        self.quiet_until.clear();
        self.reread(server_states, local_master, ws_cmd_tx);
    }

    /// Read every chain of a server we are in again, keeping what we know: a resumed
    /// session whose ring overflowed may have missed a lock move.
    pub(crate) fn reread(&mut self, server_states: &ServerStates, local_master: &str, ws_cmd_tx: &WsCmdTx) {
        let locks: Vec<(String, String)> = server_states
            .iter()
            .filter(|(_, s)| !s.is_deleted() && s.is_member(local_master))
            .filter_map(|(id, s)| Some((id.clone(), lookup_owner(s)?)))
            .collect();
        let now = Instant::now();
        for (id, _) in &locks {
            self.asked.insert(id.clone(), now);
        }
        for chunk in locks.chunks(64) {
            let _ = ws_cmd_tx.send(WsCommand::LockGet { locks: chunk.to_vec() });
        }
    }

    /// Read, never write, the chains of `asking`, the servers a recovery hold leaves us
    /// uncounted in and we ask the owner about (HOL-SEC-286): an owner's lock move past
    /// us is news of its settling, and only a counted member's tick reads otherwise. At
    /// most once per [`ASK_GAP`] a server, never while an offer to it waits out a miss.
    pub(crate) fn read_in_question<'a>(
        &mut self,
        server_states: &ServerStates,
        asking: impl Iterator<Item = &'a String>,
        local_master: &str,
        ws_cmd_tx: &WsCmdTx,
    ) {
        let now = Instant::now();
        let due: Vec<(String, String)> = asking
            .filter_map(|server_id| {
                let state = server_states.get(server_id)?;
                let reads = !state.is_deleted()
                    && super::settled_out::in_question(state, local_master)
                    && self.asked.get(server_id).is_none_or(|t| now.saturating_duration_since(*t) >= ASK_GAP)
                    && self.quiet_until.get(server_id).is_none_or(|t| now >= *t);
                if !reads {
                    return None;
                }
                Some((server_id.clone(), lookup_owner(state)?))
            })
            .collect();
        for (server_id, _) in &due {
            self.asked.insert(server_id.clone(), now);
        }
        for chunk in due.chunks(64) {
            let _ = ws_cmd_tx.send(WsCommand::LockGet { locks: chunk.to_vec() });
        }
    }

    /// A server we just made or joined: read its chain now rather than on the next
    /// connection.
    pub(crate) fn watch(&mut self, server_id: &str, owner: &str, ws_cmd_tx: &WsCmdTx) {
        self.asked.remove(server_id);
        self.ask(ws_cmd_tx, server_id, owner);
    }

    /// The newest lock of the relay's chain for a server, as we last verified it.
    pub(crate) fn relay_tip(&self, server_id: &str) -> Option<&LockLink> {
        self.views.get(server_id).and_then(|(links, _)| links.last())
    }

    /// Someone who held a key was just removed by us: move the lock on the next tick.
    pub(crate) fn nudge(&mut self, server_id: &str) {
        self.due_since.insert(server_id.to_string(), Since::LongAgo);
    }

    /// Devices a roster fold removed or a recovery dropped: every server of each identity
    /// that lost one moves its lock, so no such device keeps the door or a change key.
    fn note_removals(&mut self, server_states: &ServerStates, devices: &[Noted]) {
        for (named, device) in devices {
            let mut masters = super::resolver::revokers_of(device);
            masters.extend(named.iter().filter(|m| !masters.contains(m)).cloned().collect::<Vec<_>>());
            if let Some(master) = named {
                self.dropped_noted.push((master.clone(), device.clone()));
            }
            for master in masters {
                for (server_id, state) in server_states {
                    if !state.is_deleted() && state.is_member(&master) {
                        self.note_due(server_id, &master, device);
                    }
                }
            }
        }
    }

    fn note_due(&mut self, server_id: &str, master: &str, device: &str) {
        let gap_ends = self.removal_moved.get(&(server_id.to_string(), master.to_string())).map(|t| *t + REMOVAL_GAP);
        let due = self.removal_due.entry(server_id.to_string()).or_insert_with(|| RemovalDue::new(Instant::now()));
        due.note(device);
        due.masters.insert(master.to_string());
        if let Some(t) = gap_ends {
            due.not_before = due.not_before.max(t);
        }
        self.due_changed = true;
    }

    /// The removals the roster paths noted since the last look, written down at once:
    /// another member's commit may take the leaf out before our next tick.
    pub(crate) fn note_now(&mut self, server_states: &ServerStates) {
        let noted = take_noted();
        if !noted.is_empty() {
            self.note_removals(server_states, &noted);
            self.save_due(server_states);
        }
    }

    /// At a start: the removals the last run still owed a move for, and those it stopped
    /// too soon to note. A recovery's are stored with its roster; a removal's evidence is
    /// the device's leaf still listed, in that server only: another may have settled the
    /// same device long ago.
    pub(crate) fn resume_due(&mut self, server_states: &ServerStates, local: &str, leaves: &dyn Fn(&str) -> Vec<String>) {
        self.read_due();
        let dropped: Vec<Noted> = self
            .authorities
            .store
            .as_ref()
            .and_then(|(db, pass)| Some(crate::storage::MessageStore::lease(db, pass).ok()?.roster_dropped(None)))
            .unwrap_or_default()
            .into_iter()
            .map(|(master, device)| (Some(master), device))
            .collect();
        self.note_removals(server_states, &dropped);
        for (server_id, state) in server_states.iter().filter(|(_, s)| !s.is_deleted()) {
            for leaf in leaves(server_id) {
                for master in super::resolver::revokers_of(&leaf).iter().filter(|m| state.is_member(m)) {
                    self.note_due(server_id, master, &leaf);
                }
            }
        }
        self.open_once(server_states, local);
    }

    /// Whether the stored row is known: read at the start, or here when that failed, so
    /// no write replaces a row nobody read. What was noted since stays as it is.
    fn read_due(&mut self) -> bool {
        if self.due_saved.is_some() {
            return true;
        }
        let Some((db, pass)) = &self.authorities.store else { return false };
        let row = match crate::storage::MessageStore::lease(db, pass).and_then(|store| store.load_setting(DUE_SETTING)) {
            Ok(row) => row.unwrap_or_default(),
            Err(e) => {
                hollow_log!("[HOLLOW-CRDT] Could not read the join lock moves that are due: {e}");
                return false;
            }
        };
        let entries: BTreeMap<String, serde_json::Value> = serde_json::from_str(&row).unwrap_or_default();
        for (server_id, entry) in entries {
            let Ok(stored) = serde_json::from_value::<StoredDue>(entry) else {
                hollow_log!("[HOLLOW-CRDT] Dropped a due join lock move of {server_id} that does not read");
                continue;
            };
            let read = RemovalDue::from(stored);
            let Some(due) = self.removal_due.get_mut(&server_id) else {
                self.removal_due.insert(server_id, read);
                continue;
            };
            for (device, door_n) in read.devices {
                due.devices.entry(device).or_insert(door_n);
            }
            due.masters.extend(read.masters);
            due.overflow = due.overflow.or(read.overflow);
        }
        self.due_saved = Some(row);
        true
    }

    /// Write what is due when it changed, without the servers we no longer hold, then
    /// forget the stored drops it now covers. A write that fails is tried again.
    fn save_due(&mut self, server_states: &ServerStates) {
        let held = self.removal_due.len();
        self.removal_due.retain(|server_id, _| server_states.get(server_id).is_some_and(|s| !s.is_deleted()));
        self.due_changed |= self.removal_due.len() != held;
        if !(self.due_changed || !self.dropped_noted.is_empty()) || !self.read_due() {
            return;
        }
        let Some((db, pass)) = &self.authorities.store else { return };
        let due: BTreeMap<&String, StoredDue> = self.removal_due.iter().map(|(server_id, due)| (server_id, due.into())).collect();
        let row = if due.is_empty() { String::new() } else { serde_json::to_string(&due).unwrap_or_default() };
        let written = crate::storage::MessageStore::lease(db, pass).and_then(|store| {
            if self.due_saved.as_ref() != Some(&row) {
                if row.is_empty() { store.delete_setting(DUE_SETTING)? } else { store.save_setting(DUE_SETTING, &row)? }
            }
            store.clear_roster_dropped(&self.dropped_noted)
        });
        match written {
            Ok(()) => {
                self.due_saved = Some(row);
                self.due_changed = false;
                self.dropped_noted.clear();
            }
            Err(e) => hollow_log!("[HOLLOW-CRDT] Could not keep the join lock moves that are due: {e}"),
        }
    }

    /// At a start: the servers whose door is older than [`ONCE_FROM_MS`] and whose one
    /// move is not made. Who lost a device is read off the event loop.
    fn open_once(&mut self, server_states: &ServerStates, local: &str) {
        let from = once_from_ms();
        let old = |s: &ServerState| !s.is_deleted() && s.holds_moderation(local) && s.join_lock.door_ms().is_some_and(|at| at < from);
        let mut open: BTreeSet<&String> = server_states.iter().filter(|(_, s)| old(s)).map(|(id, _)| id).collect();
        if open.is_empty() {
            return;
        }
        let Some((db, pass)) = self.authorities.store.clone() else { return };
        let marks = crate::storage::MessageStore::lease(&db, &pass).and_then(|store| store.load_settings_with_prefix(ONCE_PREFIX));
        let Ok(marks) = marks else { return };
        open.retain(|id| !marks.iter().any(|(key, _)| key.strip_prefix(ONCE_PREFIX) == Some(id.as_str())));
        if open.is_empty() {
            return;
        }
        self.once = open.into_iter().map(|id| (id.clone(), None)).collect();
        let lost = self.once_lost.clone();
        let read = move || {
            if let Ok(store) = crate::storage::MessageStore::lease(&db, &pass) {
                let _ = lost.set(lost_identities(&store));
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(read)),
            Err(_) => read(),
        }
    }

    /// Which servers' one move is due now. `steady` = this app is on screen, caught up in
    /// the server and [`groups_settled`]. A door newer than the wait's start is someone
    /// else's move, whatever its author's clock says.
    pub(crate) fn look_once(&mut self, server_states: &ServerStates, local: &str, steady: &dyn Fn(&str) -> bool) {
        if self.once.is_empty() {
            return;
        }
        let lost = self.once_lost.clone();
        let Some(lost) = lost.get() else { return };
        let (now, from) = (Instant::now(), once_from_ms());
        let (mut ready, mut moved) = (BTreeSet::new(), Vec::new());
        self.once.retain(|server_id, wait| {
            let Some(state) = server_states.get(server_id).filter(|s| !s.is_deleted()) else { return false };
            let Some(door_ms) = state.join_lock.door_ms().filter(|at| *at < from) else { return false };
            if !state.holds_moderation(local) {
                return true;
            }
            // Kept: whoever lost a device may be a member we have not heard of yet.
            if !lost.iter().any(|(master, at)| may_hold_door(state, master, door_ms, *at)) {
                return true;
            }
            // Asked last, it walks every leaf.
            if !steady(server_id) {
                return true;
            }
            let newest = state.join_lock.newest_door_id().map_or(0, |(n, _)| n);
            let spread = Duration::from_millis(super::roster_check::random_u64() % (ONCE_SPREAD.as_millis() as u64 + 1));
            let (at, door) = *wait.get_or_insert((now + spread, newest));
            if newest > door {
                moved.push(server_id.clone());
            } else if now >= at {
                ready.insert(server_id.clone());
            }
            true
        });
        self.once_ready = ready;
        for server_id in moved {
            self.once_done(&server_id);
        }
    }

    /// The one move of `server_id` is made. The mark is what ends it where our clock runs
    /// behind: the door we set would still read as older than [`ONCE_FROM_MS`].
    fn once_done(&mut self, server_id: &str) {
        self.once.remove(server_id);
        self.once_ready.remove(server_id);
        let Some((db, pass)) = &self.authorities.store else { return };
        let kept = crate::storage::MessageStore::lease(db, pass).and_then(|store| store.save_setting(&format!("{ONCE_PREFIX}{server_id}"), "1"));
        if let Err(e) = kept {
            hollow_log!("[HOLLOW-CRDT] Could not mark the one join lock move of {server_id}: {e}");
        }
    }

    /// We are about to remove a device of ours: wherever we hold the newest lock's
    /// change key, the next lock goes to the relay first, ahead of the removal on the
    /// same socket, so the removed device never extends the lock it held. Its door still
    /// reaches the device's leaf; the removal's own due moves the lock again after that.
    pub(crate) fn move_before_removal(&mut self, server_states: &ServerStates, keys: LockKeys, ws_cmd_tx: &WsCmdTx) -> usize {
        let local = keys.master.peer_id();
        let mut moved = 0;
        for (server_id, state) in server_states {
            if state.is_deleted() || !state.is_member(&local) || !state.holds_moderation(&local) || self.in_flight.contains_key(server_id) {
                continue;
            }
            let Some(owner) = lookup_owner(state) else { continue };
            let Some(tip) = self.relay_tip(server_id).cloned() else { continue };
            let Some(held) = state.join_lock.find(&tip) else { continue };
            let Some(change) = open_change(server_id, state, held, keys) else { continue };
            let Some(next) = join_lock::mint_successor(server_id, &tip, &change, &local, keys.device) else { continue };
            hollow_log!("[HOLLOW-CRDT] Moving the join lock of {server_id} to {} before removing a device of ours", next.link.n);
            self.pre_removal.insert(server_id.clone());
            self.put(ws_cmd_tx, server_id, &owner, vec![next.link.clone()], Offer::Lock(next));
            moved += 1;
        }
        moved
    }

    fn ask(&mut self, ws_cmd_tx: &WsCmdTx, server_id: &str, owner: &str) {
        if self.asked.get(server_id).is_some_and(|t| t.elapsed() < ASK_GAP) {
            return;
        }
        self.asked.insert(server_id.to_string(), Instant::now());
        let _ = ws_cmd_tx.send(WsCommand::LockGet { locks: vec![(server_id.to_string(), owner.to_string())] });
    }

    fn put(&mut self, ws_cmd_tx: &WsCmdTx, server_id: &str, owner: &str, links: Vec<LockLink>, offer: Offer) {
        self.in_flight.insert(server_id.to_string(), InFlight { offer, at: Instant::now() });
        let _ = ws_cmd_tx.send(WsCommand::LockPut { server: server_id.to_string(), owner: owner.to_string(), links });
    }

    /// The relay's chain for a server we are a member of. Returns the op to write
    /// when the relay just took a lock of ours.
    pub(crate) fn on_chain(&mut self, server_id: &str, links: Vec<LockLink>, put: Option<bool>, state: &ServerState) -> Option<CrdtPayload> {
        let owner = lookup_owner(state)?;
        if !links.is_empty() && join_lock::verify_chain(server_id, &links, Some(&owner)).is_none() {
            hollow_log!("[HOLLOW-SECURITY] The relay's join lock for {server_id} does not verify back to its owner");
            return None;
        }
        if let Some((master, device)) = links.iter().rev().find(|l| l.is_base()).and_then(|b| join_lock::link_device(server_id, b))
            && self.authorities.uncounted(&master, &device)
        {
            hollow_log!("[HOLLOW-SECURITY] The relay's join lock for {server_id} starts at a base a removed owner device made");
        }
        let tip = links.last().cloned();
        // Someone's newer lock our state holds as the relay does: the relay keeps locks.
        if let Some(t) = tip.as_ref()
            && self.misses.get(server_id).is_some_and(|(_, at_n, _)| t.n > *at_n)
            && state.join_lock.find(t).is_some_and(|held| held == t)
        {
            self.misses.remove(server_id);
        }
        self.views.insert(server_id.to_string(), (links, Instant::now()));
        let flight = self.in_flight.remove(server_id)?;
        let Some(accepted) = put else {
            // An answer to an ask, not to what we offered.
            self.in_flight.insert(server_id.to_string(), flight);
            return None;
        };
        let pre_removal = self.pre_removal.remove(server_id);
        let due_move = self.removal_due.get_mut(server_id).is_some_and(|due| std::mem::take(&mut due.asked));
        // Our view of the relay was stale. A newest lock a removed device made gives way
        // on the next tick, not after the grace; any other holder's grant is on its way.
        let removed_tip = !accepted
            && pre_removal
            && tip.as_ref().and_then(|t| join_lock::link_device(server_id, t)).is_some_and(|(m, d)| self.authorities.uncounted(&m, &d));
        let wait = match flight.offer {
            Offer::Chain => RETRY_CHAIN,
            Offer::Fork(_) => RETRY_FORK,
            _ => RETRY_LOCK,
        };
        if removed_tip {
            self.stuck_since.insert(server_id.to_string(), Since::LongAgo);
        } else if !accepted {
            self.missed(server_id, wait);
        }
        match flight.offer {
            Offer::Lock(new) | Offer::Fork(new) if accepted && tip.as_ref().is_some_and(|t| t == &new.link) => {
                hollow_log!("[HOLLOW-CRDT] The relay took join lock {} of {server_id}", new.link.n);
                self.misses.remove(server_id);
                self.due_since.remove(server_id);
                self.stuck_since.remove(server_id);
                if due_move && let Some(due) = self.removal_due.get_mut(server_id) {
                    due.move_landed();
                }
                if self.once_ready.contains(server_id) {
                    self.once_done(server_id);
                }
                Some(lock_op(server_id, &new, state, &mut self.authorities))
            }
            Offer::Compact(base) if accepted && tip.as_ref() == Some(&base) => {
                self.misses.remove(server_id);
                Some(compact_op(state, base))
            }
            Offer::Chain if accepted => None,
            _ => {
                if accepted {
                    // Taken, yet not what we offered: a relay that drops the device proof.
                    hollow_log!("[HOLLOW-CRDT] The relay answered our join lock of {server_id} with another");
                    self.missed(server_id, wait);
                } else {
                    hollow_log!("[HOLLOW-CRDT] The relay kept its own join lock of {server_id} over ours");
                }
                None
            }
        }
    }

    /// The servers our witness restore holds open now (`WitnessDesk::restoring`), and
    /// those a re-entry of ours is still fetching or completed before that restore.
    pub(crate) fn set_restoring(&mut self, servers: Vec<String>) {
        self.restoring = servers.into_iter().collect();
    }

    /// A re-entry of `server_id` starts now: the wait holds at once, not from the
    /// next batch tick (a relay chain answer ticks the server before that one).
    pub(crate) fn note_restoring(&mut self, server_id: &str) {
        self.restoring.insert(server_id.to_string());
    }

    /// One batch tick: what is due for each server we are in. Returns the ops to write.
    pub(crate) fn tick(
        &mut self,
        server_states: &ServerStates,
        keys: LockKeys,
        ws_room_peers: &WsRoomPeers,
        ws_cmd_tx: &WsCmdTx,
        leaves: &dyn Fn(&str) -> Vec<String>,
    ) -> Vec<(String, CrdtPayload)> {
        self.note_now(server_states);
        if self.due_saved.is_none() {
            self.read_due();
        }
        self.removal_moved.retain(|_, t| t.elapsed() < REMOVAL_GAP);
        let local = keys.master.peer_id();
        let unanswered: Vec<String> =
            self.in_flight.iter().filter(|(_, f)| f.at.elapsed() >= PUT_TIMEOUT).map(|(s, _)| s.clone()).collect();
        for server_id in unanswered {
            self.in_flight.remove(&server_id);
            self.missed(&server_id, RETRY_LOCK);
        }
        self.pre_removal.retain(|s| self.in_flight.contains_key(s));
        let mut ops = Vec::new();
        for (server_id, state) in server_states {
            if state.is_deleted() || !state.is_member(&local) {
                continue;
            }
            if let Some(op) = self.tick_server(server_id, state, keys, &local, ws_room_peers, ws_cmd_tx, leaves) {
                ops.push((server_id.clone(), op));
            }
        }
        // Before this tick's MLS commit can take a noted device's leaf out.
        self.save_due(server_states);
        ops
    }

    /// What is due for one server, right after the relay answered for it.
    pub(crate) fn tick_one(
        &mut self,
        server_id: &str,
        state: &ServerState,
        keys: LockKeys,
        ws_room_peers: &WsRoomPeers,
        ws_cmd_tx: &WsCmdTx,
        leaves: &dyn Fn(&str) -> Vec<String>,
    ) -> Option<CrdtPayload> {
        let local = keys.master.peer_id();
        if state.is_deleted() || !state.is_member(&local) {
            return None;
        }
        self.tick_server(server_id, state, keys, &local, ws_room_peers, ws_cmd_tx, leaves)
    }

    /// Whether a device removal waits on this server's lock now (`leaves` = every MLS
    /// leaf of the server's groups). A lock moved past the door we held once no group
    /// listed the device's leaf, holding no change key for any device a due identity
    /// removed, settles it; none moves while every removed leaf is still listed.
    fn removal_due_now(&mut self, server_id: &str, state: &ServerState, leaves: &dyn Fn(&str) -> Vec<String>) -> bool {
        let authorities = &mut self.authorities;
        let Some(due) = self.removal_due.get_mut(server_id) else { return false };
        let back = due.counted_again(authorities);
        due.devices.retain(|d, _| !back.contains(d));
        self.due_changed |= !back.is_empty();
        if due.devices.is_empty() && due.overflow.is_none() {
            self.removal_due.remove(server_id);
            return false;
        }
        let newest = state.join_lock.newest_door_id().map_or(0, |(n, _)| n);
        let masters = due.masters.clone();
        let waiting = due.waiting();
        let (moved, ready) = due.judge(newest, &leaves(server_id), |leaf| {
            super::resolver::revokers_of(leaf).iter().any(|m| masters.contains(m))
        });
        self.due_changed |= due.waiting() != waiting;
        // By the rule that grants: the resolver marks both sides of a mutual removal, and
        // the authority keeps granting to the one it counts.
        let clean = state.join_lock.chain().last().is_none_or(|tip| {
            masters.iter().all(|m| {
                state.join_lock.grants_for(&tip.change, m).is_empty()
                    && super::resolver::revoked_by(m).iter().all(|d| {
                        state.join_lock.grants_for(&tip.change, &join_lock::grant_key(m, d)).is_empty() || !authorities.uncounted(m, d)
                    })
            })
        });
        if moved && clean {
            let now = Instant::now();
            self.removal_due.remove(server_id);
            self.due_changed = true;
            for master in masters {
                self.removal_moved.entry((server_id.to_string(), master)).or_insert(now);
            }
            return false;
        }
        (ready || moved) && Instant::now() >= due.not_before
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_server(
        &mut self,
        server_id: &str,
        state: &ServerState,
        keys: LockKeys,
        local: &str,
        ws_room_peers: &WsRoomPeers,
        ws_cmd_tx: &WsCmdTx,
        leaves: &dyn Fn(&str) -> Vec<String>,
    ) -> Option<CrdtPayload> {
        let removal_due = self.removal_due_now(server_id, state, leaves);
        if self.in_flight.contains_key(server_id) || self.quiet_until.get(server_id).is_some_and(|t| Instant::now() < *t) {
            return None;
        }
        let owner = lookup_owner(state)?;
        let is_owner = owner == local;
        // A re-entry's fold of a server no member checkpointed seats only us until the
        // settling: a lock of ours now would hide the members behind a door we cannot
        // grant them yet (F5 note 3.3).
        if is_owner && self.restoring.contains(server_id) && state.members.keys().all(|m| m == local) {
            return None;
        }
        let nonce = state.founding_nonce();
        let lock = &state.join_lock;
        let Some((view, seen)) = self.views.get(server_id).cloned() else {
            self.ask(ws_cmd_tx, server_id, &owner);
            return None;
        };
        if seen.elapsed() > VIEW_REFRESH {
            self.ask(ws_cmd_tx, server_id, &owner);
        }
        if !lock.has_lock() {
            // The first lock, or a new start past a chain whose keys never reached us.
            if is_owner {
                let n = view.last().map_or(1, |tip| tip.n + 1);
                let first = join_lock::mint_owner_base(server_id, n, keys.master, nonce.as_deref(), keys.device)?;
                hollow_log!("[HOLLOW-CRDT] Making join lock {n} of {server_id}, the first one we hold");
                self.put(ws_cmd_tx, server_id, &owner, vec![first.link.clone()], Offer::Lock(first));
            }
            return None;
        }

        // The relay forgot the chain, or holds an older one: any member puts ours back,
        // the owner as its own device's signature on our newest lock.
        let ours = lock.chain();
        if ours.last().is_some_and(|t| t.n > join_lock::FROZEN_FROM) {
            // A frozen chain is no lock: the owner starts over below the line (the fold
            // takes the later base as the chain's start).
            if is_owner {
                let first = join_lock::mint_owner_base(server_id, 1, keys.master, nonce.as_deref(), keys.device)?;
                hollow_log!("[HOLLOW-CRDT] Starting the join lock of {server_id} over: the chain we hold is frozen");
                self.put(ws_cmd_tx, server_id, &owner, vec![first.link.clone()], Offer::Lock(first));
            }
            return None;
        }
        let behind = match (view.last(), ours.last()) {
            (None, Some(_)) => true,
            (Some(tip), Some(our_tip)) => our_tip.n > tip.n,
            _ => false,
        };
        if behind {
            let our_tip = ours.last()?.clone();
            if is_owner && let Some(held) = lock.find(&our_tip) && open_change(server_id, state, held, keys).is_some() {
                hollow_log!("[HOLLOW-CRDT] Signing the join lock of {server_id} back onto the relay");
                let base = join_lock::owner_signed(server_id, &our_tip, keys.master, nonce.as_deref(), keys.device);
                self.put(ws_cmd_tx, server_id, &owner, vec![base.clone()], Offer::Compact(base));
            } else {
                hollow_log!("[HOLLOW-CRDT] Putting the join lock of {server_id} back on the relay");
                self.put(ws_cmd_tx, server_id, &owner, ours, Offer::Chain);
            }
            return None;
        }
        let tip = view.last()?.clone();
        let tip_held = lock.find(&tip).is_some();
        let tip_change = tip_held.then(|| open_change(server_id, state, &tip, keys)).flatten();

        if let Some(change) = tip_change.as_ref()
            && let Some(grants) = self.missing_grants(server_id, state, &tip, change)
        {
            return Some(CrdtPayload::JoinLock { link: lock.find(&tip)?.clone(), door: None, grants });
        }

        // A full chain takes no next lock: the owner shortens it before any move.
        if is_owner && tip_change.is_some() && view.len() >= join_lock::MAX_CHAIN {
            let base = join_lock::owner_signed(server_id, &tip, keys.master, nonce.as_deref(), keys.device);
            self.put(ws_cmd_tx, server_id, &owner, vec![base.clone()], Offer::Compact(base));
            return None;
        }

        let others_due = lock.rotation_due() || self.once_ready.contains(server_id);
        if (others_due || removal_due) && state.holds_moderation(local) {
            let since = *self.due_since.entry(server_id.to_string()).or_insert_with(Since::now);
            if since.elapsed() < self.stagger(server_id, state, local, ws_room_peers) {
                return None;
            }
            if seen.elapsed() > VIEW_FRESH {
                self.ask(ws_cmd_tx, server_id, &owner);
                return None;
            }
            if let Some(change) = tip_change.as_ref() {
                let next = join_lock::mint_successor(server_id, &tip, change, local, keys.device)?;
                hollow_log!("[HOLLOW-CRDT] Moving the join lock of {server_id} to {}", next.link.n);
                self.put(ws_cmd_tx, server_id, &owner, vec![next.link.clone()], Offer::Lock(next));
                if let Some(due) = self.removal_due.get_mut(server_id) {
                    due.asked = !others_due;
                }
                return None;
            }
        } else {
            self.due_since.remove(server_id);
        }

        if tip_change.is_none() && state.holds_moderation(local) {
            // A newest lock whose change key never reached us is a fork, or one we are
            // about to hear of. Past the grace the owner starts over past it, and an admin
            // or mod extends the newest lock it holds, which the relay takes only once the
            // device that made every later link stopped counting.
            let stuck = *self.stuck_since.entry(server_id.to_string()).or_insert_with(Since::now);
            if stuck.elapsed() >= RESET_GRACE && seen.elapsed() <= VIEW_FRESH {
                if is_owner {
                    let reset = join_lock::mint_owner_base(server_id, tip.n + 1, keys.master, nonce.as_deref(), keys.device)?;
                    hollow_log!("[HOLLOW-SECURITY] Resetting the join lock of {server_id}: its newest lock is not one we can move");
                    self.put(ws_cmd_tx, server_id, &owner, vec![reset.link.clone()], Offer::Lock(reset));
                } else if let Some(fork) = fork_point(server_id, state, &view, keys) {
                    hollow_log!("[HOLLOW-SECURITY] Extending the join lock of {server_id} at {}: its newest lock is not one we can move", fork.link.n);
                    self.put(ws_cmd_tx, server_id, &owner, vec![fork.link.clone()], Offer::Fork(fork));
                }
            } else if seen.elapsed() > VIEW_FRESH {
                self.ask(ws_cmd_tx, server_id, &owner);
            }
            return None;
        }
        self.stuck_since.remove(server_id);

        if is_owner && tip_change.is_some() {
            let base_unproved = view.first().is_some_and(|b| {
                join_lock::link_device(server_id, b).is_none_or(|(m, d)| self.authorities.uncounted(&m, &d))
            });
            let resign = base_unproved && self.resigned_at.get(server_id).is_none_or(|t| t.elapsed() >= RESIGN_GAP);
            if view.len() > 1 || resign {
                self.resigned_at.insert(server_id.to_string(), Instant::now());
                let base = join_lock::owner_signed(server_id, &tip, keys.master, nonce.as_deref(), keys.device);
                self.put(ws_cmd_tx, server_id, &owner, vec![base.clone()], Offer::Compact(base));
            }
        }
        None
    }

    /// Our place among the owners, admins and mods online in the server's room.
    fn stagger(&self, server_id: &str, state: &ServerState, local: &str, ws_room_peers: &WsRoomPeers) -> Duration {
        let online: Vec<String> = ws_room_peers
            .get(server_id)
            .map(|devices| devices.iter().map(|d| super::resolver::resolve(d)).collect())
            .unwrap_or_default();
        let rank = state
            .moderation_masters()
            .into_iter()
            .filter(|m| m == local || online.contains(m))
            .position(|m| m == local)
            .unwrap_or(0);
        STAGGER * rank as u32
    }

    /// Grants of the newest lock's change key for every counted device of every owner,
    /// admin and mod that has none, at most once a minute per server.
    fn missing_grants(&mut self, server_id: &str, state: &ServerState, tip: &LockLink, change: &[u8; 32]) -> Option<BTreeMap<String, String>> {
        if self.granted_at.get(server_id).is_some_and(|t| t.elapsed() < GRANT_GAP) {
            return None;
        }
        if !state.join_lock.change_kept(&tip.change) {
            return None;
        }
        let grants = lock_grants(server_id, state, &tip.change, change, &mut self.authorities);
        if grants.is_empty() {
            return None;
        }
        self.granted_at.insert(server_id.to_string(), Instant::now());
        hollow_log!("[HOLLOW-CRDT] Granting the join lock's change key of {server_id} to {} more", grants.len());
        Some(grants)
    }
}

/// The devices of `master` our resolver places, for an identity whose roster we do not
/// hold: the master's own id only when its roster counts it a device (G1), never a
/// removed device, at most `GRANT_DEVICES`.
fn grant_devices(master: &str) -> Vec<String> {
    let mut devices: Vec<String> = super::resolver::devices_for(master)
        .into_iter()
        .chain(super::resolver::is_device_of(master, master).then(|| master.to_string()))
        .filter(|d| !super::resolver::is_revoked(d))
        .collect();
    devices.sort();
    devices.truncate(join_lock::GRANT_DEVICES);
    devices
}

/// Grants of one change key the fold takes in one op (`join_lock_allowed`).
const GRANTS_PER_OP: usize = 64;

/// Grants of `change` for every owner, admin and mod not yet granted: one per counted
/// device, or one per master while the fold refuses device keys. The owner comes first.
/// Only keys the fold files and keeps (`keys_to_offer`: the pool our authorship puts
/// them in, the fold's own order) are offered: a key it would drop at once would be
/// offered again every `GRANT_GAP`.
fn lock_grants(server_id: &str, state: &ServerState, change: &str, secret: &[u8; 32], authorities: &mut Authorities) -> BTreeMap<String, String> {
    let owner = lookup_owner(state);
    let by_owner = owner.is_some() && state.signer_master() == owner;
    let mut masters = state.moderation_masters();
    masters.sort_by_key(|m| Some(m) != owner.as_ref());
    let mut wanted: Vec<(String, String, String)> = Vec::new();
    for master in masters {
        for device in authorities.grant_devices(&master) {
            wanted.push((join_lock::grant_key(&master, &device), master.clone(), device));
        }
    }
    let keys: Vec<&str> = wanted.iter().map(|(k, ..)| k.as_str()).collect();
    let offer = state.join_lock.keys_to_offer(change, owner.as_deref().unwrap_or_default(), by_owner, &keys);
    let mut grants = BTreeMap::new();
    for (key, master, device) in wanted.iter().filter(|(k, ..)| offer.contains(k.as_str())) {
        if grants.len() >= GRANTS_PER_OP {
            break;
        }
        if let Some((_, grant)) = join_lock::seal_grant(server_id, change, master, device, secret) {
            grants.insert(key.clone(), grant);
        }
    }
    grants
}

/// Our signature on a ring control (`ring_auth`) for the relay this node dials, when
/// we hold the change key of the newest lock our state has. The relay checks it against
/// the newest lock it holds; the two differ only while a move is on its way.
pub(crate) fn sign_ring_control(
    server_id: &str,
    state: &ServerState,
    master: &NativeKeypair,
    retention_secs: i64,
    clear: bool,
    channels: &[String],
) -> Option<super::ring_auth::RingAuth> {
    let Some(domain) = super::ws_client::relay_domain() else {
        // Outside the event loop's scope the control would leave unsigned, so rings stop
        // being made with no other sign.
        hollow_log!("[HOLLOW-CRDT] Ring control of {server_id} unsigned: no relay domain in this task");
        return None;
    };
    let device = loop_device().unwrap_or_else(|| master.clone());
    let tip = state.join_lock.chain().last()?.clone();
    let change = open_change(server_id, state, &tip, LockKeys { master, device: &device })?;
    super::ring_auth::sign(&domain, server_id, &lookup_owner(state)?, retention_secs, clear, channels, &tip, &change)
}

/// The change key of `link` from a grant sealed to our device, or a 0.13 grant sealed
/// to our master.
fn open_change(server_id: &str, state: &ServerState, link: &LockLink, keys: LockKeys) -> Option<zeroize::Zeroizing<[u8; 32]>> {
    let master = keys.master.peer_id();
    let ours = join_lock::grant_key(&master, &keys.device.peer_id());
    state.join_lock.grants_for(&link.change, &ours).iter().find_map(|g| join_lock::open_grant(server_id, &link.change, &ours, keys.device, g))
}

/// The next lock after the newest link of the relay's chain, short of its tip, whose
/// change key we hold.
fn fork_point(server_id: &str, state: &ServerState, view: &[LockLink], keys: LockKeys) -> Option<NewLock> {
    let master = keys.master.peer_id();
    view.iter().rev().skip(1).find_map(|link| {
        let held = state.join_lock.find(link)?;
        let change = open_change(server_id, state, held, keys)?;
        join_lock::mint_successor(server_id, link, &change, &master, keys.device)
    })
}

/// Per identity that lost a device, up to when a door may still be with it, in ms:
/// `i64::MAX` for a removal, which carries no time, else when its recovery was signed.
fn lost_identities(store: &crate::storage::MessageStore) -> HashMap<String, i64> {
    let mut lost: HashMap<String, i64> = store.revoked_marks().unwrap_or_default().into_iter().map(|(_, master)| (master, i64::MAX)).collect();
    for master in store.rostered_masters().unwrap_or_default() {
        if !lost.contains_key(&master)
            && let Some(at) = store.load_roster(&master).ok().flatten().and_then(|r| r.base_at())
        {
            lost.insert(master, at);
        }
    }
    lost
}

/// Whether a device `master` lost until `lost_ms` may hold a door set at `door_ms`: the
/// identity is a member, and a recovery from before it joined dropped no device that
/// ever was in the server.
fn may_hold_door(state: &ServerState, master: &str, door_ms: u64, lost_ms: i64) -> bool {
    if !state.members.contains_key(master) {
        return false;
    }
    let joined = state.member_record.get(master).and_then(|spans| spans.last()).map_or(0, |s| s.from_ms);
    lost_ms == i64::MAX || u64::try_from(lost_ms).is_ok_and(|at| door_ms < at && joined < at)
}

/// Whether the MLS group `key` is one of `state`'s server that `local` belongs in. The copy
/// of a channel's group we lost sight of never changes again: a leaf it lists would hold
/// back a lock move for ever, and no door of ours travels in it.
fn group_of_ours(state: &ServerState, local: &str, key: &str) -> bool {
    let (server_id, channel) = crate::crypto::split_group_key(key);
    server_id == state.server_id && channel.is_none_or(|c| state.channel_uses_subgroup(&c) && state.can_see_channel(local, &c))
}

fn live_groups(mls: &crate::crypto::MlsManager, state: &ServerState, local: &str) -> Vec<String> {
    mls.group_ids().into_iter().filter(|g| mls.is_active(g) && group_of_ours(state, local, g)).collect()
}

/// Whether we hold a server's MLS group and none of its groups seats a device we refuse:
/// while one does, a door we set could still be read by it.
pub(crate) fn groups_settled(mls: Option<&crate::crypto::MlsManager>, state: Option<&ServerState>, local: &str) -> bool {
    let (Some(mls), Some(state)) = (mls, state) else { return false };
    mls.is_active(&state.server_id)
        && live_groups(mls, state, local).iter().all(|g| !mls.other_bound_leaves(g).iter().any(super::mls_authority::refused))
}

/// Every leaf of a server's MLS groups we belong in (its own and each channel subgroup) as
/// we hold them: where a removed device's leaf still reads what the server's group sends.
pub(crate) fn server_leaves(mls: Option<&crate::crypto::MlsManager>, state: Option<&ServerState>, local: &str) -> Vec<String> {
    let (Some(mls), Some(state)) = (mls, state) else { return Vec::new() };
    live_groups(mls, state, local).iter().flat_map(|g| mls.group_members(g)).collect()
}

/// Each door a join lock op carried into a server's MLS group, with the group's leaves
/// at the epoch it was sealed under: what the harness checks a removed device against.
#[cfg(test)]
type DoorSend = (String, String, Vec<String>);

#[cfg(test)]
static DOOR_SENDS: std::sync::LazyLock<std::sync::Mutex<Vec<DoorSend>>> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn note_door_send(server_id: &str, payload: &CrdtPayload, leaves: Vec<String>) {
    if let CrdtPayload::JoinLock { link, door: Some(_), .. } = payload {
        DOOR_SENDS.lock().unwrap_or_else(|p| p.into_inner()).push((server_id.to_string(), link.door.clone(), leaves));
    }
}

/// The leaves of every MLS send of `door` in `server_id`.
#[cfg(test)]
pub(crate) fn door_sends(server_id: &str, door: &str) -> Vec<Vec<String>> {
    DOOR_SENDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(s, d, _)| s == server_id && d == door)
        .map(|(_, _, leaves)| leaves.clone())
        .collect()
}

/// The op for the owner's re-signing of the newest lock the relay took. It carries the
/// door: a member whose fold cannot reach the tip through the links before it (a base a
/// since-removed device made) holds the newest door from this op alone.
pub(crate) fn compact_op(state: &ServerState, base: LockLink) -> CrdtPayload {
    CrdtPayload::JoinLock { door: state.join_lock.door_of(&base), link: base, grants: BTreeMap::new() }
}

/// The op for a lock the relay took: its door for every member, its change key for
/// every counted device of every owner, admin and mod.
fn lock_op(server_id: &str, new: &NewLock, state: &ServerState, authorities: &mut Authorities) -> CrdtPayload {
    CrdtPayload::JoinLock {
        link: new.link.clone(),
        door: Some(JoinSecret(hex::encode(new.door.as_slice()))),
        grants: lock_grants(server_id, state, &new.link.change, &new.change, authorities),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::resolver;

    fn id(tag: u8) -> String {
        NativeKeypair::from_secret_bytes(&[tag; 32]).peer_id()
    }

    fn kp(tag: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[tag; 32])
    }

    /// An owner device's move of its server's lock in flight, and the relay's chain
    /// answering it: the owner's base, then a newer link `dev` of `by` made first.
    fn our_move_meets(by: &NativeKeypair, dev: &NativeKeypair) -> (LockKeeper, ServerState, Vec<LockLink>) {
        let (owner, owner_dev) = (kp(70), kp(71));
        let nonce = "00112233445566778899aabbccddeeff";
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), nonce);
        let state = ServerState::new(server.clone(), "S".into(), owner.peer_id());
        let base = join_lock::mint_owner_base(&server, 1, &owner, Some(nonce), &owner_dev).unwrap();
        let newer = join_lock::mint_successor(&server, &base.link, &base.change, &by.peer_id(), dev).unwrap();
        let ours = join_lock::mint_successor(&server, &base.link, &base.change, &owner.peer_id(), &owner_dev).unwrap();
        let mut keeper = LockKeeper::default();
        keeper.in_flight.insert(server, InFlight { offer: Offer::Lock(ours), at: Instant::now() });
        (keeper, state, vec![base.link, newer.link])
    }

    /// The relay refuses our offer over `chain`, with `removed` revoked by `by` meanwhile.
    fn refused(keeper: &mut LockKeeper, state: &ServerState, chain: Vec<LockLink>, by: &NativeKeypair, removed: Option<&NativeKeypair>) {
        let removed: Vec<String> = removed.map(|d| d.peer_id()).into_iter().collect();
        resolver::mark_revoked_by(&by.peer_id(), &removed);
        let op = keeper.on_chain(&state.server_id, chain, Some(false), state);
        resolver::unmark_revoked_by(&by.peer_id(), &removed);
        for d in &removed {
            resolver::forget_for_test(d);
        }
        assert!(op.is_none());
    }

    /// Whether the keeper acts on the relay's newest lock at the next tick (grace
    /// spent, no quiet) rather than waiting first.
    fn acts_at_once(keeper: &LockKeeper, server: &str) -> bool {
        let grace_spent = keeper.stuck_since.get(server).is_some_and(|t| t.elapsed() >= RESET_GRACE);
        let quiet = keeper.quiet_until.get(server).is_some_and(|t| Instant::now() < *t);
        grace_spent && !quiet
    }

    #[test]
    fn a_refused_move_before_a_removal_overrides_only_a_removed_device() {
        let _l = resolver::test_lock();
        let (moderator, mod_dev) = (kp(72), kp(73));

        // An honest mod moved first and its grant is on its way: we wait for it.
        let (mut keeper, state, chain) = our_move_meets(&moderator, &mod_dev);
        let server = state.server_id.clone();
        keeper.pre_removal.insert(server.clone());
        refused(&mut keeper, &state, chain, &moderator, None);
        assert!(!acts_at_once(&keeper, &server), "an honest mod's newer lock is no reason to reset over it");
        assert!(keeper.pre_removal.is_empty());

        // The newest lock is a removed device's: the next tick acts on it.
        let (mut keeper, state, chain) = our_move_meets(&moderator, &mod_dev);
        keeper.pre_removal.insert(server.clone());
        refused(&mut keeper, &state, chain, &moderator, Some(&mod_dev));
        assert!(acts_at_once(&keeper, &server), "a removed device's newest lock gives way at once");

        // Revoked by another identity's roster only: the link's own identity still counts it.
        let (mut keeper, state, chain) = our_move_meets(&moderator, &mod_dev);
        keeper.pre_removal.insert(server.clone());
        refused(&mut keeper, &state, chain, &kp(78), Some(&mod_dev));
        assert!(!acts_at_once(&keeper, &server), "only the link's own identity removes its device");

        // The same refusal of an offer made for no removal waits.
        let (mut keeper, state, chain) = our_move_meets(&moderator, &mod_dev);
        refused(&mut keeper, &state, chain, &moderator, Some(&mod_dev));
        assert!(!acts_at_once(&keeper, &server));
    }

    #[test]
    fn a_timed_out_move_before_a_removal_marks_no_later_refusal() {
        let _l = resolver::test_lock();
        let (moderator, mod_dev) = (kp(74), kp(75));
        let (mut keeper, state, chain) = our_move_meets(&moderator, &mod_dev);
        let server = state.server_id.clone();
        keeper.pre_removal.insert(server.clone());
        let stale = Instant::now().checked_sub(PUT_TIMEOUT + Duration::from_secs(1)).unwrap();
        keeper.in_flight.get_mut(&server).unwrap().at = stale;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (master, device) = (kp(76), kp(77));
        let keys = LockKeys { master: &master, device: &device };
        assert!(keeper.tick(&ServerStates::new(), keys, &WsRoomPeers::new(), &tx, &|_| Vec::new()).is_empty());
        assert!(keeper.in_flight.is_empty());

        // A later offer of ours, refused over the removed device's lock, waits its turn.
        keeper.in_flight.insert(server.clone(), InFlight { offer: Offer::Chain, at: Instant::now() });
        refused(&mut keeper, &state, chain, &moderator, Some(&mod_dev));
        assert!(!acts_at_once(&keeper, &server), "a stale mark retags nothing");
    }

    #[test]
    fn a_removal_settles_only_on_a_door_newer_than_its_leaf() {
        let now = Instant::now();
        let mut due = RemovalDue::new(now);
        due.note("d1");
        let none = |_: &str| false;
        assert_eq!(due.judge(5, &["d1".into()], none), (false, false), "no move while a group lists the leaf");
        assert_eq!(due.judge(6, &["d1".into()], none), (false, false), "and a move made meanwhile settles nothing");
        assert_eq!(due.judge(6, &[], none), (false, true), "the leaf is out: a move is due");
        assert_eq!(due.judge(7, &[], none), (true, false), "a door after that settles it");

        // Per device: a device noted later is not settled by a move before its leaf left.
        due.note("d2");
        assert_eq!(due.judge(7, &["d2".into()], none), (false, false));
        assert_eq!(due.judge(8, &["d2".into()], none), (false, false), "d1's move is no move for d2");
        assert_eq!(due.judge(8, &[], none), (false, true));
        assert_eq!(due.judge(9, &[], none), (true, false));

        // Noted again after it settled (a second removal by another identity): wait anew.
        due.note("d1");
        assert_eq!(due.judge(9, &["d1".into()], none), (false, false));
    }

    #[test]
    fn devices_past_the_cap_still_hold_the_due_open() {
        let mut due = RemovalDue::new(Instant::now());
        for i in 0..DUE_DEVICES_MAX {
            due.note(&format!("d{i}"));
        }
        due.note("late");
        assert_eq!(due.devices.len(), DUE_DEVICES_MAX);
        let removed = |leaf: &str| leaf == "late";
        assert_eq!(due.judge(3, &["late".into()], removed), (false, true), "the named leaves are out");
        assert_eq!(due.judge(4, &["late".into()], removed), (false, false), "an unnamed removed leaf still listed is not settled");
        assert_eq!(due.judge(4, &[], removed), (false, true));
        assert_eq!(due.judge(5, &[], removed), (true, false));
        due.note("later");
        assert_eq!(due.judge(5, &[], removed), (false, true), "another one past the cap waits for a newer door");
    }

    /// A server the owner `kp(85)` holds lock 1 of, its change key granted to the owner's
    /// device `kp(86)`, with the member `kp(87)`.
    fn locked_server() -> (ServerState, NewLock) {
        let (owner, owner_dev, member) = (kp(85), kp(86), id(87));
        let pk = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, owner.public_key_protobuf());
        let (mut state, _) = ServerState::found("S".into(), owner.peer_id(), owner.clone(), pk);
        state.members.insert(member.clone(), crate::crdt::server_state::MemberInfo { peer_id: member, display_name: "m".into() });
        resolver::update(&owner_dev.peer_id(), &owner.peer_id());
        let first = join_lock::mint_owner_base(&state.server_id, 1, &owner, state.founding_nonce().as_deref(), &owner_dev).unwrap();
        take_lock(&mut state, &first);
        (state, first)
    }

    fn fold(state: &mut ServerState, payload: CrdtPayload) {
        let op = state.create_op(payload);
        let _ = state.apply_op(&op);
    }

    /// The owner's op for a lock the relay took folds in.
    fn take_lock(state: &mut ServerState, new: &NewLock) {
        let payload = lock_op(&state.server_id, new, state, &mut Authorities::default());
        fold(state, payload);
        assert_eq!(state.join_lock.newest_door_id().map(|(n, _)| n), Some(new.link.n), "setup: the lock folds in");
    }

    /// The owner's app on one server, over a store of its own, and a relay that takes
    /// every offer.
    struct Rig {
        db: String,
        pass: String,
        keeper: LockKeeper,
        states: ServerStates,
        server: String,
        first: NewLock,
        chain: Vec<LockLink>,
        tx: tokio::sync::mpsc::UnboundedSender<WsCommand>,
        rx: tokio::sync::mpsc::UnboundedReceiver<WsCommand>,
        _tmp: crate::test_tmp::TestDir,
    }

    impl Rig {
        fn new() -> Self {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let (db, pass) = (tmp.path().join("keeper.db").to_str().unwrap().to_string(), "ab".repeat(32));
            drop(crate::storage::MessageStore::open(&db, &pass).unwrap());
            let (state, first) = locked_server();
            let server = state.server_id.clone();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let chain = vec![first.link.clone()];
            let states = ServerStates::from([(server.clone(), state)]);
            Rig { db, pass, keeper: LockKeeper::default(), states, server, first, chain, tx, rx, _tmp: tmp }
        }

        fn store(&self) -> crate::storage::MessageStore {
            crate::storage::MessageStore::open(&self.db, &self.pass).unwrap()
        }

        fn row(&self) -> Option<String> {
            self.store().load_setting(DUE_SETTING).unwrap()
        }

        fn state(&mut self) -> &mut ServerState {
            self.states.get_mut(&self.server).unwrap()
        }

        /// The app starts, its groups listing `leaves`, and reads the relay's chain.
        fn start(&mut self, leaves: &[String]) {
            self.keeper = LockKeeper::default();
            self.keeper.read_rosters(&self.db, &self.pass);
            self.keeper.resume_due(&self.states, &id(85), &|_| leaves.to_vec());
            self.keeper.views.insert(self.server.clone(), (self.chain.clone(), Instant::now()));
        }

        fn note(&mut self, master: &str, device: &str) {
            self.keeper.note_removals(&self.states, &[(Some(master.to_string()), device.to_string())]);
        }

        fn due_now(&mut self, leaves: &[String]) -> bool {
            let state = &self.states[&self.server];
            self.keeper.removal_due_now(&self.server, state, &|_| leaves.to_vec())
        }

        /// One tick with `leaves` listed; the links it offered the relay.
        fn tick(&mut self, leaves: &[String]) -> Vec<LockLink> {
            let (master, device) = (kp(85), kp(86));
            let keys = LockKeys { master: &master, device: &device };
            while self.rx.try_recv().is_ok() {}
            let ops = self.keeper.tick(&self.states, keys, &WsRoomPeers::new(), &self.tx, &|_| leaves.to_vec());
            for (_, payload) in ops {
                fold(self.state(), payload);
            }
            std::iter::from_fn(|| self.rx.try_recv().ok())
                .filter_map(|c| match c {
                    WsCommand::LockPut { links, .. } => Some(links),
                    _ => None,
                })
                .flatten()
                .collect()
        }

        /// The relay takes `links`, and what the keeper writes for them folds in.
        fn relay_takes(&mut self, links: Vec<LockLink>) {
            if links[0].is_base() {
                self.chain = links;
            } else {
                self.chain.extend(links);
            }
            let payload = self.keeper.on_chain(&self.server, self.chain.clone(), Some(true), &self.states[&self.server]);
            fold(self.state(), payload.expect("setup: the relay took what was offered"));
        }

        fn end(self) {
            resolver::forget_for_test(&id(86));
        }
    }

    #[test]
    fn a_due_lock_move_survives_a_restart() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        let (member, gone) = (id(87), id(88));

        // The app hears of the removal and stops while the leaf is still in the group.
        rig.start(&[]);
        rig.note(&member, &gone);
        rig.tick(std::slice::from_ref(&gone));

        // Started again with the leaf out, it offers the next lock at its first tick.
        rig.start(&[]);
        let offered: Vec<u64> = rig.tick(&[]).iter().map(|l| l.n).collect();

        // It stops before the relay answers and another one moves the lock meanwhile: the
        // door its leaf left at is kept too, so nothing is due and the row goes.
        let next = join_lock::mint_successor(&rig.server, &rig.first.link, &rig.first.change, &id(85), &kp(86)).unwrap();
        take_lock(rig.state(), &next);
        rig.chain.push(next.link.clone());
        rig.start(&[]);
        let held = rig.keeper.removal_due.contains_key(&rig.server);
        let again = rig.due_now(&[]);
        let row_before = rig.row();
        rig.tick(&[]);
        let row_after = rig.row();
        rig.end();

        assert_eq!(offered, vec![2], "the restarted app moves the lock");
        assert!(held && row_before.is_some(), "the due is kept until it settles");
        assert!(!again, "a door newer than the leaf settles it across the restart");
        assert_eq!(row_after, None, "a settled due leaves no row");
    }

    #[test]
    fn a_start_notes_a_removed_device_only_where_its_leaf_is_still_listed() {
        let _l = resolver::test_lock();
        let (seated, _) = locked_server();
        let (settled, _) = locked_server();
        let (a, b) = (seated.server_id.clone(), settled.server_id.clone());
        let states = ServerStates::from([(a.clone(), seated), (b.clone(), settled)]);
        // `kp(89)`'s identity is no member, and nobody removed `kp(91)`.
        let (gone, foreign, kept) = (id(88), id(90), id(91));
        resolver::mark_revoked_by(&id(87), std::slice::from_ref(&gone));
        resolver::mark_revoked_by(&id(89), std::slice::from_ref(&foreign));
        let leaves = |s: &str| if s == a { vec![id(88), id(90), id(91)] } else { Vec::new() };
        let mut keeper = LockKeeper::default();
        keeper.resume_due(&states, &id(85), &leaves);
        let waits = keeper.removal_due_now(&a, &states[&a], &leaves);
        let due = keeper.removal_due_now(&a, &states[&a], &|_| Vec::new());
        resolver::unmark_revoked_by(&id(87), std::slice::from_ref(&gone));
        resolver::unmark_revoked_by(&id(89), std::slice::from_ref(&foreign));
        for d in [&id(86), &gone, &foreign, &kept] {
            resolver::forget_for_test(d);
        }
        assert_eq!(keeper.removal_due[&a].devices.keys().collect::<Vec<_>>(), vec![&gone]);
        assert!(!keeper.removal_due.contains_key(&b), "a server whose groups are rid of it owes nothing");
        assert!(!waits && due, "the move waits for the leaf to go");
    }

    /// A recovery leaves no mark on the devices it drops: they are stored with its roster
    /// until the move they owe is.
    #[test]
    fn a_start_notes_the_devices_a_recovery_dropped() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        rig.store().add_roster_dropped(&id(87), &[id(88)]).unwrap();
        rig.start(&[]);
        let noted = rig.keeper.removal_due.contains_key(&rig.server);
        rig.tick(&[id(88)]);
        let (row, left) = (rig.row(), rig.store().roster_dropped(None));
        rig.end();
        assert!(noted && row.is_some_and(|r| r.contains(&id(88))), "the due move is kept");
        assert!(left.is_empty(), "and only then the stored drop goes: {left:?}");
    }

    #[test]
    fn a_row_that_did_not_read_at_the_start_is_never_written_over() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        rig.start(&[]);
        rig.note(&id(87), &id(88));
        rig.tick(&[id(88)]);

        let (db, missing) = (rig.db.clone(), rig._tmp.path().to_str().unwrap().to_string());
        // A directory opens as no database.
        rig.db = missing;
        rig.start(&[]);
        let read = rig.keeper.due_saved.is_some();
        rig.db = db;
        rig.keeper.read_rosters(&rig.db, &rig.pass);
        rig.note(&id(87), &id(90));
        // A removal is written as it is heard, before any tick reads the row.
        rig.keeper.save_due(&rig.states);
        rig.tick(&[id(88), id(90)]);
        let row = rig.row().unwrap_or_default();

        // One entry that does not read costs no other.
        let mut entries: BTreeMap<String, serde_json::Value> = serde_json::from_str(&row).unwrap_or_default();
        entries.insert("ff".repeat(20), serde_json::json!({ "devices": 7 }));
        rig.store().save_setting(DUE_SETTING, &serde_json::to_string(&entries).unwrap()).unwrap();
        rig.start(&[]);
        let kept = rig.keeper.removal_due.get(&rig.server).map(|due| due.devices.len());
        rig.end();
        assert!(!read, "setup: the start could not read the store");
        assert!(row.contains(&id(88)) && row.contains(&id(90)), "both removals are due: {row}");
        assert_eq!(kept, Some(2));
    }

    #[test]
    fn a_server_we_left_keeps_no_due_move() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        rig.start(&[]);
        rig.note(&id(87), &id(88));
        rig.tick(&[id(88)]);
        let before = rig.row();
        let state = rig.states.remove(&rig.server);
        rig.tick(&[]);
        let after = rig.row();
        drop(state);
        rig.end();
        assert!(before.is_some(), "setup");
        assert_eq!(after, None);
    }

    /// A moderator `kp(90)` of the rig's server whose two devices removed each other:
    /// (the device the authority still counts, the other), marked as the fold marks both.
    fn mutual_removal(rig: &mut Rig) -> (String, String) {
        use crate::identity::roster;
        let master = kp(90);
        let (a, b) = (kp(91), kp(92));
        let (first, second) = if a.peer_id() < b.peer_id() { (&a, &b) } else { (&b, &a) };
        let m = master.peer_id();
        let mut r = roster::Roster::legacy_for_test(&master, &[first, second]);
        r.add_removal(roster::sign_removal(second, &m, roster::LEGACY_BASE, &first.peer_id(), &[]));
        r.add_removal(roster::sign_removal(first, &m, roster::LEGACY_BASE, &second.peer_id(), &[]));
        rig.store().save_device_list(&m, &serde_json::to_string(&r).unwrap(), 0, &[], 0).unwrap();
        resolver::mark_revoked_by(&m, &[first.peer_id(), second.peer_id()]);
        let state = rig.state();
        state.members.insert(m.clone(), crate::crdt::server_state::MemberInfo { peer_id: m.clone(), display_name: "mod".into() });
        let at = crate::crdt::hlc::HlcTimestamp { physical_ms: 1, counter: 1, actor: id(85) };
        state.roles.insert(m.clone(), crate::crdt::admin_lww::AdminLwwReg::new(crate::crdt::operations::MemberRole::Moderator, at, 3));
        (first.peer_id(), second.peer_id())
    }

    fn end_mutual_removal(devices: &[String]) {
        resolver::unmark_revoked_by(&id(90), devices);
        for d in devices {
            resolver::forget_for_test(d);
        }
    }

    /// After a mutual removal the authority still counts one device and every lock grants
    /// it the change key, though the resolver marks both: one move settles the removal.
    #[test]
    fn a_mutual_removal_moves_the_lock_once() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        let (kept, gone) = mutual_removal(&mut rig);
        rig.start(&[]);
        rig.note(&id(90), &kept);
        rig.note(&id(90), &gone);
        let mut moves = Vec::new();
        for _ in 0..8 {
            let offered = rig.tick(&[]);
            if offered.is_empty() {
                continue;
            }
            moves.extend(offered.iter().filter(|l| !l.is_base()).map(|l| l.n));
            rig.relay_takes(offered);
        }
        let tip = rig.chain.last().unwrap().clone();
        let state = &rig.states[&rig.server];
        let granted = |d: &str| !state.join_lock.grants_for(&tip.change, &join_lock::grant_key(&id(90), d)).is_empty();
        let (to_kept, to_gone) = (granted(&kept), granted(&gone));
        let (open, row) = (rig.keeper.removal_due.contains_key(&rig.server), rig.row());
        end_mutual_removal(&[kept, gone]);
        rig.end();
        assert!(to_kept && !to_gone, "setup: the newest lock grants the counted device alone");
        assert_eq!(moves, vec![2], "one move for the removal");
        assert!(!open && row.is_none(), "and nothing stays due");
    }

    /// Whatever keeps an entry open, here a grant someone filed for the removed device in
    /// every new lock: past two moves it waits out the gap, and the owner's compaction and
    /// a move that is due for another reason still go.
    #[test]
    fn a_due_nothing_settles_never_takes_every_turn_of_the_lock() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        let (kept, gone) = mutual_removal(&mut rig);
        rig.start(&[]);
        rig.note(&id(90), &gone);
        let (mut moves, mut compactions) = (Vec::new(), 0);
        let mut run = |rig: &mut Rig, ticks: usize| {
            for _ in 0..ticks {
                let offered = rig.tick(&[]);
                if offered.is_empty() {
                    continue;
                }
                let link = offered.last().unwrap().clone();
                rig.relay_takes(offered);
                if link.is_base() {
                    compactions += 1;
                    continue;
                }
                moves.push(link.n);
                let key = join_lock::grant_key(&id(90), &gone);
                let (_, grant) = join_lock::seal_grant(&rig.server, &link.change, &id(90), &gone, &[7; 32]).unwrap();
                fold(rig.state(), CrdtPayload::JoinLock { link, door: None, grants: BTreeMap::from([(key, grant)]) });
            }
        };
        run(&mut rig, 12);
        let open = rig.keeper.removal_due.contains_key(&rig.server);
        // An invite reset makes the lock due, as a kick does, while the entry waits.
        for key in ["11", "22"] {
            fold(rig.state(), CrdtPayload::JoinKeySet { secret: JoinSecret(key.repeat(32)) });
        }
        let reset_due = rig.states[&rig.server].join_lock.rotation_due();
        run(&mut rig, 4);
        end_mutual_removal(&[kept, gone.clone()]);
        rig.end();
        assert!(open, "setup: the entry never settles");
        assert!(reset_due, "setup: the reset makes the lock due");
        assert_eq!(moves, vec![2, 3, 4], "two moves for the entry, then the reset's own");
        assert!(compactions >= 2, "the owner shortened the chain in between ({compactions})");
    }

    #[test]
    fn the_owner_shortens_a_full_chain_before_it_moves_the_lock() {
        let _l = resolver::test_lock();
        let mut rig = Rig::new();
        let mut last = copy(&rig.first);
        while rig.chain.len() < join_lock::MAX_CHAIN {
            last = join_lock::mint_successor(&rig.server, &last.link, &last.change, &id(85), &kp(86)).unwrap();
            rig.chain.push(last.link.clone());
        }
        take_lock(rig.state(), &last);
        rig.start(&[]);
        rig.note(&id(87), &id(88));
        let shorter = rig.tick(&[]);
        rig.relay_takes(shorter.clone());
        let next = rig.tick(&[]);
        rig.end();
        assert!(shorter.len() == 1 && shorter[0].is_base() && shorter[0].n == last.link.n, "the newest lock re-signed alone");
        assert_eq!(next.iter().map(|l| (l.n, l.is_base())).collect::<Vec<_>>(), vec![(last.link.n + 1, false)], "then the move");
    }

    /// Sets how old a door must be for its one move, for one test.
    struct OnceFrom;

    impl OnceFrom {
        fn set(ms: u64) -> Self {
            ONCE_FROM_FOR_TEST.store(ms, std::sync::atomic::Ordering::Relaxed);
            OnceFrom
        }
    }

    impl Drop for OnceFrom {
        fn drop(&mut self) {
            ONCE_FROM_FOR_TEST.store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl Rig {
        /// Look with the wait over: whether the server's one move is due.
        fn once_due(&mut self, steady: bool) -> bool {
            self.keeper.look_once(&self.states, &id(85), &|_| steady);
            if let Some(Some((at, _))) = self.keeper.once.get_mut(&self.server) {
                *at = Instant::now();
                self.keeper.look_once(&self.states, &id(85), &|_| steady);
            }
            self.keeper.once_ready.contains(&self.server)
        }

        fn once_marked(&self) -> bool {
            self.store().load_setting(&format!("{ONCE_PREFIX}{}", self.server)).unwrap().is_some()
        }
    }

    /// Every door here reads as older than the constant for good, as one set by a clock
    /// far behind does: the mark alone ends it, over a restart too.
    #[test]
    fn a_server_that_lost_a_device_before_moves_its_lock_once() {
        let _l = resolver::test_lock();
        let _from = OnceFrom::set(u64::MAX);
        let mut rig = Rig::new();
        rig.store().record_revoked_devices(&id(87), &[id(88)]).unwrap();
        rig.start(&[]);
        let unsteady = rig.once_due(false) || !rig.tick(&[]).is_empty();
        let steady = rig.once_due(true);
        let offered = rig.tick(&[]);
        let numbers: Vec<u64> = offered.iter().map(|l| l.n).collect();
        rig.relay_takes(offered);
        let marked = rig.once_marked();
        let mut later = rig.once_due(true);
        rig.start(&[]);
        later |= rig.once_due(true);
        let old_still = rig.states[&rig.server].join_lock.door_ms().is_some_and(|at| at < once_from_ms());
        rig.end();
        assert!(!unsteady, "nothing before this app is caught up and on screen");
        assert!(steady);
        assert_eq!(numbers, vec![2]);
        assert!(marked && old_still && !later, "the mark ends it though the new door reads as old too");
    }

    /// A leaf in the frozen copy of a channel's group we lost sight of blocks nothing.
    #[test]
    fn only_the_groups_we_belong_in_say_who_still_reads() {
        let _l = resolver::test_lock();
        let (mut state, _) = locked_server();
        let (server, channel) = (state.server_id.clone(), state.channels.keys().next().unwrap().clone());
        let group = crate::crypto::subgroup_id(&server, &channel);
        let ours = |state: &ServerState, who: u8, key: &str| group_of_ours(state, &id(who), key);
        let open = ours(&state, 85, &group);
        state.channels.get_mut(&channel).unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        let (seen, unseen, main, other) =
            (ours(&state, 85, &group), ours(&state, 87, &group), ours(&state, 87, &server), ours(&state, 85, "another"));
        resolver::forget_for_test(&id(86));
        assert!(!open, "an open channel has no group of its own any more");
        assert!(seen && main);
        assert!(!unseen && !other);
    }

    #[test]
    fn a_healthy_server_never_moves_its_lock_once_more() {
        let _l = resolver::test_lock();
        // Nobody in it lost a device: the one who did is no member.
        let mut rig = Rig::new();
        rig.store().record_revoked_devices(&id(89), &[id(88)]).unwrap();
        let _from = OnceFrom::set(u64::MAX);
        rig.start(&[]);
        let opened = rig.keeper.once.contains_key(&rig.server);
        let unhurt = rig.once_due(true);
        rig.end();

        // A door set since moved past whatever was lost before.
        let mut rig = Rig::new();
        rig.store().record_revoked_devices(&id(87), &[id(88)]).unwrap();
        let _from = OnceFrom::set(rig.states[&rig.server].join_lock.door_ms().unwrap());
        rig.start(&[]);
        let recent = rig.once_due(true);
        rig.end();
        assert!(opened, "setup: its door is old enough to be looked at");
        assert!(!unhurt && !recent);
    }

    /// Two staff apps wait for the same server: the first move is both's, even one whose
    /// author's clock runs behind.
    #[test]
    fn two_staff_apps_make_the_one_move_together() {
        let _l = resolver::test_lock();
        let _from = OnceFrom::set(u64::MAX);
        let mut rig = Rig::new();
        rig.store().record_revoked_devices(&id(87), &[id(88)]).unwrap();
        rig.start(&[]);
        rig.keeper.look_once(&rig.states, &id(85), &|_| true);
        let waiting = matches!(rig.keeper.once.get(&rig.server), Some(Some(_)));
        // The other app's move folds in.
        let next = join_lock::mint_successor(&rig.server, &rig.first.link, &rig.first.change, &id(85), &kp(86)).unwrap();
        take_lock(rig.state(), &next);
        rig.chain.push(next.link.clone());
        rig.keeper.views.insert(rig.server.clone(), (rig.chain.clone(), Instant::now()));
        let due = rig.once_due(true);
        let moved = rig.tick(&[]).iter().any(|l| l.n > next.link.n);
        let marked = rig.once_marked();
        rig.end();
        assert!(waiting, "setup: it waits its random while");
        assert!(!due && !moved, "the other app's move was the one");
        assert!(marked, "and a restart asks for no other");
    }

    #[test]
    fn only_a_recovery_since_the_door_and_the_admission_leaves_it_with_a_dropped_device() {
        let _l = resolver::test_lock();
        let (mut state, _) = locked_server();
        let member = id(87);
        let span = crate::crdt::server_state::MemberSpan { from_ms: 50, until_ms: u64::MAX, ..Default::default() };
        state.member_record.insert(member.clone(), vec![span]);
        let holds = |door_ms: u64, lost_ms: i64| may_hold_door(&state, &member, door_ms, lost_ms);
        assert!(holds(100, 200), "it dropped a device after the door was set");
        assert!(!holds(100, 90), "a door set since is not with that device");
        assert!(!holds(10, 40), "the identity joined after its recovery");
        assert!(holds(100, i64::MAX), "a removal carries no time");
        assert!(!may_hold_door(&state, &id(89), 100, i64::MAX), "no member");
        resolver::forget_for_test(&id(86));

        // A removal wins over a recovery, and an identity that lost nothing is not named.
        let recovered = {
            use crate::identity::roster;
            let mut r = roster::Roster::legacy_for_test(&kp(95), &[&kp(96)]);
            let rec = roster::sign_recovery(&kp(95), &kp(97), 200, &[id(96)], false);
            r.add_phrase_statement(&roster::r_pub_of(&kp(97)), Some(rec), None).unwrap();
            r
        };
        let (_tmp, db, pass) = store_with(&recovered);
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        store.record_revoked_devices(&id(87), &[id(88)]).unwrap();
        assert_eq!(lost_identities(&store), HashMap::from([(id(95), 200), (id(87), i64::MAX)]));
    }

    #[test]
    fn a_due_past_the_device_cap_waits_for_a_leaf_again_after_a_restart() {
        let mut due = RemovalDue::new(Instant::now());
        for i in 0..=DUE_DEVICES_MAX {
            due.note(&format!("d{i}"));
        }
        due.judge(3, &[], |_| false);
        let row = serde_json::to_string(&StoredDue::from(&due)).unwrap();
        let mut back = RemovalDue::from(serde_json::from_str::<StoredDue>(&row).unwrap());
        assert_eq!(back.devices, due.devices, "each named device keeps the door its leaf left at");
        assert_eq!(back.overflow, Some(None));
        assert_eq!(back.judge(4, &["late".into()], |leaf| leaf == "late"), (false, false), "a removed leaf still listed holds it open");
    }

    #[test]
    fn grants_skip_a_removed_device_a_stale_link_still_names() {
        let _l = resolver::test_lock();
        let (master, kept, gone) = (id(41), id(42), id(43));
        resolver::update(&kept, &master);
        resolver::mark_revoked_by(&master, std::slice::from_ref(&gone));
        resolver::update(&gone, &master);
        let devices = grant_devices(&master);
        resolver::unmark_revoked_by(&master, std::slice::from_ref(&gone));
        for d in [&kept, &gone] {
            resolver::forget_for_test(d);
        }
        assert_eq!(devices, vec![kept]);
    }

    #[test]
    fn grants_reach_at_most_eight_devices_and_the_master_only_as_a_device() {
        let _l = resolver::test_lock();
        let master = id(50);
        let devices: Vec<String> = (51..61).map(id).collect();
        for d in &devices {
            resolver::update(d, &master);
        }
        let capped = grant_devices(&master);
        for d in &devices {
            resolver::forget_for_test(d);
        }
        assert_eq!(capped.len(), join_lock::GRANT_DEVICES);

        let (other, device) = (id(62), id(63));
        resolver::update(&device, &other);
        let bare = grant_devices(&other);
        resolver::update(&other, &other);
        let counted = grant_devices(&other);
        for d in [&device, &other] {
            resolver::forget_for_test(d);
        }
        assert_eq!(bare, vec![device.clone()], "the bare master is no device");
        assert!(counted.contains(&other) && counted.contains(&device), "a master its roster counts is one");
    }

    /// An owner's first lock in flight on a fresh server, and the relay's answers to it.
    fn first_lock_in_flight() -> (LockKeeper, ServerState, NewLock) {
        let (owner, owner_dev) = (kp(80), kp(81));
        let nonce = "00112233445566778899aabbccddeef0";
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), nonce);
        let state = ServerState::new(server.clone(), "S".into(), owner.peer_id());
        let first = join_lock::mint_owner_base(&server, 1, &owner, Some(nonce), &owner_dev).unwrap();
        (LockKeeper::default(), state, first)
    }

    /// How long the keeper keeps quiet about `server` from now.
    fn quiet_for(keeper: &LockKeeper, server: &str) -> Duration {
        keeper.quiet_until.get(server).map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()))
    }

    fn copy(new: &NewLock) -> NewLock {
        NewLock { link: new.link.clone(), door: zeroize::Zeroizing::new(*new.door), change: zeroize::Zeroizing::new(*new.change) }
    }

    fn offer(keeper: &mut LockKeeper, server: &str, new: &NewLock) {
        keeper.in_flight.insert(server.to_string(), InFlight { offer: Offer::Lock(copy(new)), at: Instant::now() });
    }

    #[test]
    fn a_relay_that_drops_the_device_proof_hears_fewer_and_fewer_offers() {
        let (mut keeper, state, first) = first_lock_in_flight();
        let server = state.server_id.clone();
        // A relay takes the lock and answers it without its device proof.
        let mut stripped = first.link.clone();
        stripped.dev = None;
        let mut waits = Vec::new();
        for _ in 0..10 {
            offer(&mut keeper, &server, &first);
            assert!(keeper.on_chain(&server, vec![stripped.clone()], Some(true), &state).is_none());
            waits.push(quiet_for(&keeper, &server));
        }
        assert!(waits[0] + Duration::from_secs(1) >= RETRY_LOCK, "a lock the relay holds otherwise is a miss: {waits:?}");
        assert!(waits.windows(2).all(|w| w[1] + Duration::from_millis(50) >= w[0]), "the wait never shrinks: {waits:?}");
        assert!(waits[2] + Duration::from_secs(1) >= RETRY_LOCK * 4, "it doubles: {waits:?}");
        assert!(waits[9] <= RETRY_MAX && waits[9] + Duration::from_secs(1) >= RETRY_MAX, "up to its bound: {waits:?}");

        // The relay keeps our lock: the next miss starts over.
        offer(&mut keeper, &server, &first);
        assert!(keeper.on_chain(&server, vec![first.link.clone()], Some(true), &state).is_some(), "the lock op");
        offer(&mut keeper, &server, &first);
        keeper.on_chain(&server, vec![stripped], Some(true), &state);
        assert!(quiet_for(&keeper, &server) <= RETRY_LOCK, "a held lock resets the wait");
    }

    #[test]
    fn a_relay_that_refuses_or_never_answers_hears_fewer_and_fewer_offers() {
        let (mut keeper, state, first) = first_lock_in_flight();
        let server = state.server_id.clone();
        offer(&mut keeper, &server, &first);
        keeper.on_chain(&server, Vec::new(), Some(false), &state);
        let once = quiet_for(&keeper, &server);
        offer(&mut keeper, &server, &first);
        keeper.on_chain(&server, Vec::new(), Some(false), &state);
        assert!(quiet_for(&keeper, &server) >= once + RETRY_LOCK / 2, "a refusal in a row waits longer");

        // An offer nobody answers is a miss too.
        let (mut keeper, state, first) = first_lock_in_flight();
        offer(&mut keeper, &server, &first);
        keeper.in_flight.get_mut(&server).unwrap().at = Instant::now().checked_sub(PUT_TIMEOUT + Duration::from_secs(1)).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (master, device) = (kp(82), kp(83));
        keeper.tick(&ServerStates::new(), LockKeys { master: &master, device: &device }, &WsRoomPeers::new(), &tx, &|_| Vec::new());
        assert!(quiet_for(&keeper, &server) + Duration::from_secs(1) >= RETRY_LOCK, "an unanswered offer waits");
        drop(state);
    }

    #[test]
    fn a_new_relay_connection_forgets_the_misses() {
        let (mut keeper, state, first) = first_lock_in_flight();
        let server = state.server_id.clone();
        for _ in 0..4 {
            offer(&mut keeper, &server, &first);
            keeper.on_chain(&server, Vec::new(), Some(false), &state);
        }
        assert!(quiet_for(&keeper, &server) > RETRY_LOCK, "setup: a streak");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        keeper.on_connected(&ServerStates::new(), &kp(84).peer_id(), &tx);
        assert_eq!(quiet_for(&keeper, &server), Duration::ZERO, "no wait left over");
        offer(&mut keeper, &server, &first);
        keeper.on_chain(&server, Vec::new(), Some(false), &state);
        assert!(quiet_for(&keeper, &server) <= RETRY_LOCK, "the next miss starts over");
    }

    #[test]
    fn a_miss_streak_quiet_for_its_bound_is_forgotten() {
        let (mut keeper, state, first) = first_lock_in_flight();
        let server = state.server_id.clone();
        for _ in 0..6 {
            offer(&mut keeper, &server, &first);
            keeper.on_chain(&server, Vec::new(), Some(false), &state);
        }
        let streak = quiet_for(&keeper, &server);
        assert!(streak > RETRY_LOCK * 8, "setup: a long streak {streak:?}");
        // Its wait ended, and no offer missed for RETRY_MAX after that.
        let past = Instant::now().checked_sub(RETRY_MAX + Duration::from_secs(1)).unwrap();
        keeper.misses.get_mut(&server).unwrap().2 = past;
        offer(&mut keeper, &server, &first);
        keeper.on_chain(&server, Vec::new(), Some(false), &state);
        assert!(quiet_for(&keeper, &server) <= RETRY_LOCK, "the streak decayed: {:?}", quiet_for(&keeper, &server));

        // A streak whose last wait only just ended keeps doubling.
        let (mut keeper, state, first) = first_lock_in_flight();
        for _ in 0..6 {
            offer(&mut keeper, &server, &first);
            keeper.on_chain(&server, Vec::new(), Some(false), &state);
        }
        keeper.misses.get_mut(&server).unwrap().2 = Instant::now();
        offer(&mut keeper, &server, &first);
        keeper.on_chain(&server, Vec::new(), Some(false), &state);
        assert!(quiet_for(&keeper, &server) > streak, "no decay inside the bound");
    }

    /// A store holding `roster` for its master, the way a contact's roster is kept.
    fn store_with(roster: &crate::identity::roster::Roster) -> (crate::test_tmp::TestDir, String, String) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("keeper.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        store.save_device_list(&roster.master, &serde_json::to_string(roster).unwrap(), 0, &[], 0).unwrap();
        (tmp, db, pass)
    }

    #[test]
    fn grants_follow_server_authority_after_a_mutual_removal() {
        use crate::identity::roster;
        let _l = resolver::test_lock();
        let master = kp(90);
        let (a, b) = (kp(91), kp(92));
        let (first, second) = if a.peer_id() < b.peer_id() { (&a, &b) } else { (&b, &a) };
        let m = master.peer_id();
        let mut r = roster::Roster::legacy_for_test(&master, &[first, second]);
        r.add_removal(roster::sign_removal(second, &m, roster::LEGACY_BASE, &first.peer_id(), &[]));
        r.add_removal(roster::sign_removal(first, &m, roster::LEGACY_BASE, &second.peer_id(), &[]));
        assert!(r.fold(|_| None, 0).members.is_empty(), "setup: the fold removes both");
        let (_tmp, db, pass) = store_with(&r);
        // The resolver follows the fold: both devices removed.
        resolver::mark_revoked_by(&m, &[first.peer_id(), second.peer_id()]);
        let mut auth = Authorities { store: Some((db, pass)), ..Default::default() };
        let devices = auth.grant_devices(&m);
        let first_out = auth.uncounted(&m, &first.peer_id());
        let second_out = auth.uncounted(&m, &second.peer_id());
        let resolver_view = grant_devices(&m);
        resolver::unmark_revoked_by(&m, &[first.peer_id(), second.peer_id()]);
        for d in [first.peer_id(), second.peer_id()] {
            resolver::forget_for_test(&d);
        }
        assert_eq!(devices, vec![first.peer_id()], "the device the walk keeps gets the change key");
        assert!(!first_out && second_out, "and only its links still count");
        assert!(resolver_view.is_empty(), "control: the fold's view grants nobody");
    }

    /// A keypair per index past the `u8` tags.
    fn wide_kp(i: u16) -> NativeKeypair {
        let mut seed = [0x5au8; 32];
        seed[..2].copy_from_slice(&i.to_be_bytes());
        NativeKeypair::from_secret_bytes(&seed)
    }

    /// R2 review (2): 300 identities' rosters past the old cap of 256, read again after
    /// the resolver moved (it moves on every ingest): the second pass reads no store.
    #[test]
    fn review_probe_authorities_past_the_cap() {
        use crate::identity::roster;
        let _l = resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("keeper.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let masters: Vec<String> = (0..300u16)
            .map(|i| {
                let (master, device) = (wide_kp(i), wide_kp(1000 + i));
                let r = roster::Roster::legacy_for_test(&master, &[&device]);
                store.save_device_list(&r.master, &serde_json::to_string(&r).unwrap(), 0, &[], 0).unwrap();
                r.master
            })
            .collect();
        let mut auth = Authorities { store: Some((db, pass)), ..Default::default() };
        for m in &masters {
            assert!(auth.counted(m).is_some_and(|c| c.len() == 1), "setup: each roster counts its device");
        }
        let stranger = wide_kp(2000).peer_id();
        resolver::update_many(&wide_kp(2001).peer_id(), [stranger.as_str()]);
        for m in &masters {
            auth.counted(m);
        }
        resolver::forget_for_test(&stranger);
        assert_eq!(auth.loads, 300, "the second pass reads the cache");
    }

    #[test]
    fn authorities_past_the_cap_let_only_the_least_recently_used_go() {
        let mut auth = Authorities::default();
        for i in 0..AUTHORITIES_HELD {
            auth.counted(&format!("m{i}"));
        }
        auth.counted("m0");
        auth.counted("one more");
        assert_eq!(auth.held.len(), AUTHORITIES_HELD);
        assert!(auth.held.contains_key("m0") && auth.held.contains_key("one more"), "a recent one stays");
        assert!(!auth.held.contains_key("m1"), "the least recently used goes");
        assert_eq!(auth.loads, AUTHORITIES_HELD as u64 + 1, "and nothing else was read again");
    }

    #[test]
    fn authorities_read_a_roster_again_once_it_is_saved() {
        use crate::identity::roster;
        let _l = resolver::test_lock();
        let (master, a, b) = (kp(95), kp(96), kp(97));
        let (_tmp, db, pass) = store_with(&roster::Roster::legacy_for_test(&master, &[&a]));
        let mut auth = Authorities { store: Some((db.clone(), pass.clone())), ..Default::default() };
        let m = master.peer_id();
        assert_eq!(auth.counted(&m).map(<[String]>::to_vec), Some(vec![a.peer_id()]));
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        super::super::roster_book::merge_for_test(&store, &roster::Roster::legacy_for_test(&master, &[&a, &b]), &kp(98).peer_id(), &kp(99).peer_id());
        let after = auth.counted(&m).map(<[String]>::to_vec).unwrap_or_default();
        for d in [a.peer_id(), b.peer_id()] {
            resolver::forget_for_test(&d);
        }
        assert!(after.contains(&b.peer_id()), "the saved roster is read again: {after:?}");
        assert_eq!(auth.loads, 2);
    }

    #[test]
    fn grants_go_to_the_devices_closest_to_the_phrase() {
        use crate::identity::roster;
        let master = kp(93);
        let m = master.peer_id();
        let root = kp(94);
        let mut r = roster::Roster::legacy_for_test(&master, &[&root]);
        // A counted device vouches a chain, then many devices hang off its far end.
        let mut voucher = root.clone();
        let mut chain = Vec::new();
        for tag in 100..103u8 {
            let d = kp(tag);
            r.add_consent(roster::sign_consent(&d, &m));
            r.add_vouch(roster::sign_vouch(&voucher, &m, roster::LEGACY_BASE, &d.peer_id()));
            chain.push(d.peer_id());
            voucher = d;
        }
        for tag in 110..122u8 {
            let d = kp(tag);
            r.add_consent(roster::sign_consent(&d, &m));
            r.add_vouch(roster::sign_vouch(&voucher, &m, roster::LEGACY_BASE, &d.peer_id()));
        }
        let (_tmp, db, pass) = store_with(&r);
        let mut auth = Authorities { store: Some((db, pass)), ..Default::default() };
        let devices = auth.grant_devices(&m);
        assert_eq!(devices.len(), join_lock::GRANT_DEVICES);
        assert_eq!(devices[0], root.peer_id(), "the root first");
        assert_eq!(&devices[1..4], chain.as_slice(), "then by depth");
    }

    /// `Instant` counts from boot: a nudged lock is due now on a machine up for seconds as
    /// on one up for days, and waits out no stagger.
    #[test]
    fn a_due_lock_is_due_at_once_on_a_machine_up_for_seconds() {
        let _boot = crate::node::types::booted_moments_ago(Duration::from_secs(2));
        let mut keeper = LockKeeper::default();
        keeper.nudge("s");
        assert!(keeper.due_since["s"].elapsed() >= Duration::from_secs(3600), "a nudged lock waited out a stagger");
    }

    /// A removed device's newest lock gives way at the next tick on a machine up for
    /// seconds too, without waiting out the grace.
    #[test]
    fn a_removed_tip_gives_way_at_once_on_a_machine_up_for_seconds() {
        let _l = resolver::test_lock();
        let _boot = crate::node::types::booted_moments_ago(Duration::from_secs(2));
        let (moderator, mod_dev) = (kp(72), kp(73));
        let (mut keeper, state, chain) = our_move_meets(&moderator, &mod_dev);
        let server = state.server_id.clone();
        keeper.pre_removal.insert(server.clone());
        refused(&mut keeper, &state, chain, &moderator, Some(&mod_dev));
        assert!(acts_at_once(&keeper, &server), "a removed device's newest lock waited out the grace");
    }

    /// HOL-SEC-260: with more staff devices than the fold keeps grant keys for, a keeper
    /// grants only what the fold keeps, so grant rounds end and two keepers never hand
    /// the same evicted grant back and forth every `GRANT_GAP`.
    #[test]
    fn grants_past_the_key_cap_settle_with_no_churn() {
        use crate::crdt::lock_state::MAX_GRANT_KEYS;
        use crate::crdt::operations::MemberRole;
        let _l = resolver::test_lock();
        let key_of = |i: u32| {
            let mut seed = [7u8; 32];
            seed[..4].copy_from_slice(&i.to_be_bytes());
            NativeKeypair::from_secret_bytes(&seed)
        };
        let (owner, owner_dev) = (kp(70), kp(71));
        let nonce = "00112233445566778899aabbccddeeff";
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), nonce);
        let mut state = ServerState::new(server.clone(), "S".into(), owner.peer_id());
        let pk = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, owner.public_key_protobuf());
        state.set_signer(owner.clone(), pk);
        resolver::update(&owner_dev.peer_id(), &owner.peer_id());
        let mut placed = vec![owner_dev.peer_id()];
        // 34 mods with eight devices each: 272 staff keys and the owner's, past the cap.
        for m in 0..34u32 {
            let master = key_of(1000 + m).peer_id();
            state.members.insert(master.clone(), crate::crdt::server_state::MemberInfo { peer_id: master.clone(), display_name: "m".into() });
            let at = crate::crdt::hlc::HlcTimestamp { physical_ms: 1, counter: m, actor: owner.peer_id() };
            state.roles.insert(master.clone(), crate::crdt::admin_lww::AdminLwwReg::new(MemberRole::Moderator, at, 3));
            for d in 0..8u32 {
                let device = key_of(m * 8 + d).peer_id();
                resolver::update(&device, &master);
                placed.push(device);
            }
        }
        let base = join_lock::mint_owner_base(&server, 1, &owner, Some(nonce), &owner_dev).unwrap();
        let fold = |state: &mut ServerState, door: Option<JoinSecret>, grants: BTreeMap<String, String>| {
            let op = state.create_op(CrdtPayload::JoinLock { link: base.link.clone(), door, grants });
            let _ = state.apply_op(&op);
        };
        fold(&mut state, Some(JoinSecret(hex::encode(base.door.as_slice()))), BTreeMap::new());
        // A mod already filed a grant for the owner's device in the shared pool.
        let own = join_lock::grant_key(&owner.peer_id(), &owner_dev.peer_id());
        let mut json = serde_json::to_value(&state.join_lock).unwrap();
        json["grants"] = serde_json::json!({ base.link.change.clone(): { own.clone(): [format!("{}.{}", "A".repeat(44), "B".repeat(64))] } });
        state.join_lock = serde_json::from_value(json).unwrap();
        let mut authorities = Authorities::default();
        let mut rounds = 0;
        loop {
            let grants = lock_grants(&server, &state, &base.link.change, &base.change, &mut authorities);
            if grants.is_empty() {
                break;
            }
            rounds += 1;
            assert!(rounds <= 8, "grant rounds end");
            fold(&mut state, None, grants);
        }
        let kept: Vec<&str> = state.join_lock.grant_keys(&base.link.change).collect();
        for d in &placed {
            resolver::forget_for_test(d);
        }
        assert!(kept.len() >= MAX_GRANT_KEYS - 1, "the fold keeps the cap's worth ({})", kept.len());
        assert!(!state.join_lock.grants_for(&base.link.change, &own).is_empty(), "the owner's device among them");
        assert_eq!(state.join_lock.owner_pool_keys(&base.link.change), vec![own.as_str()], "in the owner's own pool");
        assert!(rounds >= 4, "precondition: the grants took several ops ({rounds})");
    }
}
