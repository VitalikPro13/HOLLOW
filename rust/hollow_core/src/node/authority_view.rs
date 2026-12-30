//! The authority view a node builds for one server from its OWN store (DEVICE_PROOF_DESIGN
//! section 10): the book, the co-member rosters (`server_rosters`) and every held
//! `cp_roster`. The process-global resolver is never read here.
#![allow(dead_code)] // seams track C2 calls until the merge (`.team/INTERFACE.md`)

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use crate::crdt::authority::{self, AuthorityView, ViewEntry};
use crate::crdt::server_state::ServerState;
use crate::crdt::verdict::ViewSource;
use crate::identity::roster::Roster;
use crate::storage::messages::MessageStore;

/// Rosters a co-member delivered for `master` in this server (`server_rosters`, track C2).
pub(crate) type CoMemberRosters<'a> = &'a dyn Fn(&str) -> Vec<Roster>;

/// The view of `state`'s authority set as this replica holds it.
pub(crate) fn view_for(store: &MessageStore, db_path: &str, state: &ServerState, co_members: CoMemberRosters<'_>) -> AuthorityView {
    let mut view = AuthorityView::judging();
    for master in authority::authority_set(state) {
        let entry = entry_for(store, db_path, state, &master, co_members);
        view.insert(master, entry);
    }
    view
}

fn entry_for(store: &MessageStore, db_path: &str, state: &ServerState, master: &str, co_members: CoMemberRosters<'_>) -> ViewEntry {
    let (pinned, carried) = candidates(store, db_path, state, master, co_members);
    let (pinned, carried): (Vec<&Roster>, Vec<&Roster>) = (pinned.iter().collect(), carried.iter().collect());
    let mut entry = authority::judge_held(master, &authority::key_rule(state, master), &pinned, &carried);
    // Only our own identity's bases have a cut-off record here: a lost removal's cut
    // reaches the view through it alone, since a removal carries no time (HOL-SEC-235).
    if let Some(auth) = entry.auth.as_mut() {
        auth.cut_ms = auth.cut_ms.max(super::roster_book::cut_record_ms(store, &auth.base));
    }
    entry
}

/// The rosters a view judges `master` by: pinned (book, then co-member rosters) and
/// carried (held `cp_roster`s).
fn candidates(
    store: &MessageStore,
    db_path: &str,
    state: &ServerState,
    master: &str,
    co_members: CoMemberRosters<'_>,
) -> (Vec<Roster>, Vec<Roster>) {
    let (mut pinned, mut carried): (Vec<Roster>, Vec<Roster>) = (Vec::new(), Vec::new());
    if !ignored_for_test(db_path, master) {
        // Read raw: `judge` verifies every statement it keeps, once.
        let book = match held_own(store, master) {
            Some(held) => held,
            None => store.load_roster(master).ok().flatten(),
        };
        pinned.extend(book.filter(|r| r.master == master));
        pinned.extend(co_members(master));
        carried.extend(authority::held_cp_rosters(state).into_iter().filter(|r| r.master == master));
    }
    (pinned, carried)
}

/// `master`'s devices in `state` judged with the relay's copy merged under OUR key
/// (design ROSTER-CHECK): the copy is carried, so it merges only under the key our own
/// rosters chose and never picks it. A copy under another key is a conflict; ours
/// legacy and the copy keyed counts a device only where both count it. With no roster
/// of ours the copy alone judges; no copy places nothing.
pub(crate) fn relay_placement(
    store: &MessageStore,
    db_path: &str,
    state: &ServerState,
    master: &str,
    relay: Option<&Roster>,
) -> super::roster_check::Placement {
    let co = |m: &str| co_member_rosters(store, &state.server_id, m);
    let (pinned, carried) = candidates(store, db_path, state, master, &co);
    placement_from(master, &authority::key_rule(state, master), &pinned, &carried, relay)
}

/// [`relay_placement`] over the rosters already gathered.
pub(crate) fn placement_from(
    master: &str,
    rule: &authority::KeyRule,
    pinned: &[Roster],
    carried: &[Roster],
    relay: Option<&Roster>,
) -> super::roster_check::Placement {
    use super::roster_check::Placement;
    let Some(relay) = relay else { return Placement::default() };
    let pinned: Vec<&Roster> = pinned.iter().collect();
    let mut carried: Vec<&Roster> = carried.iter().collect();
    // No roster of ours: the relay's copy alone. The gate only narrows what the caller
    // already places, so the copy can take a device away but never add one.
    let Some(key) = authority::judge_held(master, rule, &pinned, &carried).key else {
        let alone = authority::judge(master, &authority::KeyRule::FirstHeld, &[relay]).auth.unwrap_or_default();
        let removed: std::collections::BTreeSet<String> = alone.removed.into_keys().collect();
        let counted = alone.counted.into_iter().filter(|d| !removed.contains(d)).collect();
        return Placement { counted, removed, conflict: false };
    };
    if !key.is_empty() && relay.r_pub != key {
        return Placement { conflict: true, ..Placement::default() };
    }
    carried.push(relay);
    let Some(merged) = authority::judge_held(master, rule, &pinned, &carried).auth else { return Placement::default() };
    let mut out = Placement { counted: merged.counted, removed: merged.removed.into_keys().collect(), conflict: false };
    if key.is_empty() && !relay.r_pub.is_empty() {
        let alone = authority::judge(master, &authority::KeyRule::FirstHeld, &[relay]).auth.unwrap_or_default();
        out.counted.retain(|d| alone.counts(d));
        out.removed.extend(alone.removed.into_keys());
    }
    let removed = out.removed.clone();
    out.counted.retain(|d| !removed.contains(d));
    out
}

