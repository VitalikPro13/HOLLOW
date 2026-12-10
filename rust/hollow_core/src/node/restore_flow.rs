//! A fresh install restores the servers it owns after a phrase recovery
//! (DEVICE_PROOF_DESIGN section 8.4): which servers, whom it asks, how the witnesses are
//! judged, the chooser's snapshot and the settling the person's choice writes.

use std::collections::HashMap;

use super::types::{EventTx, ServerStates, WsCmdTx, WsRoomPeers};
use super::witness::{CpFacts, Seen, Stage, WitnessDesk};
use crate::crdt::operations::CrdtOp;
use crate::crdt::server_state::ServerState;
use crate::storage::messages::MessageStore;

/// How often the server list is checked for servers to restore.
const REGISTER_EVERY_MS: i64 = 5_000;
/// Answers a restore round waits for before it settles, at most this long.
const ROUND_WAIT_MS: i64 = 10_000;

fn done_key(server_id: &str, base: &str) -> String {
    format!("restore_done:{server_id}:{base}")
}

/// T and the time of our identity's current recovery, when the person answered the
/// recovery's question here.
fn recovery(store: &MessageStore, local_master: &str) -> Option<(String, i64, i64)> {
    let roster = store.load_roster(local_master).ok().flatten()?;
    let at = roster.recoveries.iter().map(|r| r.at_ms).max()?;
    let base = roster.base();
    let t = super::roster_book::recovery_lost_since(store, &base)?;
    Some((base, t, at))
}

/// `app_settings` prefix of a server we own that a lost-or-stolen removal could not
/// settle from our records (first held here at or after T): `lost_restore:{sid}` holds
/// T and the members our state named before the removal, whom the witness desk asks
/// (once the lost device stops counting, our own state may name nobody else). This
/// device's own row, never in a copy.
pub(crate) const LOST_RESTORE: &str = "lost_restore:";

#[derive(serde::Serialize, serde::Deserialize)]
struct LostRestore {
    t_ms: i64,
    #[serde(default)]
    members: Vec<String>,
}

fn lost_restore(store: &MessageStore, server_id: &str) -> Option<LostRestore> {
    serde_json::from_str(&store.load_setting(&format!("{LOST_RESTORE}{server_id}")).ok()??).ok()
}

/// Whether this device held `state` before `at`: a first fold or a stored op from before.
/// A device that did not holds no record of what the server decided before `at`, so it
/// never settles the server from its own records (HOL-SEC-216).
pub(crate) fn held_before(store: &MessageStore, state: &ServerState, at: i64) -> bool {
    state.first_folds.values().any(|f| (*f as i64) < at) || store.op_first_seen_ms(&state.server_id).is_some_and(|ms| (ms as i64) < at)
}

/// Whether a settling with the answered `t_ms` may stand on this device's records of
/// `state`. "Not sure" (0) names no moment: each server's T is then the oldest restore
/// point held here (`ServerState::lost_t`), which our records hold by definition.
pub(crate) fn records_reach_t(store: &MessageStore, state: &ServerState, t_ms: i64) -> bool {
    t_ms <= 0 || held_before(store, state, t_ms)
}

/// Of a recovery answered with `t_ms` and signed at `at`, whether this device settles
/// `state` from its records (else a server we own restores from witnesses, `register`):
/// held before T; for "not sure", held before the recovery itself (DEVICE_PROOF_DESIGN
/// 8.1: a fresh install, holding no restore point, gets the chooser).
fn recovery_settles_here(store: &MessageStore, state: &ServerState, t_ms: i64, at: i64) -> bool {
    held_before(store, state, if t_ms > 0 { t_ms } else { at })
}

/// Section 8.1: a phrase recovery treats every device it drops as lost or stolen since
/// its T. Of the servers this device held before the recovery (the rest restore from
/// witnesses, `register`), the views from before the drop, to settle them (section
/// 8.3), and T; None when no recovery recorded its T.
pub(crate) fn held_before_recovery(
    server_states: &ServerStates,
    store: &MessageStore,
    local_master: &str,
    dropped: &[String],
) -> Option<(HashMap<String, std::sync::Arc<crate::crdt::authority::AuthorityView>>, u64)> {
    let (_, t_ms, at) = recovery(store, local_master)?;
    let views = server_states
        .iter()
        .filter(|(_, s)| recovery_settles_here(store, s, t_ms, at))
        .map(|(sid, s)| (sid.clone(), s.view_counting(local_master, dropped)))
        .collect();
    Some((views, t_ms.max(0) as u64))
}

/// Note that `state`, a server we own, restores from witnesses since `t_ms`: a lost
/// removal found no record of it here from before T. The older T wins.
pub(crate) fn note_lost_restore(store: &MessageStore, state: &ServerState, local_master: &str, t_ms: i64) {
    if lost_restore(store, &state.server_id).is_some_and(|held| held.t_ms <= t_ms) {
        return;
    }
    let members = state.members.keys().filter(|m| m.as_str() != local_master).take(super::union_list::MAX_ASKED).cloned().collect();
    if let Ok(json) = serde_json::to_string(&LostRestore { t_ms, members }) {
        let _ = store.save_setting(&format!("{LOST_RESTORE}{}", state.server_id), &json);
    }
}

/// `app_settings` prefix of what a restart keeps of a restore (`WitnessDesk::kept`):
/// members answer one asking device once per 10 minutes, so answers held only in RAM
/// would leave a restarted restore at "Checking" that long. This device's own rows, never
/// in a copy; deleted when the restore settles or no longer stands.
pub(crate) const KEPT_WITNESSES: &str = "restore_witness:";
/// One held content of a restore per row, `{KEPT_CONTENT}{sid}:{content id}`, written once.
pub(crate) const KEPT_CONTENT: &str = "restore_witness_cp:";
/// One kept record of a restore per row, `{KEPT_RECORD}{sid}:{record id}` = its content
/// ids, written once.
pub(crate) const KEPT_RECORD: &str = "restore_witness_rec:";
/// A kept answers row past this is read as stale (answers and asks stay far below it).
const KEPT_ROW_MAX: usize = 16 * 1024 * 1024;
/// A kept content row past this (one checkpoint op as the wire carries it) is not kept.
const KEPT_CONTENT_MAX: usize = super::sync_ext::MAX_BASE_OP_BYTES;
/// A kept record row past this (its most ids as JSON) is not kept.
const KEPT_RECORD_MAX: usize = crate::crdt::record::RECORD_OPS_MAX * 67 + 2;

fn row_key(prefix: &str, server_id: &str, id: &str) -> String {
    format!("{prefix}{server_id}:{id}")
}

fn content_key(server_id: &str, cp: &str) -> String {
    row_key(KEPT_CONTENT, server_id, cp)
}

/// The rows of one kind (`prefix`) of `server_id`: (key, id, value length).
fn kept_rows(store: &MessageStore, prefix: &str, server_id: &str) -> Vec<(String, String, usize)> {
    let prefix = format!("{prefix}{server_id}:");
    let rows = store.setting_sizes_with_prefix(&prefix).unwrap_or_default();
    rows.into_iter()
        .filter_map(|(key, len)| {
            let id = key.strip_prefix(&prefix).filter(|id| crate::crdt::record::hex64(id))?.to_string();
            Some((key, id, len))
        })
        .collect()
}

/// Delete everything kept of `server_id`'s restore.
pub(crate) fn forget_kept(store: &MessageStore, server_id: &str) {
    let _ = store.delete_setting(&format!("{KEPT_WITNESSES}{server_id}"));
    for prefix in [KEPT_CONTENT, KEPT_RECORD] {
        for (key, _, _) in kept_rows(store, prefix, server_id) {
            let _ = store.delete_setting(&key);
        }
    }
}

/// Write what changed of `server_id`'s restore: each newly held content and kept record
/// once in its own row, rows of those no longer held deleted, the answers row when it
/// changed.
pub(crate) fn keep_witnesses(desk: &mut WitnessDesk, store: &MessageStore, server_id: &str) {
    keep_witnesses_within(desk, store, server_id, KEPT_CONTENT_MAX, KEPT_RECORD_MAX);
}

fn keep_witnesses_within(desk: &mut WitnessDesk, store: &MessageStore, server_id: &str, content_max: usize, record_max: usize) {
    let (fresh, gone) = desk.take_content_changes(server_id);
    for (cp, op) in fresh {
        if let Ok(json) = serde_json::to_string(op)
            && json.len() <= content_max
        {
            let _ = store.save_setting(&content_key(server_id, &cp), &json);
        }
    }
    for cp in gone {
        let _ = store.delete_setting(&content_key(server_id, &cp));
    }
    let (fresh, gone) = desk.take_record_changes(server_id);
    for (rec, ids) in fresh {
        if let Ok(json) = serde_json::to_string(ids)
            && json.len() <= record_max
        {
            let _ = store.save_setting(&row_key(KEPT_RECORD, server_id, &rec), &json);
        }
    }
    for rec in gone {
        let _ = store.delete_setting(&row_key(KEPT_RECORD, server_id, &rec));
    }
    if !desk.take_dirty(server_id) {
        return;
    }
    let Some(kept) = desk.kept(server_id) else {
        forget_kept(store, server_id);
        return;
    };
    if let Ok(json) = serde_json::to_string(&kept) {
        let _ = store.save_setting(&format!("{KEPT_WITNESSES}{server_id}"), &json);
    }
}

/// Once per process, after the first registration: each kept restore the desk still
/// runs from the same T is taken back (every answer checked again, each content checked
/// against our replica in `server_states`, `restore_kept`), with at most
/// [`super::witness::CONTENTS_MAX`] content rows within
/// [`super::witness::CONTENT_BYTES_MAX`] and as many record rows, each size read before
/// its value; the rest go.
pub(crate) fn load_kept_witnesses(desk: &mut WitnessDesk, store: &MessageStore, server_states: &ServerStates, device_id: &str, now_ms: i64) {
    load_kept_within(desk, store, server_states, device_id, now_ms, KEPT_ROW_MAX, KEPT_CONTENT_MAX);
}

fn load_kept_within(desk: &mut WitnessDesk, store: &MessageStore, server_states: &ServerStates, device_id: &str, now_ms: i64, row_max: usize, content_max: usize) {
    let mut live = std::collections::HashSet::new();
    for (key, len) in store.setting_sizes_with_prefix(KEPT_WITNESSES).unwrap_or_default() {
        let Some(sid) = key.strip_prefix(KEPT_WITNESSES) else { continue };
        let kept = (len <= row_max)
            .then(|| store.load_setting(&key).ok().flatten())
            .flatten()
            .and_then(|j| serde_json::from_str::<super::witness::KeptRestore>(&j).ok())
            .filter(|k| desk.is_restoring(sid) && desk.t_ms(sid) == Some(k.t_ms()));
        let Some(kept) = kept else {
            forget_kept(store, sid);
            continue;
        };
        let (mut contents, mut bytes) = (Vec::new(), 0usize);
        for (ckey, cp, clen) in kept_rows(store, KEPT_CONTENT, sid) {
            let fits = clen <= content_max && contents.len() < super::witness::CONTENTS_MAX && bytes.saturating_add(clen) <= super::witness::CONTENT_BYTES_MAX;
            match fits.then(|| store.load_setting(&ckey).ok().flatten()).flatten().and_then(|j| super::sync_ext::read_base_op(&j)) {
                Some(op) => {
                    bytes += clen;
                    contents.push((cp, op));
                }
                None => {
                    let _ = store.delete_setting(&ckey);
                }
            }
        }
        let mut records = Vec::new();
        for (rkey, rec, rlen) in kept_rows(store, KEPT_RECORD, sid) {
            let fits = rlen <= KEPT_RECORD_MAX && records.len() < super::witness::CONTENTS_MAX;
            let ids = fits
                .then(|| store.load_setting(&rkey).ok().flatten())
                .flatten()
                .and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok())
                .filter(|ids| crate::crdt::record::ids_shape(ids) && crate::crdt::record::record_id(sid, ids) == rec);
            match ids {
                Some(ids) => records.push((rec, ids)),
                None => {
                    let _ = store.delete_setting(&rkey);
                }
            }
        }
        if desk.restore_kept(sid, device_id, kept, records, contents, server_states.get(sid), now_ms) {
            live.insert(sid.to_string());
        } else {
            forget_kept(store, sid);
        }
    }
    for prefix in [KEPT_CONTENT, KEPT_RECORD] {
        for (key, _) in store.setting_sizes_with_prefix(prefix).unwrap_or_default() {
            let sid = key.strip_prefix(prefix).and_then(|rest| rest.rsplit_once(':')).map(|(sid, _)| sid);
            if !sid.is_some_and(|sid| live.contains(sid)) {
                let _ = store.delete_setting(&key);
            }
        }
    }
}

/// Mark for restore every server we own that this device first held at or after the T
/// of our current recovery or of a lost removal (it holds no record from before, so
/// section 8.3 cannot settle it here) and has not settled yet.
pub(crate) fn register(desk: &mut WitnessDesk, server_states: &ServerStates, store: &MessageStore, local_master: &str) {
    let ours = |sid: &str, state: &ServerState| {
        state.anchor_owner().as_deref() == Some(local_master) && !super::conference::is_conference_sid(sid) && !state.is_deleted()
    };
    if let Some((base, t_ms, at)) = recovery(store, local_master) {
        for (sid, state) in server_states {
            if !ours(sid, state) || recovery_settles_here(store, state, t_ms, at) || store.load_setting(&done_key(sid, &base)).ok().flatten().is_some() {
                continue;
            }
            desk.recover(sid, t_ms);
        }
    }
    for (key, _) in store.load_settings_with_prefix(LOST_RESTORE).unwrap_or_default() {
        let Some(sid) = key.strip_prefix(LOST_RESTORE) else { continue };
        let (Some(row), Some(state)) = (lost_restore(store, sid), server_states.get(sid)) else { continue };
        if ours(sid, state) && !records_reach_t(store, state, row.t_ms) {
            desk.recover(sid, row.t_ms);
        }
    }
}

/// The contents the witnesses named that check as bases of the server: signed by our
/// identity with a device proof, at most [`super::witness::CONTENTS_MAX`] and
/// [`super::witness::CONTENT_BYTES_MAX`] in step 2's order, so every content an asked
/// identity is charged with is checked (HOL-SEC-288). A held content was checked when it
/// was held and is checked again only when the anchor owner changed. A record that checked
/// (`records`, `record_check`) is a point too (HOL-SEC-230 part B): its line is the other
/// records it holds every op of. A record and a checkpoint are never on one line.
fn checked_contents(
    state: &ServerState,
    seen: &[Seen],
    contents: &HashMap<String, &super::witness::Held>,
    records: &HashMap<String, (CpFacts, RecordIds)>,
    contact: &dyn Fn(&str) -> bool,
    me: &str,
) -> HashMap<String, CpFacts> {
    let mut facts = HashMap::new();
    let mut bytes = 0usize;
    let mut sets: Vec<(String, RecordIds)> = Vec::new();
    for cp in super::witness::content_order(seen, contact) {
        if facts.len() >= 2 * super::witness::CONTENTS_MAX {
            break;
        }
        if let Some((f, ids)) = records.get(&cp) {
            facts.insert(cp.clone(), f.clone());
            sets.push((cp, ids.clone()));
            continue;
        }
        let Some(held) = contents.get(&cp).copied() else { continue };
        let op = &held.op;
        if op.author != me {
            continue;
        }
        let size = held.bytes;
        if bytes.saturating_add(size) > super::witness::CONTENT_BYTES_MAX {
            continue;
        }
        let checked = if let Some(f) = held.facts.as_ref().filter(|_| held.owner == state.anchor_owner()) {
            Some(f.clone())
        } else {
            state.base_of_content(op).filter(|b| hex::encode(b.hash) == cp).map(|b| CpFacts::of(&b))
        };
        if let Some(f) = checked {
            bytes += size;
            facts.insert(cp, f);
        }
    }
    let sets: Vec<(String, &std::collections::BTreeSet<[u8; 32]>)> = sets.iter().map(|(x, ids)| (x.clone(), &**ids)).collect();
    for (x, line) in crate::crdt::record::record_lineage(&sets) {
        if let Some(f) = facts.get_mut(&x) {
            f.lineage = std::sync::Arc::new(line);
        }
    }
    facts
}

type RecordIds = std::sync::Arc<std::collections::BTreeSet<[u8; 32]>>;