/// The co-member rosters of `master` held for `server_id` (section 9's keep rules).
fn co_member_rosters(store: &MessageStore, server_id: &str, master: &str) -> Vec<Roster> {
    super::server_rosters::co_member_rosters(store, server_id, master)
}

/// Make `state` judge by this node's store from now on.
pub(crate) fn install(state: &mut ServerState, db_path: &str, db_passphrase: &str) {
    let (path, pass) = (db_path.to_string(), db_passphrase.to_string());
    state.set_view_source(ViewSource(Arc::new(move |state: &ServerState, master: &str| {
        let store = MessageStore::lease(&path, &pass).ok()?;
        let co = |m: &str| co_member_rosters(&store, &state.server_id, m);
        Some(entry_for(&store, &path, state, master, &co))
    })));
}

/// Masters whose roster a node saved since its last tick, by database path: a cache
/// signal for the views, never a source of statements.
static SAVED: Mutex<Option<HashMap<String, BTreeSet<String>>>> = Mutex::new(None);

/// A roster of `master` was written to `store` (`roster_book`'s one write path).
pub(crate) fn note_saved(store: &MessageStore, master: &str) {
    let Some(path) = store.db_path() else { return };
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    saved.get_or_insert_with(HashMap::new).entry(path).or_default().insert(master.to_string());
}

/// Our own roster from before a change typed in this process, by database path: the
/// views judge our identity by it until the node takes the change (`release_own`), so no
/// rebuild in between steps a server back before its settling reads what it held
/// (section 8.1).
static OWN_HELD: Mutex<Vec<OwnHeld>> = Mutex::new(Vec::new());

struct OwnHeld {
    db: String,
    master: String,
    roster: Option<Roster>,
    at: std::time::Instant,
}

/// A node that never takes the change (stopped, wedged) lets the hold go after this.
const OWN_HOLD_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// Hold our own stored roster before a change to it; false when one is held already
/// (the oldest stays: it is the one the node's servers were judged by).
pub(crate) fn hold_own(store: &MessageStore, master: &str) -> bool {
    hold_own_as(store, master, store.load_roster(master).ok().flatten())
}

/// [`hold_own`] with the roster to judge by given: an owed settling's at a start
/// (`settle_owed`), the change it was noted before having landed already.
pub(crate) fn hold_own_as(store: &MessageStore, master: &str, roster: Option<Roster>) -> bool {
    let Some(db) = store.db_path() else { return false };
    let mut held = OWN_HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.retain(|h| h.at.elapsed() < OWN_HOLD_MAX);
    if held.iter().any(|h| h.db == db && h.master == master) {
        return false;
    }
    held.push(OwnHeld { db, master: master.to_string(), roster, at: std::time::Instant::now() });
    true
}

/// The node took the change: judge by the stored roster again, in every view on the
/// next tick.
pub(crate) fn release_own(store: &MessageStore, master: &str) {
    let Some(db) = store.db_path() else { return };
    let released = {
        let mut held = OWN_HELD.lock().unwrap_or_else(|e| e.into_inner());
        let before = held.len();
        held.retain(|h| !(h.db == db && h.master == master));
        held.len() != before
    };
    if released {
        note_saved(store, master);
    }
}

fn held_own(store: &MessageStore, master: &str) -> Option<Option<Roster>> {
    let db = store.db_path()?;
    let held = OWN_HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.iter().find(|h| h.db == db && h.master == master && h.at.elapsed() < OWN_HOLD_MAX).map(|h| h.roster.clone())
}

fn take_saved(key: &str) -> BTreeSet<String> {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    saved.as_mut().and_then(|m| m.remove(key)).unwrap_or_default()
}

/// Servers whose view changed and wait for the coalesced rebuild (section 10): the
/// event loop owns one and drains it on its tick.
#[derive(Debug, Default)]
pub(crate) struct ViewDirty {
    servers: BTreeSet<String>,
    /// The store's own path, the key `note_saved` files under (resolved once).
    key: Option<String>,
    last_rebuild: HashMap<String, std::time::Instant>,
    /// Servers outside a recovery whose owner's saved roster stops counting a device, by
    /// when first seen: due without the gap, oldest first. The owner's new entry goes in
    /// only on the tick that rebuilds the server (HOL-SEC-234).
    cut: HashMap<String, std::time::Instant>,
}

/// At most one view-triggered rebuild per server per this long (section 14).
const REBUILD_GAP: std::time::Duration = std::time::Duration::from_secs(10);
/// Rebuilds one batch tick runs on the event loop; the rest stay marked for the next.
const REBUILDS_PER_TICK: usize = 4;

impl ViewDirty {
    pub(crate) fn mark(&mut self, server: &str) {
        self.servers.insert(server.to_string());
    }

    pub(crate) fn take(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.servers)
    }

    /// Judge again every master whose roster was saved, in every state whose view holds
    /// it, and return the servers to rebuild now (each at most once per `REBUILD_GAP`, at
    /// most `REBUILDS_PER_TICK` of them). One whose owner's roster stops counting a device
    /// skips the gap and goes first, the longest waiting first.
    pub(crate) fn due(&mut self, states: &mut HashMap<String, ServerState>, db_path: &str, db_passphrase: &str) -> Vec<String> {
        if rebuilds_held_for_test(db_path) {
            return Vec::new();
        }
        if self.key.is_none() {
            self.key = MessageStore::lease(db_path, db_passphrase).ok().and_then(|s| s.db_path());
        }
        let saved = self.key.as_deref().map(take_saved).unwrap_or_default();
        let now = std::time::Instant::now();
        self.cut.retain(|s, _| states.contains_key(s));
        for (server, state) in states.iter_mut() {
            let mut changed = false;
            let owner = state.anchor_owner();
            for master in &saved {
                // HOL-SEC-234: the rebuild after an owner's cut opens our recovery hold,
                // which no secret set meanwhile may outrun. Until it runs the server keeps
                // judging by the old view, where what the new one would count parks. The
                // owner's only: a member could cycle its own devices to force rebuilds.
                if owner.as_deref() == Some(master.as_str()) && !state.in_recovery() {
                    if self.cut.contains_key(server) {
                        continue;
                    }
                    if owner_cut(state, master) {
                        self.cut.insert(server.clone(), now);
                        continue;
                    }
                }
                changed |= state.refresh_view_of(master);
            }
            // A retire past its author's rebuild budget waits for this rebuild (section 14).
            if changed || state.retire_rebuild_due() {
                self.servers.insert(server.clone());
            }
        }
        let gap_over = |s: &String| self.last_rebuild.get(s).is_none_or(|at| now.duration_since(*at) >= REBUILD_GAP);
        let mut cut: Vec<(std::time::Instant, &String)> = self.cut.iter().map(|(s, at)| (*at, s)).collect();
        cut.sort();
        let due: Vec<String> = cut
            .into_iter()
            .map(|(_, s)| s)
            .chain(self.servers.iter().filter(|s| !self.cut.contains_key(*s) && gap_over(s)))
            .take(REBUILDS_PER_TICK)
            .cloned()
            .collect();
        for s in &due {
            if self.cut.remove(s).is_some()
                && let Some(state) = states.get_mut(s)
                && let Some(owner) = state.anchor_owner()
            {
                state.refresh_view_of(&owner);
            }
            self.servers.remove(s);
            self.last_rebuild.insert(s.clone(), now);
        }
        self.last_rebuild.retain(|_, at| now.duration_since(*at) < REBUILD_GAP);
        due
    }
}

/// Whether `owner`'s roster as saved stops counting a device `state`'s view counts.
fn owner_cut(state: &ServerState, owner: &str) -> bool {
    let counted = |e: Option<&ViewEntry>| e.and_then(|e| e.auth.as_ref()).map(|a| a.counted.clone()).unwrap_or_default();
    let before = counted(state.authority.entry(owner));
    let Some(source) = state.view_source.clone() else { return false };
    if before.is_empty() {
        return false;
    }
    (source.0)(state, owner).is_some_and(|new| !before.is_subset(&counted(Some(&new))))
}

#[cfg(test)]
static REBUILDS_HELD: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Harness: the node at `db_path` takes no saved roster into its views and rebuilds
/// nothing for one (a busy event loop's `REBUILD_GAP`, stretched) until released.
#[cfg(test)]
pub(crate) fn hold_rebuilds_for_test(db_path: &str, held: bool) {
    let mut h = REBUILDS_HELD.lock().unwrap_or_else(|e| e.into_inner());
    h.retain(|p| p != db_path);
    if held {
        h.push(db_path.to_string());
    }
}

#[cfg(test)]
fn rebuilds_held_for_test(db_path: &str) -> bool {
    REBUILDS_HELD.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|p| p == db_path)
}

#[cfg(not(test))]
fn rebuilds_held_for_test(_db_path: &str) -> bool {
    false
}

#[cfg(test)]
static IGNORED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Harness: the node at `db_path` refuses every roster of `master` (book and
/// `server_rosters` alike), so its view reads `master` as `Missing`.
#[cfg(test)]
pub(crate) fn ignore_for_test(db_path: &str, master: &str) {
    IGNORED.lock().unwrap_or_else(|e| e.into_inner()).push((db_path.to_string(), master.to_string()));
}

/// Harness: undo `ignore_for_test`, as if the roster had just arrived.
#[cfg(test)]
pub(crate) fn unignore_for_test(db_path: &str, master: &str) {
    IGNORED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, m)| !(p == db_path && m == master));
}