/// Records verified and folded per tick at most. Such a check costs about one fold of our
/// whole replica (`record_members`) whatever the record's length, so a tick runs at most
/// this many on the event loop (HOL-SEC-288 review 4); a record listing an op we do not
/// hold costs only its lookups and never waits. The rest are judged by their last check
/// meanwhile, and a restore never leaves its wait while one was never checked
/// (`WitnessDesk::stage`).
const RECORD_FOLDS_PER_TICK: usize = 1;
/// Identities the checked contents name, passed on for asks (the smallest ids of those
/// still worth an ask; at most [`super::union_list::MAX_ASKED`] are ever asked).
const NAMED_MAX: usize = 2 * super::union_list::MAX_ASKED + 1;

/// What a record check reads of our replica: a check stands until it changes.
fn state_stamp(state: &ServerState) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (state.op_log.len(), state.stored.len(), state.held_ops().count()).hash(&mut h);
    state.op_log.last().map(CrdtOp::content_hash).hash(&mut h);
    state.base.as_ref().map(|b| b.hash).hash(&mut h);
    (std::sync::Arc::as_ptr(&state.authority) as usize).hash(&mut h);
    state.anchor_owner().hash(&mut h);
    h.finish()
}

/// One tick's record checks: the folds left, the held-op index every lookup shares (built
/// once, when a check runs), and the trial copy the folds run on.
struct RecordTick<'a> {
    folds: usize,
    index: Option<HashMap<String, &'a CrdtOp>>,
    trial: Option<ServerState>,
}

impl RecordTick<'_> {
    fn new(folds: usize) -> Self {
        Self { folds, index: None, trial: None }
    }
}

/// Check kept record `rec` (`ids`) against `state` when its last check is older than
/// `stamp` and, for a record whose every op we hold, a fold is left this tick; else its
/// last check, or `None` (waits).
#[allow(clippy::too_many_arguments)]
fn record_check<'a>(
    desk: &mut WitnessDesk,
    state: &'a ServerState,
    tick: &mut RecordTick<'a>,
    rec: &str,
    ids: &[String],
    stamp: u64,
    now_ms: i64,
) -> Option<super::witness::RecordVerdict> {
    use super::witness::RecordVerdict as V;
    let last = desk.record_check(&state.server_id, rec).cloned();
    if last.as_ref().is_some_and(|c| c.stamp == stamp) {
        return last.map(|c| c.verdict);
    }
    let held = tick.index.get_or_insert_with(|| state.held_index());
    if ids.iter().all(|id| held.contains_key(id)) {
        if tick.folds == 0 {
            return last.map(|c| c.verdict);
        }
        tick.folds -= 1;
    }
    let verdict = match state.record_ops_in(ids, held) {
        Ok(ops) => match ops.iter().map(|o| o.hlc.clone()).max() {
            Some(hlc) => {
                let set: std::collections::BTreeSet<[u8; 32]> = ops.iter().map(CrdtOp::content_hash).collect();
                let members = tick.trial.get_or_insert_with(|| state.clone()).record_members(&set);
                let f = CpFacts { generation: set.len() as u64, hlc, lineage: Default::default(), members: std::sync::Arc::new(members) };
                V::Facts(f, std::sync::Arc::new(set))
            }
            None => V::Void,
        },
        Err(crate::crdt::record::RecordCheck::Void) => V::Void,
        Err(crate::crdt::record::RecordCheck::NotHeld) => V::NotHeld,
    };
    desk.note_record_check(&state.server_id, rec, super::witness::RecordChecked { stamp, at_ms: now_ms, verdict: verdict.clone() });
    Some(verdict)
}

/// The [`NAMED_MAX`] smallest member identities the checked contents name that are
/// `wanted` (online, not counted yet), sorted, without collecting every member a large
/// state lists. Filtered before the cut, so names nobody can ask never crowd out one we can.
fn first_named(facts: &HashMap<String, CpFacts>, wanted: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut named: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for m in facts.values().flat_map(|f| f.members.iter()) {
        if (named.len() < NAMED_MAX || named.last().is_some_and(|l| m.as_str() < *l)) && !named.contains(m.as_str()) && wanted(m) {
            named.insert(m);
            if named.len() > NAMED_MAX {
                named.pop_last();
            }
        }
    }
    named.into_iter().map(str::to_string).collect()
}

/// The verdict of every kept record a taken witness names, checking those whose last
/// check is older than `stamp`, at most `folds` of them folded: never checked first (the
/// fewest ids first), then the oldest check.
fn check_records(desk: &mut WitnessDesk, state: &ServerState, stamp: u64, folds: usize, now_ms: i64) -> HashMap<String, super::witness::RecordVerdict> {
    let sid = &state.server_id;
    let mut recs: Vec<(String, Vec<String>)> = Vec::new();
    for t in desk.taken(sid) {
        if !t.witness.rec.is_empty()
            && !recs.iter().any(|(r, _)| *r == t.witness.rec)
            && let Some(ids) = desk.record_ids(sid, &t.witness.rec)
        {
            recs.push((t.witness.rec.clone(), ids.to_vec()));
        }
    }
    recs.sort_by_key(|(r, ids)| match desk.record_check(sid, r) {
        None => (0, ids.len(), 0),
        Some(c) if c.stamp != stamp => (1, 0, c.at_ms),
        Some(_) => (2, 0, 0),
    });
    let mut tick = RecordTick::new(folds);
    let mut verdicts = HashMap::new();
    for (rec, ids) in recs {
        if let Some(v) = record_check(desk, state, &mut tick, &rec, &ids, stamp, now_ms) {
            verdicts.insert(rec, v);
        }
    }
    verdicts
}

/// The taken witnesses of `sid` as judging reads them, each placed (`place`) at its
/// identity, ours left out. A record names a point once every op it lists is held here and
/// checks; one that fails a check names none; one still syncing or never checked counts for
/// NOTHING, whether or not the wait still holds for it.
fn seen_of(
    desk: &WitnessDesk,
    sid: &str,
    verdicts: &HashMap<String, super::witness::RecordVerdict>,
    place: &dyn Fn(&str) -> Option<String>,
    me: &str,
) -> Vec<Seen> {
    use super::witness::RecordVerdict as V;
    let mut seen = Vec::new();
    for super::witness::Taken { witness: w, received_ms: at, .. } in desk.taken(sid) {
        let Some(identity) = place(&w.by) else { continue };
        if identity == me {
            continue;
        }
        let cp = if w.rec.is_empty() {
            w.cp.clone()
        } else {
            match verdicts.get(&w.rec) {
                Some(V::Facts(..)) => w.rec.clone(),
                Some(V::Void) => String::new(),
                Some(V::NotHeld) | None => continue,
            }
        };
        seen.push(Seen { identity, cp, folded_age_ms: w.folded_age_ms, received_ms: *at });
    }
    seen
}

/// Judge `server_id` again over what arrived (steps 1 to 6) and return the identities
/// the checked contents name that are `online`, for the next asks.
#[allow(clippy::too_many_arguments)]
fn rejudge(
    desk: &mut WitnessDesk,
    state: &ServerState,
    store: &MessageStore,
    db_path: &str,
    contacts: &std::collections::HashSet<String>,
    online: &dyn Fn(&str) -> bool,
    me: &str,
    now_ms: i64,
) -> Vec<String> {
    use super::witness::RecordVerdict as V;
    let sid = state.server_id.clone();
    let verdicts = check_records(desk, state, state_stamp(state), RECORD_FOLDS_PER_TICK, now_ms);
    let seen = seen_of(desk, &sid, &verdicts, &|by| super::server_rosters::place(store, db_path, state, by), me);
    let records: HashMap<String, (CpFacts, RecordIds)> = verdicts
        .into_iter()
        .filter_map(|(r, v)| match v {
            V::Facts(f, ids) => Some((r, (f, ids))),
            _ => None,
        })
        .collect();
    // One copy per content id, whichever taken witness carried it (an answer that changes
    // or stops counting never takes a point's content with it).
    let held = desk.held(&sid);
    let facts = checked_contents(state, &seen, &held, &records, &|m| contacts.contains(m), me);
    let checked = held.keys().filter(|cp| facts.contains_key(*cp)).cloned().collect();
    let judged = super::witness::judge(&seen, &facts, &|m| desk.listed(&sid, m));
    let named = first_named(&facts, &|m| online(m) && !judged.counted.contains(m));
    desk.update(&sid, judged, now_ms);
    desk.keep_contents(&sid, checked);
    named
}

/// One step of every restore: register, judge, ask, and settle a choice whose round ended.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tick(
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    server_states: &mut ServerStates,
    frame_budget: &mut super::frame_budget::FrameBudget,
    mls: &mut Option<crate::crypto::MlsManager>,
    gossip_overlays: &mut super::types::GossipOverlays,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    event_tx: &EventTx,
    local_master: &str,
    device: &crate::identity::native_identity::NativeKeypair,
    crypto_store: &crate::crypto::CryptoStore,
    crdt_store: &super::crdt_store::CrdtStore,
    db_path: &str,
    db_passphrase: &str,
) {
    let now_ms = super::types::now_ms();
    crdt_resync.witness.set_identity(local_master);
    if crdt_resync.witness.has_deferred() {
        answer_deferred(crdt_resync, server_states, frame_budget, ws_cmd_tx, device, db_path, db_passphrase, now_ms);
    }
    let due = crdt_resync.witness.register_due(now_ms, REGISTER_EVERY_MS) && !register_held(&device.peer_id());
    if !due && crdt_resync.witness.all().is_empty() {
        return;
    }
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let device_id = device.peer_id();
    if due {
        register(&mut crdt_resync.witness, server_states, &store, local_master);
        if crdt_resync.witness.kept_due() {
            load_kept_witnesses(&mut crdt_resync.witness, &store, server_states, &device_id, now_ms);
        }
    }
    let restoring = crdt_resync.witness.restoring();
    if restoring.is_empty() {
        publish(&crdt_resync.witness, &store, &device_id, now_ms);
        return;
    }
    let contacts = super::union_list::contacts(&store);
    // Identities with a device online now, read once for every restore's named asks.
    let online: std::collections::HashSet<String> = ws_room_peers.values().flatten().map(|p| super::resolver::resolve(p)).collect();
    for sid in restoring {
        let Some(state) = server_states.get(&sid) else { continue };
        // A lost removal's restore may know no member to ask: the members our state
        // named before the removal, and those it names now, are one source like a join
        // answer.
        if crdt_resync.union.sources(&sid, &|m| contacts.contains(m), local_master).is_empty() {
            let before = lost_restore(&store, &sid).map(|r| r.members).unwrap_or_default();
            crdt_resync.union.state_named(&sid, before.into_iter().chain(state.members.keys().cloned()), &|m| contacts.contains(m));
            let members = crdt_resync.union.sources(&sid, &|m| contacts.contains(m), local_master);
            crdt_resync.witness.note_members(&sid, members);
        }
        let named = rejudge(&mut crdt_resync.witness, state, &store, db_path, &contacts, &|m| online.contains(m), local_master, now_ms);
        keep_witnesses(&mut crdt_resync.witness, &store, &sid);
        if let Some((choice, started, round_at)) = crdt_resync.witness.chosen_round(&sid) {
            let heard = crdt_resync.op_sync.ended_since(&sid, round_at).iter().filter(|d| !super::resolver::same_identity(d, local_master)).count();
            if heard >= super::retire_round::IDENTITIES || now_ms.saturating_sub(started) >= ROUND_WAIT_MS {
                settle(
                    crdt_resync, server_states, mls, gossip_overlays, ws_cmd_tx, ws_room_peers, event_tx, &store, local_master, device,
                    crypto_store, crdt_store, db_path, db_passphrase, &sid, choice,
                );
            }
            continue;
        }
        // Online devices of the identity, a single-device friend's own id included.
        let devices_of = |m: &str| -> Vec<String> {
            let mut ds = super::crypto_handler::online_devices_for(ws_room_peers, m);
            ds.sort();
            ds
        };
        let asks = crdt_resync.witness.due_asks(&sid, &named, &devices_of, local_master, &device_id, now_ms);
        for (to, ask) in asks {
            let msg = crdt_resync.witness_ask(state, &to, ask);
            super::frame_budget::pace_carried(frame_budget, ws_cmd_tx, &device_id, &to, &msg);
        }
    }
    publish(&crdt_resync.witness, &store, &device_id, now_ms);
}

/// The witness asks our fold could not answer when heard (`WitnessDesk::answer`), now
/// that this tick's rebuilds ran: each answered alone, beside no ops, or held again.
#[allow(clippy::too_many_arguments)]
fn answer_deferred(
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    server_states: &ServerStates,
    frame_budget: &mut super::frame_budget::FrameBudget,
    ws_cmd_tx: &WsCmdTx,
    device: &crate::identity::native_identity::NativeKeypair,
    db_path: &str,
    db_passphrase: &str,
    now_ms: i64,
) {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let device_id = device.peer_id();
    for d in crdt_resync.witness.take_deferred() {
        let Some(state) = server_states.get(&d.server) else { continue };
        let co = |m: &str| super::server_rosters::co_member_rosters(&store, &state.server_id, m);
        let view = super::authority_view::view_for(&store, db_path, state, &co);
        let Some((witness, cp, ids)) = crdt_resync.witness.answer_heard(&store, state, &view, &d.ask, &d.asker, device, d.heard_ms, now_ms) else { continue };
        let x = super::sync_ext::ReplyExt {
            witness: Some(witness),
            witness_cp: cp.and_then(|op| serde_json::to_string(&op).ok()),
            witness_rec: ids,
            ..Default::default()
        };
        let msg = crate::node::types::HavenMessage::SyncResponse { server_id: d.server.clone(), ops_json: "[]".into(), nonce: None, page: None, digest: None, x: x.boxed() };
        super::frame_budget::pace_carried(frame_budget, ws_cmd_tx, &device_id, &d.asker, &msg);
    }
}

/// The person chose for `server_id` (`None` = "I don't know"): the round that fetches
/// what members hold above the chosen point, against the witnesses' devices.
#[allow(clippy::too_many_arguments)]
pub(crate) fn choose(
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    server_states: &ServerStates,
    frame_budget: &mut super::frame_budget::FrameBudget,
    ws_cmd_tx: &WsCmdTx,
    local_master: &str,
    device_peer_id: &str,
    server_id: &str,
    cp: Option<String>,
    db_path: &str,
    db_passphrase: &str,
) -> Result<(), String> {
    let state = server_states.get(server_id).ok_or("This server is not being restored.")?;
    crdt_resync.witness.choose(server_id, cp.clone(), super::types::now_ms())?;
    let base = match &cp {
        Some(cp) => crdt_resync.witness.content(server_id, cp),
        None => state.rollback_base(local_master),
    };
    let store = MessageStore::lease(db_path, db_passphrase)?;
    let place = |d: &str| super::server_rosters::place(&store, db_path, state, d);
    for to in crdt_resync.witness.round_devices(server_id, &place) {
        let ask = match &base {
            Some(b) => crdt_resync.sync_ask_on_base(state, &to, None, b, Default::default()),
            None => crdt_resync.sync_ask(state, &to, None, None),
        };
        super::frame_budget::pace_carried(frame_budget, ws_cmd_tx, device_peer_id, &to, &ask);
    }
    publish(&crdt_resync.witness, &store, device_peer_id, super::types::now_ms());
    Ok(())
}