#[cfg(test)]
pub(crate) fn ignored_for_test(db_path: &str, master: &str) -> bool {
    IGNORED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(p, m)| p == db_path && m == master)
}

#[cfg(not(test))]
pub(crate) fn ignored_for_test(_db_path: &str, _master: &str) -> bool {
    false
}

#[cfg(test)]
static BOOK_REFUSED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Harness: the node of `device` writes no book roster of `master`, as a member that
/// never met it (no notice, card or friendship reaches it); `server_rosters` still keeps.
#[cfg(test)]
pub(crate) fn refuse_book_for_test(device: &str, master: &str) {
    BOOK_REFUSED.lock().unwrap_or_else(|e| e.into_inner()).push((device.to_string(), master.to_string()));
}

#[cfg(test)]
pub(crate) fn unrefuse_book_for_test(device: &str) {
    BOOK_REFUSED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(d, _)| d != device);
}

#[cfg(test)]
pub(crate) fn book_refused_for_test(device: &str, master: &str) -> bool {
    BOOK_REFUSED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(d, m)| d == device && m == master)
}

#[cfg(not(test))]
pub(crate) fn book_refused_for_test(_device: &str, _master: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::authority::DeviceVerdict;
    use crate::crdt::testkeys::keys;

    /// A phrase-rooted roster of `master` keeping `devices`, each consenting.
    fn rooted(master: &crate::identity::native_identity::NativeKeypair, recovery: &crate::identity::native_identity::NativeKeypair, devices: &[&crate::identity::native_identity::NativeKeypair]) -> Roster {
        use crate::identity::roster;
        let mut r = Roster::new(&master.peer_id());
        for d in devices {
            r.add_consent(roster::sign_consent(d, &master.peer_id()));
        }
        let keep: Vec<String> = devices.iter().map(|d| d.peer_id()).collect();
        r.add_phrase_statement(&roster::r_pub_of(recovery), Some(roster::sign_recovery(master, recovery, 1_000, &keep, false)), None)
            .expect("a fresh roster takes any key");
        r
    }

    /// Design ROSTER-CHECK MED-4: the relay's copy merges under OUR key and never picks
    /// it; a removal anywhere in the merge wins; another key is a conflict, never a
    /// refusal; ours legacy and the copy keyed counts only what both count.
    #[test]
    fn the_relays_copy_is_judged_under_our_key() {
        use crate::crdt::authority::KeyRule;
        use crate::node::roster_check::Placed;
        let (m, m_id, _) = keys(51);
        let (rec, _, _) = keys(52);
        let (rec2, _, _) = keys(55);
        let (phone, phone_id, _) = keys(53);
        let (laptop, laptop_id, _) = keys(54);
        let ours = rooted(&m, &rec, &[&phone, &laptop]);
        let rule = KeyRule::FirstHeld;
        let at = |relay: Option<&Roster>, pinned: &[Roster]| placement_from(&m_id, &rule, pinned, &[], relay);

        let none = at(None, std::slice::from_ref(&ours));
        assert_eq!(none.of(&phone_id), Placed::Skip, "no answer places nothing");
        let same = at(Some(&ours), std::slice::from_ref(&ours));
        assert_eq!((same.of(&phone_id), same.of(&laptop_id)), (Placed::Ask, Placed::Ask));

        let mut removing = ours.clone();
        let base = removing.base();
        removing.add_removal(crate::identity::roster::sign_removal(&phone, &m_id, &base, &laptop_id, &[]));
        let removed = at(Some(&removing.verified(1_000)), std::slice::from_ref(&ours));
        assert_eq!(removed.of(&laptop_id), Placed::Removed, "the relay's removal counts");
        assert_eq!(removed.of(&phone_id), Placed::Ask);

        let forged = rooted(&m, &rec2, &[&phone, &laptop]);
        let conflict = at(Some(&forged), std::slice::from_ref(&ours));
        assert_eq!(conflict.of(&phone_id), Placed::Conflict, "another key is a conflict");
        let mut forged_removal = forged.clone();
        let fbase = forged_removal.base();
        forged_removal.add_removal(crate::identity::roster::sign_removal(&phone, &m_id, &fbase, &laptop_id, &[]));
        assert_eq!(at(Some(&forged_removal), std::slice::from_ref(&ours)).of(&laptop_id), Placed::Conflict, "and never a refusal");

        let legacy = Roster::legacy_for_test(&m, &[&phone, &laptop]);
        let keyed_phone_only = rooted(&m, &rec, &[&phone]);
        let both = at(Some(&keyed_phone_only), std::slice::from_ref(&legacy));
        assert_eq!(both.of(&phone_id), Placed::Ask, "counted in both");
        assert_eq!(both.of(&laptop_id), Placed::Skip, "ours legacy counts it, the keyed copy does not");
        let legacy_phone_only = Roster::legacy_for_test(&m, &[&phone]);
        let keyed_both = rooted(&m, &rec, &[&phone, &laptop]);
        let only_relay = at(Some(&keyed_both), std::slice::from_ref(&legacy_phone_only));
        assert_eq!(only_relay.of(&laptop_id), Placed::Skip, "the keyed copy counts it, ours legacy does not: the copy never picks");
        assert_eq!(only_relay.of(&phone_id), Placed::Ask);

        assert_eq!(at(Some(&ours), &[]).of(&phone_id), Placed::Ask, "no roster of ours: the copy alone narrows");
        assert_eq!(at(Some(&removing.verified(1_000)), &[]).of(&laptop_id), Placed::Removed, "and its removal counts");
    }

    /// A saved roster re-judges its master in EVERY held server whose view holds it,
    /// whichever server the save came through (C2's `server_rosters::keep` included).
    #[test]
    fn a_saved_roster_marks_every_server_whose_view_holds_its_master() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        let (member, m_id, _) = keys(31);
        let (phone, phone_id, _) = keys(32);
        let state_with = |sid: &str, holds: bool| {
            let mut s = ServerState::skeleton(sid.into());
            let mut v = AuthorityView::judging();
            if holds {
                v.insert(m_id.clone(), ViewEntry::default());
            }
            s.authority = Arc::new(v);
            install(&mut s, &db, &pass);
            s
        };
        let mut states: HashMap<String, ServerState> =
            [("a", true), ("b", true), ("c", false)].into_iter().map(|(sid, holds)| (sid.to_string(), state_with(sid, holds))).collect();
        let mut dirty = ViewDirty::default();
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "nothing saved yet");

        let roster = Roster::genesis(&member, &keys(33).0, &phone, super::super::roster_book::now_ms());
        super::super::roster_book::merge_for_test(&store, &roster, &keys(34).1, &keys(35).1);
        let mut due = dirty.due(&mut states, &db, &pass);
        due.sort();
        assert_eq!(due, vec!["a".to_string(), "b".to_string()], "both servers holding the master re-judge, the other does not");
        for sid in ["a", "b"] {
            assert_eq!(states[sid].authority.device_verdict(&m_id, &phone_id), DeviceVerdict::Counted, "{sid} counts the saved device");
        }
    }

    /// HOL-SEC-235: an entry's cut is its roster's newest recovery, raised by the cut-off
    /// record this device keeps for that base (a lost removal carries no time).
    #[test]
    fn an_entrys_cut_is_the_recovery_raised_by_our_own_record() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        let (member, m_id, _) = keys(31);
        let at = super::super::roster_book::now_ms() - 60_000;
        let roster = Roster::genesis(&member, &keys(33).0, &keys(32).0, at);
        super::super::roster_book::merge_for_test(&store, &roster, &keys(34).1, &keys(35).1);
        let state = ServerState::skeleton("s".into());
        let cut = |store: &MessageStore| entry_for(store, &db, &state, &m_id, &|_| Vec::new()).auth.and_then(|a| a.cut_ms);
        assert_eq!(cut(&store), Some(at), "the roster's recovery");
        super::super::roster_book::note_cut_for_test(&store, &roster.base(), &keys(36).1, at + 5_000);
        assert_eq!(cut(&store), Some(at + 5_000), "our record's newer cut");
        super::super::roster_book::note_cut_for_test(&store, "another base", &keys(37).1, at + 9_000);
        assert_eq!(cut(&store), Some(at + 5_000), "another base's record");
    }

    /// Section 8.1: a change typed here is judged by the roster from before it until
    /// the node takes the change; then every view holding the master judges again.
    #[test]
    fn a_held_own_roster_judges_until_released_then_every_view_rejudges() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        let (member, m_id, _) = keys(41);
        let (phone, phone_id, _) = keys(42);
        let mut s = ServerState::skeleton("a".into());
        let mut v = AuthorityView::judging();
        v.insert(m_id.clone(), ViewEntry::default());
        s.authority = Arc::new(v);
        install(&mut s, &db, &pass);
        let mut states: HashMap<String, ServerState> = [("a".to_string(), s)].into_iter().collect();
        let mut dirty = ViewDirty::default();

        assert!(hold_own(&store, &m_id), "nothing held yet");
        assert!(!hold_own(&store, &m_id), "the oldest hold stays");
        let roster = Roster::genesis(&member, &keys(43).0, &phone, super::super::roster_book::now_ms());
        super::super::roster_book::merge_for_test(&store, &roster, &keys(44).1, &keys(45).1);
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "the held roster still judges");
        assert_ne!(states["a"].authority.device_verdict(&m_id, &phone_id), DeviceVerdict::Counted);

        release_own(&store, &m_id);
        assert_eq!(dirty.due(&mut states, &db, &pass), vec!["a".to_string()], "released: the view judges again");
        assert_eq!(states["a"].authority.device_verdict(&m_id, &phone_id), DeviceVerdict::Counted);
    }

    /// Section 14: a retire held past its author's rebuild budget marks its server for
    /// the tick's coalesced rebuild, at most once per gap.
    #[test]
    fn a_held_retire_marks_its_server_for_the_coalesced_rebuild() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let mut states: HashMap<String, ServerState> =
            ["a", "b"].into_iter().map(|sid| (sid.to_string(), ServerState::skeleton(sid.into()))).collect();
        let mut dirty = ViewDirty::default();
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "nothing held");
        states.get_mut("a").unwrap().hold_retire_for_test();
        assert_eq!(dirty.due(&mut states, &db, &pass), vec!["a".to_string()], "the held retire's server rebuilds");
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "once per gap, however often it is marked");
    }

    /// HOL-SEC-234: a save that stops the view counting an owner device rebuilds on this
    /// tick even inside the gap, since that rebuild opens the member's recovery hold and,
    /// until it does, a key the restoring install sets reaches members the hold withholds
    /// it from (and the member's cut, HOL-SEC-235, falls after that key). Any other
    /// change, the owner's new device or a co-member's, still waits out the gap.
    #[test]
    fn sec234c_an_owner_device_cut_rebuilds_inside_the_gap() {
        use crate::identity::roster::{sign_consent, sign_removal, sign_vouch};
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        let (owner, o_id, _) = keys(61);
        let (phone, _, _) = keys(63);
        let (laptop, laptop_id, _) = keys(64);
        let (tablet, tablet_id, _) = keys(65);
        let (member, m_id, _) = keys(66);
        let (local_master, local_device) = (keys(68).1, keys(69).1);
        let mut s = ServerState::skeleton("a".into());
        s.owner_pin = Some(o_id.clone());
        let mut v = AuthorityView::judging();
        v.insert(o_id.clone(), ViewEntry::default());
        v.insert(m_id.clone(), ViewEntry::default());
        s.authority = Arc::new(v);
        install(&mut s, &db, &pass);
        let mut states: HashMap<String, ServerState> = [("a".to_string(), s)].into_iter().collect();
        let mut dirty = ViewDirty::default();
        let merge = |r: &Roster| super::super::roster_book::merge_for_test(&store, r, &local_master, &local_device);
        let counts = |states: &HashMap<String, ServerState>, d: &str| states["a"].authority.counts(&o_id, d);

        let (m_phone, m_laptop) = (keys(67).0, keys(70).0);
        let m_laptop_id = m_laptop.peer_id();
        let mut roster = rooted(&owner, &keys(62).0, &[&phone, &laptop]);
        let mut theirs = rooted(&member, &keys(71).0, &[&m_phone, &m_laptop]);
        merge(&roster);
        merge(&theirs);
        assert_eq!(dirty.due(&mut states, &db, &pass), vec!["a".to_string()], "precondition: the rosters rebuild");
        assert!(counts(&states, &laptop_id) && states["a"].authority.counts(&m_id, &m_laptop_id), "precondition: both laptops count");

        let m_base = theirs.base();
        theirs.add_removal(sign_removal(&m_phone, &m_id, &m_base, &m_laptop_id, &[]));
        merge(&theirs);
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "control: a co-member's device cut waits out the gap");
        assert!(!states["a"].authority.counts(&m_id, &m_laptop_id), "control: the view dropped the co-member's laptop");
        let base = roster.base();
        roster.add_vouch(sign_vouch(&phone, &o_id, &base, &tablet_id));
        roster.add_consent(sign_consent(&tablet, &o_id));
        merge(&roster);
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "control: an owner device added waits out the gap");
        assert!(counts(&states, &tablet_id), "control: the view took the new device");

        roster.add_removal(sign_removal(&phone, &o_id, &base, &laptop_id, &[]));
        merge(&roster);
        assert_eq!(dirty.due(&mut states, &db, &pass), vec!["a".to_string()], "an owner device cut waited out the gap");
        assert!(!counts(&states, &laptop_id), "the view dropped the laptop");
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "the cut rebuilt once");
    }

    fn review_db() -> (crate::test_tmp::TestDir, String, String, MessageStore) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        (tmp, db, pass, store)
    }

    fn review_owned(sid: &str, owner: &str, db: &str, pass: &str) -> ServerState {
        let mut s = ServerState::skeleton(sid.into());
        s.owner_pin = Some(owner.to_string());
        let mut v = AuthorityView::judging();
        v.insert(owner.to_string(), ViewEntry::default());
        s.authority = Arc::new(v);
        install(&mut s, db, pass);
        s
    }

    /// HOL-SEC-234 (review): one owner's cut over more servers than a tick rebuilds: a
    /// server takes the owner's new entry only on the tick that rebuilds it (and opens its
    /// hold), so none judges live ingest by the cut view unheld.
    #[test]
    fn sec234c_a_cut_over_more_servers_than_a_tick_installs_only_with_the_rebuild() {
        use crate::identity::roster::sign_removal;
        let (_tmp, db, pass, store) = review_db();
        let (owner, o_id, _) = keys(81);
        let (phone, _, _) = keys(83);
        let (laptop, laptop_id, _) = keys(84);
        let (local_master, local_device) = (keys(88).1, keys(89).1);
        let sids: Vec<String> = (0..6).map(|i| format!("s{i}")).collect();
        let mut states: HashMap<String, ServerState> = sids.iter().map(|sid| (sid.clone(), review_owned(sid, &o_id, &db, &pass))).collect();
        let mut dirty = ViewDirty::default();
        let mut roster = rooted(&owner, &keys(82).0, &[&phone, &laptop]);
        super::super::roster_book::merge_for_test(&store, &roster, &local_master, &local_device);
        let mut first = Vec::new();
        for _ in 0..3 {
            first.extend(dirty.due(&mut states, &db, &pass));
            std::thread::sleep(REBUILD_GAP);
        }
        assert_eq!(first.len(), 6, "precondition: every server took the roster");
        let base = roster.base();
        roster.add_removal(sign_removal(&phone, &o_id, &base, &laptop_id, &[]));
        super::super::roster_book::merge_for_test(&store, &roster, &local_master, &local_device);
        let due = dirty.due(&mut states, &db, &pass);
        let unrebuilt: Vec<&String> = sids.iter().filter(|s| !due.contains(s)).collect();
        let cut_view_unrebuilt: Vec<&&String> = unrebuilt.iter().filter(|s| !states[s.as_str()].authority.counts(&o_id, &laptop_id)).collect();
        assert!(cut_view_unrebuilt.is_empty(), "servers whose view already stopped counting the owner's laptop but did not rebuild this tick: {cut_view_unrebuilt:?} (due {due:?})");
    }

    /// HOL-SEC-234 (review): an owner who cuts a device in every save never keeps another
    /// owner's cut server waiting: cut servers go oldest first, not by server id.
    #[test]
    fn sec234c_an_owner_cutting_every_tick_never_starves_another_owners_cut() {
        use crate::identity::roster::{sign_consent, sign_removal, sign_vouch};
        let (_tmp, db, pass, store) = review_db();
        let (bad, bad_id, _) = keys(91);
        let (bad_phone, _, _) = keys(93);
        let (good, good_id, _) = keys(94);
        let (good_phone, _, _) = keys(96);
        let (good_laptop, good_laptop_id, _) = keys(97);
        let (local_master, local_device) = (keys(98).1, keys(99).1);
        let mut states: HashMap<String, ServerState> = (0..REBUILDS_PER_TICK).map(|i| format!("0{i}")).map(|sid| { let s = review_owned(&sid, &bad_id, &db, &pass); (sid, s) }).collect();
        states.insert("zz".into(), review_owned("zz", &good_id, &db, &pass));
        let mut dirty = ViewDirty::default();
        let extra0 = keys(110).0;
        let mut bad_roster = rooted(&bad, &keys(92).0, &[&bad_phone, &extra0]);
        let mut good_roster = rooted(&good, &keys(95).0, &[&good_phone, &good_laptop]);
        super::super::roster_book::merge_for_test(&store, &bad_roster, &local_master, &local_device);
        super::super::roster_book::merge_for_test(&store, &good_roster, &local_master, &local_device);
        for _ in 0..3 {
            let _ = dirty.due(&mut states, &db, &pass);
            std::thread::sleep(REBUILD_GAP);
        }
        // The good owner's laptop is cut: its server should rebuild on the next tick.
        let gbase = good_roster.base();
        good_roster.add_removal(sign_removal(&good_phone, &good_id, &gbase, &good_laptop_id, &[]));
        super::super::roster_book::merge_for_test(&store, &good_roster, &local_master, &local_device);
        // Every tick the bad owner vouches a fresh device and removes the previous one.
        let mut prev = Some(extra0);
        let mut good_rebuilt = false;
        for i in 0..8u8 {
            let next = keys(100 + i).0;
            let base = bad_roster.base();
            bad_roster.add_vouch(sign_vouch(&bad_phone, &bad_id, &base, &next.peer_id()));
            bad_roster.add_consent(sign_consent(&next, &bad_id));
            if let Some(p) = prev.take() {
                bad_roster.add_removal(sign_removal(&bad_phone, &bad_id, &base, &p.peer_id(), &[]));
            }
            prev = Some(next);
            super::super::roster_book::merge_for_test(&store, &bad_roster, &local_master, &local_device);
            let due = dirty.due(&mut states, &db, &pass);
            good_rebuilt |= due.iter().any(|s| s == "zz");
        }
        assert!(!states["zz"].authority.counts(&good_id, &good_laptop_id), "precondition: zz's view dropped the laptop");
        assert!(good_rebuilt, "the good owner's cut server never rebuilt across 8 ticks while another owner cut every tick");
    }

    /// HOL-SEC-234: a server already in recovery takes a further owner cut at once and
    /// rebuilds within the gap like any change: the open hold judges secrets by the live
    /// view, so the cut skips no queue.
    #[test]
    fn sec234c_an_owner_cut_inside_an_open_hold_waits_out_the_gap() {
        use crate::identity::roster::sign_removal;
        let (_tmp, db, pass, store) = review_db();
        let (owner, o_id, _) = keys(121);
        let (phone, _, _) = keys(123);
        let (laptop, laptop_id, _) = keys(124);
        let (local_master, local_device) = (keys(128).1, keys(129).1);
        let mut s = review_owned("h", &o_id, &db, &pass);
        s.recovery = Some(Arc::new(crate::crdt::hold::Recovery {
            trigger_ms: 1,
            base: None,
            base_op: None,
            pre: Arc::new(ServerState::skeleton("h".into())),
            removals: Default::default(),
            leaves: None,
            shell: None,
            round: None,
            floor_b: None,
            dropped: Vec::new(),
            kept: Default::default(),
            owner_at: Some(1),
            known: Default::default(),
        }));
        let mut states: HashMap<String, ServerState> = [("h".to_string(), s)].into_iter().collect();
        let mut dirty = ViewDirty::default();
        let mut roster = rooted(&owner, &keys(122).0, &[&phone, &laptop]);
        super::super::roster_book::merge_for_test(&store, &roster, &local_master, &local_device);
        assert_eq!(dirty.due(&mut states, &db, &pass), vec!["h".to_string()], "precondition: the roster rebuilds");
        let base = roster.base();
        roster.add_removal(sign_removal(&phone, &o_id, &base, &laptop_id, &[]));
        super::super::roster_book::merge_for_test(&store, &roster, &local_master, &local_device);
        assert!(dirty.due(&mut states, &db, &pass).is_empty(), "a cut inside an open hold skipped the gap");
        assert!(!states["h"].authority.counts(&o_id, &laptop_id), "the open hold's view dropped the laptop at once");
    }

    #[test]
    fn one_tick_rebuilds_a_bounded_number_of_servers_and_keeps_the_rest_marked() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let mut states: HashMap<String, ServerState> = HashMap::new();
        let mut dirty = ViewDirty::default();
        for i in 0..(REBUILDS_PER_TICK + 3) {
            dirty.mark(&format!("s{i}"));
        }
        let first = dirty.due(&mut states, &db, &pass);
        assert_eq!(first.len(), REBUILDS_PER_TICK);
        let second = dirty.due(&mut states, &db, &pass);
        assert_eq!(second.len(), 3, "the rest rebuild on the next tick");
        assert!(first.iter().all(|s| !second.contains(s)));
    }
    /// REVIEW (part A): section 5 judges a non-committing owner by the key the BOOK pinned;
    /// `entry_for` also takes the first held `cp_roster` under `FirstHeld`, and `plan`
    /// keeps the `cp_roster` of every checkpoint that verifies as a base, eligible or not.
    /// A thief holding the owner master key mints a roster under a fresh recovery key and
    /// ships it in a backdated checkpoint: a replica with no book or co-member row for the
    /// owner then counts the thief's device and not the honest one.
    #[test]
    fn review_an_ineligible_checkpoints_forged_roster_never_picks_the_owners_key() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("view.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        let (owner, o_id, _) = keys(51);
        let (phone, phone_id, _) = keys(52);
        let (thief_dev, thief_id, _) = keys(53);
        let honest = Roster::genesis(&owner, &keys(54).0, &phone, 1_000);
        let forged = Roster::genesis(&owner, &keys(55).0, &thief_dev, 900);
        let mut s = ServerState::skeleton("legacy".into());
        // Held order: the backdated thief checkpoint's roster first, the honest settling's after.
        s.cp_rosters = Arc::new(vec![forged.clone(), honest.clone()]);
        let counts = |e: &ViewEntry, d: &str| e.auth.as_ref().is_some_and(|a| a.counts(d));
        let e = entry_for(&store, &db, &s, &o_id, &|_| Vec::new());
        assert!(!counts(&e, &thief_id) && e.key.is_none(), "with nothing pinned, no carried roster picks the key: {e:?}");
        // A co-member row pins the honest key; the forged roster never merges under it.
        let pinned = honest.clone();
        let e = entry_for(&store, &db, &s, &o_id, &|_| vec![pinned.clone()]);
        assert!(
            counts(&e, &phone_id) && !counts(&e, &thief_id),
            "the owner is judged by the forged key: phone counted {}, thief counted {}",
            counts(&e, &phone_id),
            counts(&e, &thief_id)
        );
        // Under the founding nonce's commitment a carried roster may pick its key.
        let rule = authority::KeyRule::Commit(authority::nonce_commitment(&authority::committing_nonce(&o_id, &honest.r_pub)).unwrap().to_string());
        let e = authority::judge_held(&o_id, &rule, &[], &[&forged, &honest]);
        assert!(counts(&e, &phone_id) && !counts(&e, &thief_id), "the committed key judges: {e:?}");
    }

    /// The same rule where `server_rosters` judges (asker places, digest prints): a
    /// carried roster never picks the key over a store with nothing pinned.
    #[test]
    fn server_rosters_never_lets_a_carried_roster_pick_the_owners_key() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("rows.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = MessageStore::open(&db, &pass).unwrap();
        let (owner, o_id, _) = keys(61);
        let (thief_dev, thief_id, _) = keys(63);
        let forged = Roster::genesis(&owner, &keys(65).0, &thief_dev, 900);
        let mut s = ServerState::skeleton("legacy-rows".into());
        s.cp_rosters = Arc::new(vec![forged]);
        let e = super::super::server_rosters::entry(&store, &db, &s, &o_id);
        assert!(e.auth.as_ref().is_none_or(|a| !a.counts(&thief_id)) && e.key.is_none(), "a carried roster picked the key: {e:?}");
    }
}