/// The devices of ours whose ops or checkpoints the server holds and our view no longer
/// counts: what the settling drops.
fn dropped_devices(state: &ServerState, x: Option<&CrdtOp>, me: &str) -> Vec<String> {
    let mut out: Vec<String> = state
        .op_log
        .iter()
        .chain(state.stored.iter().map(|(o, _)| o))
        .chain(x)
        .filter(|o| o.author == me)
        .filter_map(|o| o.proven_device())
        .filter(|d| !state.authority.counts(me, d))
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

#[allow(clippy::too_many_arguments)]
fn settle(
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    server_states: &mut ServerStates,
    mls: &mut Option<crate::crypto::MlsManager>,
    gossip_overlays: &mut super::types::GossipOverlays,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    event_tx: &EventTx,
    store: &MessageStore,
    local_master: &str,
    device: &crate::identity::native_identity::NativeKeypair,
    crypto_store: &crate::crypto::CryptoStore,
    crdt_store: &super::crdt_store::CrdtStore,
    db_path: &str,
    db_passphrase: &str,
    server_id: &str,
    choice: Option<String>,
) {
    let desk = &mut crdt_resync.witness;
    let x = choice.as_ref().and_then(|cp| desk.content(server_id, cp));
    let (Some(state), Some(t_ms), Some(roster)) =
        (server_states.get_mut(server_id), desk.t_ms(server_id), store.load_roster(local_master).ok().flatten())
    else {
        return;
    };
    let record = choice.as_ref().and_then(|cp| desk.record_ids(server_id, cp)).map(|ids| {
        ids.iter().filter_map(|i| <[u8; 32]>::try_from(hex::decode(i).ok()?.as_slice()).ok()).collect::<std::collections::BTreeSet<[u8; 32]>>()
    });
    let on = match (&x, record) {
        (Some(x), _) => crate::crdt::settle::SettleOn::Witnessed(Box::new(x.clone())),
        (None, Some(ids)) => crate::crdt::settle::SettleOn::Record(ids),
        (None, None) if choice.is_some() => {
            desk.unchoose(server_id);
            return;
        }
        (None, None) => crate::crdt::settle::SettleOn::Rollback,
    };
    let dropped = dropped_devices(state, x.as_ref(), local_master);
    let seen = store.op_seen_ms(server_id).unwrap_or_default();
    let keys_after_ms = super::roster_book::keys_after_ms(store, &roster, &dropped);
    let s = crate::crdt::settle::Settling { before: state.authority.clone(), dropped: &dropped, t_ms: t_ms.max(0) as u64, seen: &seen, roster, home: super::ws_client::relay_home(), keys_after_ms };
    let counted = super::floor::counted_members(state);
    let members_before = super::settled_out::members_of_hold(state);
    let Some((ops, ingested)) = state.author_settling_on(local_master, &s, device, &on) else {
        hollow_log!("[HOLLOW-CRDT] Could not write the restore of {server_id}: choose again");
        desk.unchoose(server_id);
        return;
    };
    for i in &ingested {
        crdt_store.persist(i.delta(server_id));
    }
    crdt_store.save_state_snapshot(server_id.to_string(), state);
    // Members may have dropped X, and a settling needs its parent held.
    for op in x.iter().chain(ops.iter()) {
        super::sync_handler::broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_master, server_id, op, crypto_store);
    }
    desk.finish(server_id);
    forget_kept(store, server_id);
    // HOL-SEC-286: the members this settling drops hear it from us.
    crdt_resync.settled.after_settling(server_id, &members_before, state, device, &|m| super::settled_out::roster_devices(store, m));
    let back = super::floor::settled_newcomers(&counted, state, local_master);
    crdt_resync.floor.note_settled(server_id, back, x.iter().chain(ops.iter()).cloned().collect(), std::time::Instant::now());
    if let Some((base, _, _)) = recovery(store, local_master) {
        let _ = store.save_setting(&done_key(server_id, &base), "1");
    }
    let _ = store.delete_setting(&format!("{LOST_RESTORE}{server_id}"));
    let _ = event_tx.try_send(super::types::NetworkEvent::ServerUpdated { server_id: server_id.to_string() });
    hollow_log!("[HOLLOW-CRDT] Restored {server_id} from members' witnesses ({})", if choice.is_some() { "a named point" } else { "rolled back" });
    // Until now our fold seated no member, so their profiles were dropped on arrival and
    // nothing announces again to a device already met.
    let room: Vec<String> = ws_room_peers.get(server_id).map(|p| p.iter().cloned().collect()).unwrap_or_default();
    let members = state.members.keys().cloned().collect();
    let seated = mls.as_ref().map(|m| super::keyx_reach::seated_in(m, server_states, server_id).into_iter().collect()).unwrap_or_default();
    let among = super::name_asks::Among::Server { id: server_id.to_string(), members, seated };
    super::name_asks::ask_in_background(ws_cmd_tx, db_path, db_passphrase, room, among, local_master, &device.peer_id());
}

/// The chooser's view of every restore (appendix A), for `api::device_proof`.
#[derive(Debug, Clone)]
pub(crate) struct RestoreSnap {
    pub(crate) server_id: String,
    pub(crate) stage: Stage,
    pub(crate) pick: Option<PointSnap>,
    pub(crate) points: Vec<PointSnap>,
}

#[derive(Debug, Clone)]
pub(crate) struct PointSnap {
    pub(crate) cp: String,
    pub(crate) date_ms: Option<i64>,
    pub(crate) named_by: Vec<String>,
    pub(crate) named_by_names: Vec<Option<String>>,
}

/// Per local device: one node per process in the app, several in the harness.
static SNAPSHOT: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Vec<RestoreSnap>>>> = std::sync::LazyLock::new(Default::default);

fn publish(desk: &WitnessDesk, store: &MessageStore, device_id: &str, now_ms: i64) {
    let name = |m: &str| store.load_signed_card(m).map(|c| c.display_name).filter(|n| !n.is_empty());
    let point = |p: &super::witness::Point| PointSnap {
        cp: p.cp.clone(),
        date_ms: p.date_ms,
        named_by: p.named_by.clone(),
        named_by_names: p.named_by.iter().map(|m| name(m)).collect(),
    };
    let mut snaps: Vec<RestoreSnap> = desk
        .all()
        .into_iter()
        .filter_map(|sid| {
            let stage = desk.stage(&sid, now_ms)?;
            let judged = desk.judged(&sid)?;
            let points: Vec<PointSnap> = judged.points.iter().map(point).collect();
            let pick = judged.pick.as_ref().and_then(|cp| points.iter().find(|p| &p.cp == cp).cloned());
            Some(RestoreSnap { server_id: sid, stage, pick, points })
        })
        .collect();
    snaps.sort_by(|a, b| a.server_id.cmp(&b.server_id));
    let mut all = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    if snaps.is_empty() {
        all.remove(device_id);
    } else {
        all.insert(device_id.to_string(), snaps);
    }
}

/// Every restore as the running node last judged it.
pub(crate) fn snapshot() -> Vec<RestoreSnap> {
    SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()).values().flatten().cloned().collect()
}

#[cfg(test)]
static REGISTER_HELD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Harness: `device` registers no witness restore while `on` (a register tick that
/// comes late, past several batch ticks).
#[cfg(test)]
pub(crate) fn hold_register_for_test(device: &str, on: bool) {
    let mut held = REGISTER_HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.retain(|d| d != device);
    if on {
        held.push(device.to_string());
    }
}

#[cfg(test)]
fn register_held(device: &str) -> bool {
    REGISTER_HELD.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|d| d == device)
}

#[cfg(not(test))]
#[inline(always)]
fn register_held(_device: &str) -> bool {
    false
}

/// [`snapshot`] of one local device (the harness runs several nodes).
#[cfg(test)]
pub(crate) fn snapshot_of(device_id: &str) -> Vec<RestoreSnap> {
    SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()).get(device_id).cloned().unwrap_or_default()
}

/// Harness: drop what a stopped node of `device_id` published. A real restart is a new
/// process; the harness's keeps this table, so the old node's stage would read as the new one's.
#[cfg(test)]
pub(crate) fn forget_for_test(device_id: &str) {
    SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()).remove(device_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::identity::roster::Roster;

    /// A restore's witnesses survive a restart: the answers in one small row, each held
    /// content once in its own row. Taken back while the server restores from the same T;
    /// every row goes once the restore no longer stands there (another T, no restore) or
    /// does not read, and content rows of no kept restore go too.
    #[test]
    fn kept_witnesses_survive_a_restart_and_a_stale_row_goes() {
        use super::super::witness::tests::{desk_with_a_taken_witness, TakenWorld, KEPT_T};
        let store = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let TakenWorld { mut desk, sid, us, owner, w, state, .. } = desk_with_a_taken_witness();
        let states: ServerStates = [(sid.clone(), state)].into();
        let (key, ckey) = (format!("{KEPT_WITNESSES}{sid}"), content_key(&sid, &w.cp));
        let row = |k: &str| store.load_setting(k).unwrap();
        keep_witnesses(&mut desk, &store, &sid);
        assert!(row(&key).is_some(), "the taken witness was not kept");
        assert!(row(&ckey).is_some_and(|j| super::super::sync_ext::read_base_op(&j).is_some()), "its content was not kept in its own row");
        assert!(!row(&key).unwrap().contains("ServerCheckpoint"), "the answers row carries the content");
        let now = super::super::types::now_ms();
        let restoring = |t: i64| {
            let mut d = WitnessDesk::default();
            d.set_identity(&owner);
            d.recover(&sid, t);
            d
        };
        let keep_again = |desk: &mut WitnessDesk| {
            desk.mark_unwritten_for_test(&sid);
            keep_witnesses(desk, &store, &sid);
            assert!(row(&key).is_some() && row(&ckey).is_some(), "precondition: kept again");
        };

        let mut back = restoring(KEPT_T);
        assert!(back.kept_due() && !back.kept_due(), "kept restores load once per desk");
        load_kept_witnesses(&mut back, &store, &states, &us, now);
        assert_eq!(back.taken(&sid).len(), 1, "the restart lost the witness");
        assert!(back.held_content(&sid, &w.cp).is_some(), "the restart lost its content");
        assert!(row(&key).is_some() && row(&ckey).is_some(), "rows still in use went");

        let mut moved = restoring(KEPT_T + 1);
        load_kept_witnesses(&mut moved, &store, &states, &us, now);
        assert!(moved.taken(&sid).is_empty() && row(&key).is_none() && row(&ckey).is_none(), "rows for another T stayed");
        keep_again(&mut desk);
        load_kept_witnesses(&mut WitnessDesk::default(), &store, &states, &us, now);
        assert!(row(&key).is_none() && row(&ckey).is_none(), "rows no restore uses stayed");
        keep_again(&mut desk);
        store.save_setting(&key, "not json").unwrap();
        load_kept_witnesses(&mut restoring(KEPT_T), &store, &states, &us, now);
        assert!(row(&key).is_none() && row(&ckey).is_none(), "an unreadable row stayed");
        keep_again(&mut desk);
        let _ = store.delete_setting(&key);
        load_kept_witnesses(&mut restoring(KEPT_T), &store, &states, &us, now);
        assert!(row(&ckey).is_none(), "a content row of no kept restore stayed");

        // Sizes are read before values: a row past its cap is never read.
        keep_again(&mut desk);
        let answers_len = row(&key).unwrap().len();
        let mut small = restoring(KEPT_T);
        load_kept_within(&mut small, &store, &states, &us, now, answers_len - 1, KEPT_CONTENT_MAX);
        assert!(small.taken(&sid).is_empty() && row(&key).is_none(), "an answers row past its cap was read");
        keep_again(&mut desk);
        let content_len = row(&ckey).unwrap().len();
        let mut small = restoring(KEPT_T);
        load_kept_within(&mut small, &store, &states, &us, now, KEPT_ROW_MAX, content_len - 1);
        assert_eq!(small.taken(&sid).len(), 1, "a content past its cap cost the answers");
        assert!(small.held_content(&sid, &w.cp).is_none() && row(&ckey).is_none(), "a content row past its cap was read");
    }

    /// Past its cap a content or a record is not written, never the answers. A record
    /// lives in its own row, written once, taken back only as an answer names it, and
    /// gone once no answer does.
    #[test]
    fn kept_rows_over_their_caps_keep_the_answers() {
        use super::super::witness::tests::{desk_with_a_taken_witness, TakenWorld};
        let store = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let TakenWorld { mut desk, sid, w, .. } = desk_with_a_taken_witness();
        let (key, ckey) = (format!("{KEPT_WITNESSES}{sid}"), content_key(&sid, &w.cp));
        keep_witnesses_within(&mut desk, &store, &sid, 10, KEPT_RECORD_MAX);
        assert!(store.load_setting(&ckey).unwrap().is_none(), "a content past its cap was written");
        assert!(store.load_setting(&key).unwrap().is_some(), "the answers were not written beside a content past its cap");

        let me = NativeKeypair::from_secret_bytes(&[0x51; 32]);
        let us = NativeKeypair::from_secret_bytes(&[0x52; 32]).peer_id();
        let ids = vec!["a".repeat(64), "b".repeat(64)];
        let rec = crate::crdt::record::record_id("r", &ids);
        let ask = crate::crdt::authority::WitnessAsk { nonce: "n1".into(), t_age_ms: 1_000 };
        let v3 = crate::crdt::authority::CpWitness::sign_with("r", &us, &ask, String::new(), rec.clone(), 5, &me).unwrap();
        let mut d = WitnessDesk::default();
        d.recover("r", 5_000);
        assert!(d.asked(&us, &me.peer_id(), "r", "n1", 1_000, 6_000));
        d.receive(&me.peer_id(), v3.clone(), None, ids.clone(), None, 6_000);
        assert_eq!(d.taken("r").len(), 1, "precondition: the record's witness is taken");
        let rkey = row_key(KEPT_RECORD, "r", &rec);
        let rows = |s: &MessageStore| (s.load_setting(&format!("{KEPT_WITNESSES}r")).unwrap(), s.load_setting(&rkey).unwrap());
        let small = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        keep_witnesses_within(&mut d, &small, "r", KEPT_CONTENT_MAX, 10);
        assert!(matches!(rows(&small), (Some(_), None)), "a record past its cap was written, or the answers went");
        d.mark_unwritten_for_test("r");
        keep_witnesses_within(&mut d, &store, "r", KEPT_CONTENT_MAX, KEPT_RECORD_MAX);
        let (answers, record) = rows(&store);
        assert!(!answers.unwrap().contains(&ids[0]), "the answers row carries the record");
        assert_eq!(record.as_deref(), Some(serde_json::to_string(&ids).unwrap().as_str()), "the record was not kept in its own row");
        keep_witnesses_within(&mut d, &store, "r", KEPT_CONTENT_MAX, KEPT_RECORD_MAX);
        let (fresh, _) = d.take_record_changes("r");
        assert!(fresh.is_empty(), "a written record is written again");

        let mut back = WitnessDesk::default();
        back.recover("r", 5_000);
        load_kept_witnesses(&mut back, &store, &ServerStates::new(), &me.peer_id(), 7_000);
        assert!(back.taken("r").is_empty(), "precondition: answers to another device's asks");
        assert!(rows(&store).1.is_some(), "the record row of a restore still kept went");
        let mut back = WitnessDesk::default();
        back.recover("r", 5_000);
        store.save_setting(&rkey, &serde_json::to_string(&ids[..1]).unwrap()).unwrap();
        load_kept_witnesses(&mut back, &store, &ServerStates::new(), &us, 7_000);
        assert!(back.taken("r").is_empty() && rows(&store).1.is_none(), "a record row whose ids are not its id was read");
        store.save_setting(&rkey, &serde_json::to_string(&ids).unwrap()).unwrap();
        let mut back = WitnessDesk::default();
        back.recover("r", 5_000);
        load_kept_witnesses(&mut back, &store, &ServerStates::new(), &us, 7_000);
        assert_eq!(back.record_ids("r", &rec), Some(ids.as_slice()), "the restart lost the record");
        assert!(back.take_record_changes("r").0.is_empty(), "a loaded record is written again");
        let ask2 = crate::crdt::authority::WitnessAsk { nonce: "n2".into(), t_age_ms: 3_000 };
        assert!(back.asked(&us, &me.peer_id(), "r", "n2", 3_000, 8_000));
        let none = crate::crdt::authority::CpWitness::sign("r", &us, &ask2, String::new(), 5, &me).unwrap();
        back.receive(&me.peer_id(), none, None, Vec::new(), None, 8_000);
        assert!(back.record_ids("r", &rec).is_none(), "a record no answer names is still kept");
        keep_witnesses(&mut back, &store, "r");
        assert!(rows(&store).1.is_none(), "its row stayed");
        store.save_setting(&rkey, &serde_json::to_string(&ids).unwrap()).unwrap();
        forget_kept(&store, "r");
        assert!(rows(&store).1.is_none(), "forgetting a restore left its record row");
    }

    /// The witnesses of a count flood, live (no restart): two honest members (no contact
    /// of ours) name the phone's checkpoint X; 16 puppets the thief admitted after T name
    /// 16 checkpoints the stolen laptop chained on X, three devices each, each puppet a
    /// member of every one of them. Returns the owner's replica, X, the thief checkpoints,
    /// our master and the witnesses as `rejudge` places them.
    fn count_flood() -> (ServerState, CrdtOp, Vec<CrdtOp>, String, Vec<Seen>) {
        use crate::crdt::testkeys::keys_n;
        let honest: Vec<String> = (0..2).map(|i| keys_n(2_000 + i).1).collect();
        let puppets: Vec<String> = (0..16).map(|i| keys_n(3_000 + i).1).collect();
        let (state, x, junk, me) = crate::crdt::settle::tests::flood_world(&honest, &puppets, 16);
        let id = |op: &CrdtOp| hex::encode(op.content_hash());
        let now = 10_000_000;
        let mut seen: Vec<Seen> = honest.iter().map(|h| Seen { identity: h.clone(), cp: id(&x), folded_age_ms: 3_600_000, received_ms: now }).collect();
        for (p, m) in puppets.iter().enumerate() {
            seen.extend((0..3).map(|d| Seen { identity: m.clone(), cp: id(&junk[(3 * p + d) % junk.len()]), folded_age_ms: 1_000, received_ms: now }));
        }
        (state, x, junk, me, seen)
    }

    /// Step 2 checks every content an asked identity names, so a count flood of thief
    /// checkpoints never keeps the honest point out of the check, and one honest witness
    /// still blocks the puppet line (section 8.4). Before, only the 16 contents named by
    /// the most identities (each device adding its identity to every content it named)
    /// were checked: X was 17th, its honest witnesses stopped counting, and the newest
    /// thief checkpoint became the pick.
    #[test]
    fn a_count_flood_never_keeps_the_honest_point_out_of_the_check() {
        let (state, x, junk, me, seen) = count_flood();
        let id = |op: &CrdtOp| hex::encode(op.content_hash());
        let held: HashMap<String, super::super::witness::Held> =
            std::iter::once(&x).chain(junk.iter()).map(|op| (id(op), super::super::witness::Held::checked_for_test(op, &state).expect("a base"))).collect();
        let contents: HashMap<String, &super::super::witness::Held> = held.iter().map(|(k, h)| (k.clone(), h)).collect();
        let facts = checked_contents(&state, &seen, &contents, &HashMap::new(), &|_| false, &me);
        assert!(junk.iter().all(|j| facts.contains_key(&id(j))), "precondition: every thief checkpoint checks as a base");
        let judged = super::super::witness::judge(&seen, &facts, &|_| false);
        assert!(facts.contains_key(&id(&x)), "the honest point was kept out of the check (pick {:?}, newest thief checkpoint {})", judged.pick, id(junk.last().unwrap()));
        assert_eq!(judged.pick, Some(id(&x)), "the puppet line became the pick");
    }

    /// Record checks are bounded per tick and kept per replica stamp: past the budget a
    /// record waits its turn, a check stands until our replica changes, and after a
    /// change the oldest checks run again first.
    #[test]
    fn record_checks_are_paced_and_kept_until_the_replica_changes() {
        use crate::crdt::hold::tests::{baseless_world, baseless_replica, view_after, MEMBER, MEMBER_PHONE};
        use crate::crdt::testkeys::keys_n;
        let (mut owner, mut log) = baseless_world();
        for i in 0..12 {
            let add = crate::crdt::operations::CrdtPayload::ChannelAdded { channel_id: format!("c{i}"), name: format!("c{i}"), category: None, channel_type: "text".into() };
            log.extend(owner.author_checked(add));
        }
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let any = |_: &str| true;
        let scope = m.record_scope(&any).expect("a scope");
        let mut ids: Vec<String> = m.held_ops().filter(|o| scope(o)).map(|o| hex::encode(o.content_hash())).collect();
        drop(scope);
        ids.sort();
        ids.dedup();
        assert!(ids.len() >= 15, "precondition: ops in the record scope ({})", ids.len());
        let sid = m.server_id.clone();
        let us = keys_n(900).1;
        let mut desk = WitnessDesk::default();
        desk.recover(&sid, 1_000);
        let recs: Vec<(String, Vec<String>)> = (0..3).map(|k| ids[k * 5..k * 5 + 5].to_vec()).map(|r| (crate::crdt::record::record_id(&sid, &r), r)).collect();
        for (k, (rec, r)) in recs.iter().enumerate() {
            let (kp, dev, _) = keys_n(910 + k as u32);
            let nonce = format!("r{k}");
            assert!(desk.asked(&us, &dev, &sid, &nonce, 1_000, 2_000));
            let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
            let w = crate::crdt::authority::CpWitness::sign_with(&sid, &us, &ask, String::new(), rec.clone(), 5, &kp).unwrap();
            desk.receive(&dev, w, None, r.clone(), None, 2_000 + k as i64);
        }
        let at = |d: &WitnessDesk, k: usize| d.record_check(&sid, &recs[k].0).map(|c| c.at_ms);
        let v = check_records(&mut desk, &m, 1, 2, 100);
        assert_eq!(v.len(), 2, "past the budget a record was checked, or within it one was not");
        assert!(v.values().all(|v| matches!(v, super::super::witness::RecordVerdict::Facts(..))), "precondition: the records check");
        let v = check_records(&mut desk, &m, 1, 2, 200);
        assert_eq!(v.len(), 3, "the waiting record was not checked on the next tick");
        assert_eq!((at(&desk, 0), at(&desk, 1), at(&desk, 2)), (Some(100), Some(100), Some(200)), "a check ran again with our replica unchanged");
        check_records(&mut desk, &m, 2, 2, 300);
        assert_eq!((at(&desk, 0), at(&desk, 1), at(&desk, 2)), (Some(300), Some(300), Some(200)), "after a change the oldest checks did not run first");
    }

    /// The identities passed on for asks are the smallest the checked contents name, at
    /// most [`NAMED_MAX`], each once.
    #[test]
    fn the_named_identities_are_the_smallest_each_once() {
        let f = |members: &[String]| CpFacts {
            generation: 1,
            hlc: crate::crdt::hlc::HlcTimestamp { physical_ms: 1, counter: 0, actor: "a".into() },
            lineage: Default::default(),
            members: std::sync::Arc::new(members.iter().cloned().collect()),
        };
        let all: Vec<String> = (0..3 * NAMED_MAX).map(|i| format!("m{i:04}")).collect();
        let facts: HashMap<String, CpFacts> = [("a".to_string(), f(&all[NAMED_MAX..])), ("b".to_string(), f(&all[..2 * NAMED_MAX]))].into();
        assert_eq!(first_named(&facts, &|_| true), all[..NAMED_MAX].to_vec());
        // Names nobody can ask (offline, or counted already) never take a place in the cut.
        let wanted = |m: &str| m >= all[NAMED_MAX].as_str();
        assert_eq!(first_named(&facts, &wanted), all[NAMED_MAX..2 * NAMED_MAX].to_vec(), "unwanted names crowded out the ones we can ask");
    }

    /// A held content checked under another owner than our replica's anchor owner now, or
    /// held before our replica named one, is checked again: one that is no base then names
    /// no point, the honest one does.
    #[test]
    fn a_held_content_is_checked_again_when_the_owner_changed() {
        let (state, cp1, _, owner, _) = crate::crdt::settle::tests::thief_checkpoints(0);
        let no_base = crate::crdt::settle::tests::checkpoint_no_base(&state);
        let id = |op: &CrdtOp| hex::encode(op.content_hash());
        let mut stale = super::super::witness::Held::checked_for_test(&cp1, &state).expect("a base");
        stale.op = no_base.clone();
        stale.owner = Some("someone else".into());
        let seen = vec![Seen { identity: "m".into(), cp: id(&no_base), folded_age_ms: 0, received_ms: 1 }];
        let contents: HashMap<String, &super::super::witness::Held> = [(id(&no_base), &stale)].into();
        assert!(checked_contents(&state, &seen, &contents, &HashMap::new(), &|_| false, &owner).is_empty(), "a content checked under another owner stood unchecked");
        stale.owner = state.anchor_owner();
        let contents: HashMap<String, &super::super::witness::Held> = [(id(&no_base), &stale)].into();
        assert_eq!(checked_contents(&state, &seen, &contents, &HashMap::new(), &|_| false, &owner).len(), 1, "control: under the same owner the check stands");
        let mut unjudged = super::super::witness::Held::checked_for_test(&cp1, &state).expect("a base");
        (unjudged.facts, unjudged.owner) = (None, None);
        let seen = vec![Seen { identity: "m".into(), cp: id(&cp1), folded_age_ms: 0, received_ms: 1 }];
        let contents: HashMap<String, &super::super::witness::Held> = [(id(&cp1), &unjudged)].into();
        assert!(checked_contents(&state, &seen, &contents, &HashMap::new(), &|_| false, &owner).contains_key(&id(&cp1)), "a content held before our replica could judge it was never checked");
    }

    /// CPU of one rejudge at the caps (HOL-SEC-288 raised them to 64): 64 records of up
    /// to `n` ops a puppet could name from ops we hold, and 64 held contents. Run alone:
    /// `cargo nextest run --lib --run-ignored ignored-only -E 'test(/rejudge_cost_at_the_caps/)'`.
    #[test]
    #[ignore]
    fn rejudge_cost_at_the_caps() {
        use crate::crdt::hold::tests::{baseless_world, baseless_replica, view_after, MEMBER, MEMBER_PHONE};
        let n: usize = std::env::var("HOLLOW_BENCH_OPS").ok().and_then(|v| v.parse().ok()).unwrap_or(4_000);
        let (mut owner, mut log) = baseless_world();
        for i in 0..n {
            let add = crate::crdt::operations::CrdtPayload::ChannelAdded { channel_id: format!("c{i}"), name: format!("c{i}"), category: None, channel_type: "text".into() };
            log.extend(owner.author_checked(add));
            let lay = crate::crdt::operations::CrdtPayload::ChannelRenamed { channel_id: format!("c{i}"), new_name: format!("d{i}") };
            log.extend(owner.author_checked(lay));
        }
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        // No rebuild: the fold would drop most of the dropped device's ops, so this holds
        // more in scope than a fresh install can (an upper bound).
        m.authority = view_after(false);
        let scope_ids: Vec<String> = {
            let any = |_: &str| true;
            let scope = m.record_scope(&any).expect("a scope");
            let mut v: Vec<String> = m.held_ops().filter(|o| scope(o)).map(|o| hex::encode(o.content_hash())).collect();
            v.sort();
            v.dedup();
            v
        };
        assert!(scope_ids.len() > 64, "precondition: ops in the record scope ({})", scope_ids.len());
        let take = scope_ids.len().min(crate::crdt::record::RECORD_OPS_MAX);
        let recs: Vec<(String, Vec<String>)> = (0..64).map(|k| scope_ids[k..take].to_vec()).map(|ids| (crate::crdt::record::record_id(&m.server_id, &ids), ids)).collect();
        let mut desk = WitnessDesk::default();
        let stamp = state_stamp(&m);
        let t0 = std::time::Instant::now();
        let mut tick = RecordTick::new(RECORD_FOLDS_PER_TICK);
        let checked_in_a_tick = recs.iter().filter(|(r, ids)| record_check(&mut desk, &m, &mut tick, r, ids, stamp, 1).is_some()).count();
        let tick_ms = t0.elapsed().as_millis();
        let t1 = std::time::Instant::now();
        let mut tick = RecordTick::new(usize::MAX);
        let mut records: HashMap<String, (CpFacts, RecordIds)> = HashMap::new();
        let mut seen = Vec::new();
        for (k, (rec, ids)) in recs.iter().enumerate() {
            if let Some(super::super::witness::RecordVerdict::Facts(f, set)) = record_check(&mut desk, &m, &mut tick, rec, ids, stamp, 1) {
                records.insert(rec.clone(), (f, set));
            }
            seen.push(Seen { identity: crate::crdt::testkeys::keys_n(7_000 + k as u32).1, cp: rec.clone(), folded_age_ms: 0, received_ms: 1 });
        }
        let all_ms = t1.elapsed().as_millis();
        let t2 = std::time::Instant::now();
        let facts = checked_contents(&m, &seen, &HashMap::new(), &records, &|_| false, "me");
        let facts_ms = t2.elapsed().as_millis();
        let t3 = std::time::Instant::now();
        let _ = super::super::witness::judge(&seen, &facts, &|_| false);
        let judge_ms = t3.elapsed().as_millis();
        hollow_log!(
            "[BENCH-288] ops={n} record_len={take} one tick checks {checked_in_a_tick} records in {tick_ms} ms; all 64 unbounded {all_ms} ms; checked_contents over {} records {facts_ms} ms; judge {judge_ms} ms",
            facts.len()
        );
    }

    /// A "not sure" recovery (T = 0) has each server's T at its oldest restore point
    /// held here, so a server held for a year still settles from our records.
    #[test]
    fn a_not_sure_recovery_still_settles_what_this_device_held_long_before() {
        let _g = super::super::resolver::test_lock();
        let store = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let kp = |t: u8| NativeKeypair::from_secret_bytes(&[t; 32]);
        let (master, recovery, me) = (kp(0x74), kp(0x75), kp(0x76));
        let at = super::super::types::now_ms() - 60_000;
        let r = Roster::genesis(&master, &recovery, &me, at);
        super::super::roster_book::merge_for_test(&store, &r, &master.peer_id(), &me.peer_id());
        super::super::roster_book::note_recovery_lost_since(&store, &r.base(), 0).unwrap();
        let mut s = ServerState::new("long_held".into(), "long_held".into(), master.peer_id());
        std::sync::Arc::make_mut(&mut s.first_folds).insert("cp".into(), (at - 365 * 86_400_000) as u64);
        let mut states = ServerStates::new();
        states.insert("long_held".into(), s);
        let (views, _) = held_before_recovery(&states, &store, &master.peer_id(), &[]).expect("the recovery recorded its T");
        assert!(views.contains_key("long_held"), "a server held for a year was not settled from our records after a not-sure recovery");
    }

    /// The other half of a "not sure" recovery: only an owned server first held after
    /// the recovery itself goes to the witnesses (the chooser); one held before it
    /// settled from our records and is never handed over as well.
    #[test]
    fn a_not_sure_recovery_hands_the_witnesses_only_what_it_first_held_after_it() {
        let _g = super::super::resolver::test_lock();
        let store = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let kp = |t: u8| NativeKeypair::from_secret_bytes(&[t; 32]);
        let (master, recovery, me) = (kp(0x77), kp(0x78), kp(0x79));
        let at = super::super::types::now_ms() - 60_000;
        let r = Roster::genesis(&master, &recovery, &me, at);
        super::super::roster_book::merge_for_test(&store, &r, &master.peer_id(), &me.peer_id());
        super::super::roster_book::note_recovery_lost_since(&store, &r.base(), 0).unwrap();
        let state = |sid: &str, first: i64| {
            let mut s = ServerState::new(sid.into(), sid.into(), master.peer_id());
            std::sync::Arc::make_mut(&mut s.first_folds).insert("cp".into(), first as u64);
            s
        };
        let mut states = ServerStates::new();
        states.insert("long_held".into(), state("long_held", at - 365 * 86_400_000));
        states.insert("after".into(), state("after", at + 1));
        let mut desk = WitnessDesk::default();

        register(&mut desk, &states, &store, &master.peer_id());

        assert_eq!(desk.restoring(), vec!["after".to_string()], "the witnesses got the wrong servers");
    }

    /// HOL-SEC-216: a recovery settles from our records only the servers this device
    /// held before T, never those first held between T and the recovery itself.
    #[test]
    fn held_before_judges_against_t_not_the_recovery() {
        let _g = super::super::resolver::test_lock();
        let store = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let kp = |t: u8| NativeKeypair::from_secret_bytes(&[t; 32]);
        let (master, recovery, me) = (kp(0x71), kp(0x72), kp(0x73));
        let at = super::super::types::now_ms() - 60_000;
        let t = at - 3_600_000;
        let r = Roster::genesis(&master, &recovery, &me, at);
        super::super::roster_book::merge_for_test(&store, &r, &master.peer_id(), &me.peer_id());
        super::super::roster_book::note_recovery_lost_since(&store, &r.base(), t).unwrap();
        let state = |sid: &str, first: i64| {
            let mut s = ServerState::new(sid.into(), sid.into(), master.peer_id());
            std::sync::Arc::make_mut(&mut s.first_folds).insert("cp".into(), first as u64);
            s
        };
        let mut states = ServerStates::new();
        states.insert("before_t".into(), state("before_t", t - 1));
        states.insert("between".into(), state("between", t + 1));

        let (views, t_ms) = held_before_recovery(&states, &store, &master.peer_id(), &[]).expect("the recovery recorded its T");

        assert_eq!(t_ms, t as u64);
        assert!(views.contains_key("before_t"));
        assert!(!views.contains_key("between"), "a server first held after T was settled from our records");
    }
}

#[cfg(test)]
#[path = "restore_flow_review4_tests.rs"]
mod review4_tests;

#[cfg(test)]
#[path = "restore_flow_review5_tests.rs"]
mod review5_tests;
