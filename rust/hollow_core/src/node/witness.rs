//! Witnesses for a recovery with no device that holds the server (DEVICE_PROOF_DESIGN
//! section 8.4): the answering side (a member names the checkpoint it folded before T)
//! and the asking side (a fresh install judges what members name).
#![allow(dead_code)] // the asking side's judgment and screen land with step 5's second half

use std::collections::HashMap;

use crate::crdt::authority::{AuthorityView, CpWitness, WitnessAsk};
use crate::crdt::operations::CrdtOp;
use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use crate::storage::messages::MessageStore;

/// Where a fresh install learned that an identity is a member of a server it owns
/// (section 8.7's union list), in the order witness asks go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum MemberSource {
    /// A contact of ours that shares the server.
    Contact,
    /// A friend's `SharedServers` entry named it.
    FriendEntry,
    /// A join answerer's state named it.
    JoinAnswer,
    /// A witnessed checkpoint's content named it.
    NamedInContent,
}

/// One answer per (server, asker device) in this long.
pub(crate) const ANSWER_EVERY_MS: i64 = 10 * 60 * 1000;
const ANSWERED_MAX: usize = 4096;
/// The oldest T an ask may name: past it no witness holds a record anyway.
const MAX_T_AGE_MS: i64 = 400 * 24 * 3600 * 1000;
const NONCE_MAX: usize = 128;
const WITNESS_TAG: &str = "hollow-cp-witness2\n";
/// A witness naming a record signs this text, so a v2 verifier never reads one.
const WITNESS_REC_TAG: &str = "hollow-cp-witness3\n";
/// Counted witnesses kept per server and servers tracked, on a fresh install.
const TAKEN_PER_SERVER: usize = 256;
const TAKEN_SERVERS: usize = 64;

#[cfg(test)]
static ASKS_HEARD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Harness: the device `by` heard a witness ask (answered, deferred or refused).
#[cfg(test)]
pub(crate) fn heard_ask_for_test(by: &str) {
    ASKS_HEARD.lock().unwrap_or_else(|e| e.into_inner()).push(by.to_string());
}

#[cfg(test)]
pub(crate) fn asks_heard_for_test(by: &str) -> usize {
    ASKS_HEARD.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|d| *d == by).count()
}

pub(crate) use crate::crdt::peer_id_shape;

fn nonce_shape(nonce: &str) -> bool {
    !nonce.is_empty() && nonce.len() <= NONCE_MAX && nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Every newline-joined field of a witness is shape-checked by signer and verifier alike,
/// so no field can carry a separator into the next (HOL-SEC-143).
fn well_formed(w: &CpWitness) -> bool {
    peer_id_shape(&w.asker)
        && peer_id_shape(&w.by)
        && nonce_shape(&w.nonce)
        && !w.server.is_empty()
        && w.server.len() <= 128
        && w.server.bytes().all(|b| b.is_ascii_graphic())
        && (0..=MAX_T_AGE_MS).contains(&w.t_age_ms)
        && (w.cp.is_empty() || crate::crdt::record::hex64(&w.cp))
        && (w.rec.is_empty() || w.cp.is_empty() && crate::crdt::record::hex64(&w.rec))
        && w.folded_age_ms >= -1
}

fn signed_text(w: &CpWitness) -> String {
    let v2 = format!("{}\n{}\n{}\n{}\n{}\n{}\n{}", w.server, w.asker, w.nonce, w.t_age_ms, w.cp, w.folded_age_ms, w.by);
    if w.rec.is_empty() { format!("{WITNESS_TAG}{v2}") } else { format!("{WITNESS_REC_TAG}{v2}\n{}", w.rec) }
}

impl CpWitness {
    /// A witness for `asker`'s ask, signed by our `device` key; `None` when a field is out
    /// of shape.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sign(server: &str, asker: &str, ask: &WitnessAsk, cp: String, folded_age_ms: i64, device: &NativeKeypair) -> Option<Self> {
        Self::sign_with(server, asker, ask, cp, String::new(), folded_age_ms, device)
    }

    /// [`Self::sign`] naming record `rec` (then `cp` is empty).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sign_with(server: &str, asker: &str, ask: &WitnessAsk, cp: String, rec: String, folded_age_ms: i64, device: &NativeKeypair) -> Option<Self> {
        use base64::Engine as _;
        let mut w = CpWitness {
            server: server.to_string(),
            asker: asker.to_string(),
            nonce: ask.nonce.clone(),
            t_age_ms: ask.t_age_ms,
            cp,
            folded_age_ms,
            by: device.peer_id(),
            sig: String::new(),
            rec,
        };
        if !well_formed(&w) {
            return None;
        }
        w.sig = base64::engine::general_purpose::STANDARD.encode(device.sign(signed_text(&w).as_bytes()));
        Some(w)
    }

    /// The signature checks under the key `by` derives, over well-formed fields.
    pub(crate) fn verifies(&self) -> bool {
        use base64::Engine as _;
        if !well_formed(self) {
            return false;
        }
        let Some(key) = crate::crypto::safety_number::pubkey_from_peer_id(&self.by) else { return false };
        let Ok(sig) = base64::engine::general_purpose::STANDARD.decode(&self.sig) else { return false };
        let Ok(sig) = <[u8; 64]>::try_from(sig.as_slice()) else { return false };
        let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&key) else { return false };
        vk.verify_strict(signed_text(self).as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).is_ok()
    }
}

/// The checkpoint we name for an ask whose T is `t_w` on our clock: the newest one whose
/// content we hold (base, parent, restore rows) first folded before it, with its first
/// fold time (0 = the upgrade's seed).
fn named_before(state: &ServerState, t_w: u64) -> Option<(CrdtOp, u64)> {
    let op = state.restore_for(t_w)?;
    let first = *state.first_folds.get(&hex::encode(state.content_of(&op)))?;
    Some((op, first))
}

/// A witness that passed the receipt checks, when it arrived, and the ask of ours it
/// answers. The content it carried lives once per content id in [`WitnessDesk::held`].
#[derive(Debug, Clone)]
pub(crate) struct Taken {
    pub(crate) witness: CpWitness,
    pub(crate) received_ms: i64,
    asked: Asked,
}

/// An ask we sent for a server we are recovering: the nonce and T's age it named, per
/// asked device.
#[derive(Debug, Clone)]
struct Asked {
    server: String,
    t_age_ms: i64,
    device: String,
    at_ms: i64,
    /// The identity we asked the device for (our own note: the view places the answer).
    identity: String,
}

/// A taken witness as a restart keeps it (`restore_flow::keep_witnesses`): the answer as
/// it arrived and the ask of ours it answers, every receipt check run again on load.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct KeptAnswer {
    witness: CpWitness,
    nonce: String,
    device: String,
    t_age_ms: i64,
    asked_ms: i64,
    #[serde(default)]
    identity: String,
    received_ms: i64,
}

/// What a restart keeps of one server's restore beside its held contents and records
/// (each in its own row, `restore_flow::KEPT_CONTENT`, `KEPT_RECORD`): its T, the taken
/// witnesses, every identity asked and when, and the first ask.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct KeptRestore {
    #[serde(default)]
    t_ms: i64,
    #[serde(default)]
    answers: Vec<KeptAnswer>,
    #[serde(default)]
    asked: Vec<(String, i64)>,
    #[serde(default)]
    first_ask_ms: Option<i64>,
}

impl KeptRestore {
    pub(crate) fn t_ms(&self) -> i64 {
        self.t_ms
    }
}

/// A held content: its serialized size and what step 2 checked of it as a base of the
/// server against the anchor owner our replica named then (checked once, when held;
/// `None` while our replica names no owner yet, and then checked on every judgment).
#[derive(Debug, Clone)]
pub(crate) struct Held {
    pub(crate) op: CrdtOp,
    pub(crate) bytes: usize,
    pub(crate) facts: Option<CpFacts>,
    pub(crate) owner: Option<String>,
}

#[cfg(test)]
impl Held {
    /// `op` checked as a base of `state`, as [`WitnessDesk::hold`] keeps it.
    pub(crate) fn checked_for_test(op: &CrdtOp, state: &ServerState) -> Option<Self> {
        let base = state.base_of_content(op)?;
        let bytes = serde_json::to_string(op).ok()?.len();
        Some(Held { op: op.clone(), bytes, facts: Some(CpFacts::of(&base)), owner: state.anchor_owner() })
    }
}

/// A kept record checked against our replica (`restore_flow::rejudge`): its facts and op
/// ids, or why it names no point (void) or none yet (still syncing).
#[derive(Debug, Clone)]
pub(crate) enum RecordVerdict {
    Facts(CpFacts, std::sync::Arc<std::collections::BTreeSet<[u8; 32]>>),
    Void,
    NotHeld,
}

/// A record's last check: the replica's stamp it ran against, when, and its verdict.
#[derive(Debug, Clone)]
pub(crate) struct RecordChecked {
    pub(crate) stamp: u64,
    pub(crate) at_ms: i64,
    pub(crate) verdict: RecordVerdict,
}

/// Rows of one kind (contents or records) held but not written yet, and written ones no
/// longer held, per server.
#[derive(Debug, Default)]
struct RowChanges {
    unwritten: HashMap<String, std::collections::BTreeSet<String>>,
    gone: HashMap<String, std::collections::BTreeSet<String>>,
}

impl RowChanges {
    fn added(&mut self, server: &str, id: &str) {
        self.unwritten.entry(server.to_string()).or_default().insert(id.to_string());
    }

    fn removed(&mut self, server: &str, id: &str) {
        if !self.unwritten.get_mut(server).is_some_and(|u| u.remove(id)) {
            self.gone.entry(server.to_string()).or_default().insert(id.to_string());
        }
    }

    /// A row loaded from the store: on disk already, or to delete when it was not taken back.
    fn loaded(&mut self, server: &str, id: &str, held: bool) {
        if held {
            self.unwritten.get_mut(server).map(|u| u.remove(id));
        } else {
            self.gone.entry(server.to_string()).or_default().insert(id.to_string());
        }
    }

    fn take(&mut self, server: &str) -> (std::collections::BTreeSet<String>, Vec<String>) {
        let gone = self.gone.remove(server).map(|g| g.into_iter().collect()).unwrap_or_default();
        (self.unwritten.remove(server).unwrap_or_default(), gone)
    }

    fn forget(&mut self, server: &str) {
        self.unwritten.remove(server);
        self.gone.remove(server);
    }
}

/// Of `entries` (id, bytes, identities charged with it, named by a contact or a friend's
/// entry), the one that gives way when a table is full: the HEAVIEST share (its bytes split
/// across the identities naming it, `fair_share.h`), then the fewest namers, then one no
/// listed member names, then `incoming` (a newcomer never displaces its equal). Never by
/// age, size alone or how many devices answered.
fn gives_way<'a>(entries: impl Iterator<Item = (&'a str, usize, usize, bool)>, incoming: &str) -> Option<&'a str> {
    let heavier = |a: &(&str, usize, usize, bool), b: &(&str, usize, usize, bool)| {
        (a.1 as u128 * b.2.max(1) as u128)
            .cmp(&(b.1 as u128 * a.2.max(1) as u128))
            .then(b.2.cmp(&a.2))
            .then((!a.3).cmp(&!b.3))
            .then((a.0 == incoming).cmp(&(b.0 == incoming)))
            .then(a.0.cmp(b.0))
    };
    entries.max_by(heavier).map(|e| e.0)
}

/// The receipt checks of a witness answering our ask `nonce` (`asked`) for our device
/// `us`: one rule for a live answer and a kept one loaded after a restart.
fn answers(nonce: &str, asked: &Asked, us: &str, w: &CpWitness, content: Option<&CrdtOp>, ids: &[String]) -> bool {
    let rec_ok = if w.rec.is_empty() {
        ids.is_empty()
    } else {
        crate::crdt::record::ids_shape(ids) && crate::crdt::record::record_id(&w.server, ids) == w.rec
    };
    rec_ok
        && w.nonce == nonce
        && w.by == asked.device
        && w.server == asked.server
        && w.t_age_ms == asked.t_age_ms
        && w.asker == us
        && w.verifies()
        && !content.is_some_and(|op| hex::encode(op.content_hash()) != w.cp)
}

/// Nonces kept at once; one older than [`NONCE_KEEP_MS`] gives way when the book is full.
const NONCES_MAX: usize = TAKEN_SERVERS * 64;
/// An ask is sent again after [`ANSWER_EVERY_MS`]; an answer to the one before still counts.
const NONCE_KEEP_MS: i64 = 2 * ANSWER_EVERY_MS;

/// One node's witness bookkeeping: answers given (once per (server, asker device) per
/// 10 minutes) and, on a fresh install, the asks out and the witnesses that passed the
/// receipt checks (signature, our ask's nonce and age, our device).
#[derive(Debug, Default)]
pub(crate) struct WitnessDesk {
    answered: HashMap<(String, String), i64>,
    asked: HashMap<String, Asked>,
    taken: HashMap<String, Vec<Taken>>,
    /// Per server, the records taken witnesses name: id -> content ids.
    records: HashMap<String, HashMap<String, Vec<String>>>,
    us: String,
    members: HashMap<String, Vec<(String, MemberSource)>>,
    recovering: HashMap<String, Recovery>,
    registered_at: i64,
    deferred: Vec<Deferred>,
    /// Per server, the contents taken witnesses carried, ONE copy per content id, held
    /// while an asked identity is charged with it (`charges`), at most [`CONTENTS_MAX`] and
    /// [`CONTENT_BYTES_MAX`].
    held: HashMap<String, HashMap<String, Held>>,
    /// Our identity: a content counts only when it signed it (`set_identity`).
    me: String,
    /// Servers whose kept row (answers, asks, records) changed since it was written.
    dirty: std::collections::HashSet<String>,
    /// Per server, the last check of each kept record (only kept ones).
    record_checks: HashMap<String, HashMap<String, RecordChecked>>,
    /// Held contents and records not written yet, and written ones no longer held.
    content_rows: RowChanges,
    record_rows: RowChanges,
    kept_loaded: bool,
    #[cfg(test)]
    held_caps: Option<(usize, usize)>,
}

/// A witness ask heard while our fold lagged our view (`ServerState::fold_lags`).
#[derive(Debug, Clone)]
pub(crate) struct Deferred {
    pub(crate) server: String,
    pub(crate) asker: String,
    pub(crate) ask: WitnessAsk,
    pub(crate) heard_ms: i64,
}

/// Asks held at once for a rebuild: the owner's devices that ask, times its servers.
const DEFERRED_MAX: usize = 64;
/// The longest an ask waits for our rebuild (`REBUILD_GAP` plus a busy tick); past it we
/// answer from the fold as it stands, as before the wait existed.
pub(crate) const DEFER_MAX_MS: i64 = 30_000;

/// A server this fresh install restores from witnesses (section 8.4).
#[derive(Debug, Clone, Default)]
struct Recovery {
    t_ms: i64,
    /// Identity -> when we last asked it.
    asked: HashMap<String, i64>,
    first_ask_ms: Option<i64>,
    pick_since: Option<i64>,
    /// When a new identity's witness last counted.
    grew_at: Option<i64>,
    judged: Judged,
    /// The person's choice (`None` = "I don't know"), and when its round started.
    chosen: Option<(Option<String>, i64)>,
    round_at: Option<std::time::Instant>,
    /// The content ids that checked, for the chosen point's settling (held in `held`).
    checked: std::collections::BTreeSet<String>,
    done: bool,
    /// Identities whose counted witness named nothing, to ask again now: a device of
    /// theirs came online (item 9).
    reask: std::collections::BTreeSet<String>,
}

/// Where a server's restore stands, as the chooser shows it (appendix A).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Checking,
    Waiting,
    Pick,
    Points,
    OnlyOne,
    NobodyReachable,
    /// Members answered and none names a point: the server waits for one that does
    /// (Vitalik's decision for 0.14.3: never "I don't know" when nothing is named).
    WaitingForMember,
    Done,
}

/// A counted witness that named nothing is asked again after this long while its
/// server waits with no point, or when a device of its identity comes online.
pub(crate) const NONE_REASK_MS: i64 = 3 * 3600 * 1000;

/// W: the wait after a pick first exists, restarted by each newly counted identity.
pub(crate) const WAIT_MS: i64 = 30_000;
/// The longest a restore waits for answers after its first ask.
pub(crate) const WAIT_MAX_MS: i64 = 120_000;
/// The longest a restore waits past its first ask for records that answered within
/// [`WAIT_MAX_MS`] to be checked: one fold a 2-s batch tick (`restore_flow::
/// RECORD_FOLDS_PER_TICK`) for every answer the wait can bring (one per ask: each asked
/// identity's devices, once), so puppet records never push an honest one past it.
pub(crate) const RECORD_WAIT_MAX_MS: i64 = WAIT_MAX_MS + (super::retire_round::ASKED * super::union_list::MAX_ASKED) as i64 * 2_000;

fn fresh_nonce() -> Option<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).ok()?;
    Some(hex::encode(b))
}

impl WitnessDesk {
    /// Our witness for `ask` from `asker` (a device the view counts for the server's
    /// OWNER), signed by our `device` key, with the named checkpoint op, or when we name
    /// none before T, the content ids of our record (`ServerState::witness_record`; its
    /// ops ride the digest sync); `None` when we answer nothing now. An ask our fold
    /// cannot answer yet (`ServerState::fold_lags`) waits in [`Self::take_deferred`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer(
        &mut self,
        store: &MessageStore,
        state: &ServerState,
        view: &AuthorityView,
        ask: &WitnessAsk,
        asker: &str,
        device: &NativeKeypair,
        now_ms: i64,
    ) -> Option<(CpWitness, Option<CrdtOp>, Vec<String>)> {
        self.answer_heard(store, state, view, ask, asker, device, now_ms, now_ms)
    }

    /// [`Self::answer`] for an ask heard at `heard_ms`: T is placed on our clock as of then.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer_heard(
        &mut self,
        store: &MessageStore,
        state: &ServerState,
        view: &AuthorityView,
        ask: &WitnessAsk,
        asker: &str,
        device: &NativeKeypair,
        heard_ms: i64,
        now_ms: i64,
    ) -> Option<(CpWitness, Option<CrdtOp>, Vec<String>)> {
        let owner = state.current_owner()?;
        if !view.counts(&owner, asker) || !(0..=MAX_T_AGE_MS).contains(&ask.t_age_ms) || !nonce_shape(&ask.nonce) {
            return None;
        }
        let key = (state.server_id.clone(), asker.to_string());
        if self.answered.get(&key).is_some_and(|at| now_ms.saturating_sub(*at) < ANSWER_EVERY_MS) {
            return None;
        }
        if self.answered.len() >= ANSWERED_MAX {
            self.answered.retain(|_, at| now_ms.saturating_sub(*at) < ANSWER_EVERY_MS);
            if self.answered.len() >= ANSWERED_MAX {
                return None;
            }
        }
        let t_w = u64::try_from(heard_ms.saturating_sub(ask.t_age_ms)).unwrap_or(0);
        let named = named_before(state, t_w);
        // A "none" counts at the asker for good: never name one from a fold the roster we
        // already hold is about to change (the hold it opens names a record).
        if named.is_none() && state.fold_lags(view) && now_ms.saturating_sub(heard_ms) < DEFER_MAX_MS && self.defer(&state.server_id, asker, ask, heard_ms) {
            return None;
        }
        let record = match &named {
            None => state.witness_record(t_w, &store.op_seen_ms(&state.server_id).unwrap_or_default()),
            Some(_) => None,
        };
        let (cp, rec, folded_age_ms) = match (&named, &record) {
            (Some((op, 0)), _) => (hex::encode(state.content_of(op)), String::new(), -1),
            (Some((op, first)), _) => (hex::encode(state.content_of(op)), String::new(), now_ms.saturating_sub(*first as i64).max(0)),
            (None, Some((ids, newest))) => (String::new(), crate::crdt::record::record_id(&state.server_id, ids), now_ms.saturating_sub(*newest as i64).max(0)),
            (None, None) => (String::new(), String::new(), 0),
        };
        let witness = CpWitness::sign_with(&state.server_id, asker, ask, cp, rec, folded_age_ms, device)?;
        self.answered.insert(key, now_ms);
        Some((witness, named.map(|(op, _)| op), record.map(|(ids, _)| ids).unwrap_or_default()))
    }

    /// Hold `ask` for the rebuild our fold waits for: one per (server, asker), the newest;
    /// false when the book is full (then it is answered from the fold as it stands).
    fn defer(&mut self, server: &str, asker: &str, ask: &WitnessAsk, heard_ms: i64) -> bool {
        self.deferred.retain(|d| !(d.server == server && d.asker == asker));
        if self.deferred.len() >= DEFERRED_MAX {
            return false;
        }
        self.deferred.push(Deferred { server: server.to_string(), asker: asker.to_string(), ask: ask.clone(), heard_ms });
        hollow_log!("[HOLLOW-CRDT] Holding {asker}'s witness ask for {server} until our fold takes the rosters we hold");
        true
    }

    /// The asks held for a rebuild, to answer again on the batch tick (each defers again
    /// while the fold still lags, at most [`DEFER_MAX_MS`] after it was heard).
    pub(crate) fn take_deferred(&mut self) -> Vec<Deferred> {
        std::mem::take(&mut self.deferred)
    }

    pub(crate) fn has_deferred(&self) -> bool {
        !self.deferred.is_empty()
    }

    /// Note a witness ask we send to `device` for `server` (a fresh install's recovery);
    /// false when the book is full, and then the ask must not go.
    pub(crate) fn asked(&mut self, us: &str, device: &str, server: &str, nonce: &str, t_age_ms: i64, now_ms: i64) -> bool {
        self.us = us.to_string();
        if self.asked.len() >= NONCES_MAX && !self.asked.contains_key(nonce) {
            self.asked.retain(|_, a| now_ms.saturating_sub(a.at_ms) < NONCE_KEEP_MS);
            if self.asked.len() >= NONCES_MAX {
                return false;
            }
        }
        self.asked.insert(nonce.to_string(), Asked { server: server.to_string(), t_age_ms, device: device.to_string(), at_ms: now_ms, identity: String::new() });
        true
    }

    /// A witness answer arrived from `from` for a server we are recovering. Kept only when
    /// it answers an ask of ours (nonce, age, server, our device), comes from the device it
    /// names and its signature verifies; one per witness device, the newest, and one per
    /// ask: the first answer to a nonce uses it up.
    /// A witness naming a record carries its content ids, which must recompute its id. The
    /// content it carries is checked against `state`, our replica of the server.
    pub(crate) fn receive(&mut self, from: &str, witness: CpWitness, content: Option<CrdtOp>, ids: Vec<String>, state: Option<&ServerState>, now_ms: i64) {
        let Some(asked) = self.asked.get(&witness.nonce) else { return };
        if witness.by != from || !answers(&witness.nonce, asked, &self.us, &witness, content.as_ref(), &ids) {
            return;
        }
        // Else a device re-answering one ask with a fresh record every tick keeps a record
        // unchecked for good and the restore waiting (HOL-SEC-288 review 5).
        let Some(asked) = self.asked.remove(&witness.nonce) else { return };
        let server = witness.server.clone();
        if self.take(witness, ids, asked, now_ms)
            && let (Some(op), Some(state)) = (content, state)
        {
            self.hold(&server, op, state);
        }
    }

    /// Our identity, the only author whose checkpoint a content may be.
    pub(crate) fn set_identity(&mut self, me: &str) {
        if self.me != me {
            self.me = me.to_string();
        }
    }

    /// Keep a witness that passed the receipt checks: one per witness device, at most
    /// [`super::retire_round::ASKED`] per asked identity (its oldest "none" gives way, else
    /// its OLDEST, so the devices puppets bring each round never fill the book against a
    /// later honest member; HOL-SEC-288 review 4; a "none" never takes a naming answer's
    /// place, review 5), [`TAKEN_PER_SERVER`] per server and [`TAKEN_SERVERS`] servers. A
    /// content or record no asked identity is charged with any more stops being held.
    fn take(&mut self, witness: CpWitness, ids: Vec<String>, asked: Asked, received_ms: i64) -> bool {
        if self.taken.len() >= TAKEN_SERVERS && !self.taken.contains_key(&witness.server) {
            return false;
        }
        let list = self.taken.entry(witness.server.clone()).or_default();
        list.retain(|t| t.witness.by != witness.by);
        let who = if asked.identity.is_empty() { witness.by.clone() } else { asked.identity.clone() };
        let theirs = || list.iter().enumerate().filter(|(_, t)| taken_identity(t) == who);
        if theirs().count() >= retire_round_asked() {
            let oldest = |nones: bool| {
                theirs()
                    .filter(|(_, t)| names_nothing(&t.witness) == nones)
                    .min_by(|(_, a), (_, b)| (a.received_ms, &a.witness.by).cmp(&(b.received_ms, &b.witness.by)))
                    .map(|(i, t)| (i, t.received_ms))
            };
            let victim = oldest(true).or_else(|| if names_nothing(&witness) { None } else { oldest(false) });
            match victim {
                Some((i, at)) if at <= received_ms => {
                    list.remove(i);
                }
                _ => return false,
            }
        }
        if list.len() >= TAKEN_PER_SERVER {
            return false;
        }
        let (server, rec) = (witness.server.clone(), witness.rec.clone());
        list.push(Taken { witness, received_ms, asked });
        self.drop_uncharged(&server);
        if !rec.is_empty() {
            self.keep_record(&server, rec, ids);
        }
        self.dirty.insert(server);
        true
    }

    /// What each asked identity is charged with in `server`: the content or record id of
    /// its taken answer THAT NAMES ONE folded longest ago (then the newest received; a
    /// record wins over a content, as `rejudge` reads it). One per identity, so an identity
    /// keeps at most one thing held. A "none" charges nothing and never releases what a
    /// sibling device named, and of devices that disagree the oldest stands, as step 1
    /// takes it (HOL-SEC-288 review 4). A device asked for no identity stands for itself.
    fn charges(&self, server: &str) -> HashMap<&str, &str> {
        // An unknown first fold (-1) was held since before the witness kept fold times.
        let rank = |t: &Taken| (if t.witness.folded_age_ms < 0 { i64::MAX } else { t.witness.folded_age_ms }, t.received_ms);
        let mut best: HashMap<&str, &Taken> = HashMap::new();
        for t in self.taken.get(server).into_iter().flatten().filter(|t| !names_nothing(&t.witness)) {
            let who = taken_identity(t);
            match best.get(who) {
                Some(n) if (rank(n), n.witness.by.as_str()) >= (rank(t), t.witness.by.as_str()) => {}
                _ => {
                    best.insert(who, t);
                }
            }
        }
        best
            .into_iter()
            .map(|(who, t)| (who, if t.witness.rec.is_empty() { t.witness.cp.as_str() } else { t.witness.rec.as_str() }))
            .collect()
    }

    /// Per content or record id of `server`: the identities charged with it, and whether
    /// a contact or a friend's entry lists one of them.
    fn namers(&self, server: &str) -> HashMap<String, (usize, bool)> {
        let mut out: HashMap<String, (usize, bool)> = HashMap::new();
        for (who, id) in self.charges(server) {
            let e = out.entry(id.to_string()).or_default();
            e.0 += 1;
            e.1 |= self.listed(server, who);
        }
        out
    }

    /// Hold `op` as the content its id names, once per id: a checkpoint of `server` our
    /// identity signed with a device proof that checks as a base of our replica `state`
    /// (so a content that is no restore point takes no room; while our replica names no
    /// anchor owner it cannot be judged yet and is held unchecked), and that an asked identity
    /// is charged with. At most [`CONTENTS_MAX`] (one per asked identity, never reached by
    /// honest asks) and [`CONTENT_BYTES_MAX`]; past that the heaviest share gives way
    /// ([`gives_way`]), the newcomer too.
    fn hold(&mut self, server: &str, op: CrdtOp, state: &ServerState) -> bool {
        let cp = hex::encode(op.content_hash());
        if self.held.get(server).is_some_and(|h| h.contains_key(&cp)) {
            return true;
        }
        let namers = self.namers(server);
        let Some(&(named, listed)) = namers.get(&cp) else { return false };
        let (count_max, bytes_max) = self.held_caps();
        let bytes = serde_json::to_string(&op).map(|j| j.len()).unwrap_or(usize::MAX);
        let ours = matches!(op.payload, crate::crdt::operations::CrdtPayload::ServerCheckpoint { .. })
            && op.server_id == server
            && state.server_id == server
            && !self.me.is_empty()
            && op.author == self.me
            && op.proven_device().is_some()
            && op.verify_author().is_ok();
        if !ours || bytes > bytes_max {
            return false;
        }
        let owner = state.anchor_owner();
        let facts = match state.base_of_content(&op).filter(|b| hex::encode(b.hash) == cp) {
            Some(base) => Some(CpFacts::of(&base)),
            None if owner.is_none() => None,
            None => return false,
        };
        loop {
            let held = self.held.get(server);
            let (count, total) = held.map_or((0, 0), |h| (h.len(), h.values().map(|x| x.bytes).sum::<usize>()));
            if count < count_max && total.saturating_add(bytes) <= bytes_max {
                break;
            }
            let entries = held.into_iter().flatten().map(|(id, x)| {
                let (n, l) = namers.get(id).copied().unwrap_or_default();
                (id.as_str(), x.bytes, n, l)
            });
            let victim = match gives_way(entries.chain(std::iter::once((cp.as_str(), bytes, named, listed))), &cp) {
                Some(v) if v != cp => v.to_string(),
                _ => return false,
            };
            self.release(server, &victim);
        }
        let held = Held { op, bytes, facts, owner };
        self.held.entry(server.to_string()).or_default().insert(cp.clone(), held);
        self.content_rows.added(server, &cp);
        true
    }

    fn held_caps(&self) -> (usize, usize) {
        #[cfg(test)]
        if let Some(caps) = self.held_caps {
            return caps;
        }
        (CONTENTS_MAX, CONTENT_BYTES_MAX)
    }

    /// Stop holding content `cp` of `server`; its row goes at the next write.
    fn release(&mut self, server: &str, cp: &str) {
        if self.held.get_mut(server).and_then(|h| h.remove(cp)).is_some() {
            self.content_rows.removed(server, cp);
        }
    }

    /// Stop holding every content and record of `server` no asked identity is charged with.
    fn drop_uncharged(&mut self, server: &str) {
        let charged: std::collections::HashSet<String> = self.charges(server).into_values().map(str::to_string).collect();
        let contents: Vec<String> = self.held.get(server).into_iter().flatten().map(|(cp, _)| cp.clone()).filter(|cp| !charged.contains(cp)).collect();
        for cp in contents {
            self.release(server, &cp);
        }
        let records: Vec<String> = self.records.get(server).into_iter().flatten().map(|(r, _)| r.clone()).filter(|r| !charged.contains(r)).collect();
        for r in records {
            self.records.get_mut(server).map(|h| h.remove(&r));
            self.record_checks.get_mut(server).map(|c| c.remove(&r));
            self.record_rows.removed(server, &r);
        }
    }

    /// The content held for id `cp` of `server` (one copy, whoever carried it).
    pub(crate) fn held_content(&self, server_id: &str, cp: &str) -> Option<&CrdtOp> {
        self.held.get(server_id)?.get(cp).map(|h| &h.op)
    }

    /// Every content held for `server_id`, by content id, with what checked of it.
    pub(crate) fn held(&self, server_id: &str) -> HashMap<String, &Held> {
        self.held.get(server_id).into_iter().flatten().map(|(cp, h)| (cp.clone(), h)).collect()
    }

    /// Whether the kept row of `server_id` changed since it was last written.
    pub(crate) fn take_dirty(&mut self, server_id: &str) -> bool {
        self.dirty.remove(server_id)
    }

    /// The held contents of `server_id` not written yet (each written once), and the ids
    /// of written ones no longer held (their rows go).
    pub(crate) fn take_content_changes(&mut self, server_id: &str) -> (Vec<(String, &CrdtOp)>, Vec<String>) {
        let (fresh, gone) = self.content_rows.take(server_id);
        let held = self.held.get(server_id);
        let fresh = fresh.into_iter().filter_map(|cp| held.and_then(|h| h.get(&cp)).map(|h| (cp, &h.op))).collect();
        (fresh, gone)
    }

    /// [`Self::take_content_changes`] for the records: (id, content ids) not written yet,
    /// and written ones no longer kept.
    pub(crate) fn take_record_changes(&mut self, server_id: &str) -> (Vec<(String, &[String])>, Vec<String>) {
        let (fresh, gone) = self.record_rows.take(server_id);
        let kept = self.records.get(server_id);
        let fresh = fresh.into_iter().filter_map(|r| kept.and_then(|k| k.get(&r)).map(|ids| (r, ids.as_slice()))).collect();
        (fresh, gone)
    }

    /// Harness: everything held for `server_id` is due to be written again.
    #[cfg(test)]
    pub(crate) fn mark_unwritten_for_test(&mut self, server_id: &str) {
        for cp in self.held.get(server_id).into_iter().flatten().map(|(cp, _)| cp.clone()).collect::<Vec<_>>() {
            self.content_rows.added(server_id, &cp);
        }
        for r in self.records.get(server_id).into_iter().flatten().map(|(r, _)| r.clone()).collect::<Vec<_>>() {
            self.record_rows.added(server_id, &r);
        }
        self.content_rows.gone.remove(server_id);
        self.record_rows.gone.remove(server_id);
        self.dirty.insert(server_id.to_string());
    }

    /// True once per desk: the restores kept by the last process are due to load.
    pub(crate) fn kept_due(&mut self) -> bool {
        !std::mem::replace(&mut self.kept_loaded, true)
    }

    /// What a restart keeps of `server_id` beside its held contents and records (`None`
    /// when it is not being restored): the taken witnesses and every ask.
    pub(crate) fn kept(&self, server_id: &str) -> Option<KeptRestore> {
        let rec = self.recovering.get(server_id).filter(|r| !r.done)?;
        let taken = self.taken.get(server_id).map(Vec::as_slice).unwrap_or_default();
        let answers = taken
            .iter()
            .map(|t| KeptAnswer {
                witness: t.witness.clone(),
                nonce: t.witness.nonce.clone(),
                device: t.asked.device.clone(),
                t_age_ms: t.asked.t_age_ms,
                asked_ms: t.asked.at_ms,
                identity: t.asked.identity.clone(),
                received_ms: t.received_ms,
            })
            .collect();
        let mut asked: Vec<(String, i64)> = rec.asked.iter().map(|(m, at)| (m.clone(), *at)).collect();
        asked.sort();
        Some(KeptRestore { t_ms: rec.t_ms, answers, asked, first_ask_ms: rec.first_ask_ms })
    }

    /// Take back what the last process kept of `server_id` for our device `us`: only while
    /// the server is still being restored from the same T, and only answers that pass
    /// every receipt check again, answer an ask made for that T, arrived after it and not
    /// in our future; the kept `records` (`(id, content ids)`) only as answers name them,
    /// then the kept `contents` (`(id, op)`), each held again by the rule a live one meets
    /// against `state`. False when the kept restore is stale (no longer restored, another
    /// T): the caller deletes it. Whom the view counts is judged per tick (`rejudge`), as
    /// for a live answer. The nonce names the last process's ask: our kept ask binds it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_kept(
        &mut self,
        server_id: &str,
        us: &str,
        kept: KeptRestore,
        records: Vec<(String, Vec<String>)>,
        contents: Vec<(String, CrdtOp)>,
        state: Option<&ServerState>,
        now_ms: i64,
    ) -> bool {
        if !self.recovering.get(server_id).is_some_and(|r| !r.done && r.t_ms > 0 && r.t_ms == kept.t_ms) {
            return false;
        }
        let records: HashMap<String, Vec<String>> = records.into_iter().collect();
        for a in kept.answers {
            let asked = Asked { server: server_id.to_string(), t_age_ms: a.t_age_ms, device: a.device, at_ms: a.asked_ms, identity: a.identity };
            let ids = if a.witness.rec.is_empty() { Vec::new() } else { records.get(&a.witness.rec).cloned().unwrap_or_default() };
            let for_t = asked.t_age_ms == asked.at_ms.saturating_sub(kept.t_ms).clamp(0, MAX_T_AGE_MS);
            if !for_t || a.received_ms < asked.at_ms || a.received_ms > now_ms || !answers(&a.nonce, &asked, us, &a.witness, None, &ids) {
                continue;
            }
            self.take(a.witness, ids, asked, a.received_ms);
        }
        for rec in records.keys() {
            let kept = self.records.get(server_id).is_some_and(|k| k.contains_key(rec));
            self.record_rows.loaded(server_id, rec, kept);
        }
        for (cp, op) in contents {
            let held = hex::encode(op.content_hash()) == cp && state.is_some_and(|s| self.hold(server_id, op, s));
            self.content_rows.loaded(server_id, &cp, held);
        }
        self.dirty.remove(server_id);
        let Some(rec) = self.recovering.get_mut(server_id) else { return true };
        for (identity, at) in kept.asked {
            if !peer_id_shape(&identity) || at > now_ms || !rec.asked.contains_key(&identity) && rec.asked.len() >= super::union_list::MAX_ASKED {
                continue;
            }
            rec.asked.entry(identity).or_insert(at);
        }
        rec.first_ask_ms = kept.first_ask_ms.filter(|f| *f <= now_ms).or(rec.first_ask_ms);
        true
    }

    /// Keep a record's ids while an asked identity is charged with it, at most
    /// [`CONTENTS_MAX`] records per server (one per asked identity); past that the
    /// heaviest share gives way ([`gives_way`]), the newcomer too.
    fn keep_record(&mut self, server: &str, rec: String, ids: Vec<String>) {
        if self.records.get(server).is_some_and(|k| k.contains_key(&rec)) {
            return;
        }
        let namers = self.namers(server);
        let Some(&(named, listed)) = namers.get(&rec) else { return };
        let weight = |ids: &[String]| ids.iter().map(String::len).sum::<usize>();
        let kept = self.records.entry(server.to_string()).or_default();
        while kept.len() >= CONTENTS_MAX {
            let entries = kept.iter().map(|(r, ids)| {
                let (n, l) = namers.get(r).copied().unwrap_or_default();
                (r.as_str(), weight(ids), n, l)
            });
            let victim = match gives_way(entries.chain(std::iter::once((rec.as_str(), weight(&ids), named, listed))), &rec) {
                Some(v) if v != rec => v.to_string(),
                _ => return,
            };
            kept.remove(&victim);
            self.record_checks.get_mut(server).map(|c| c.remove(&victim));
            self.record_rows.removed(server, &victim);
        }
        kept.insert(rec.clone(), ids);
        self.record_rows.added(server, &rec);
    }

    /// The last check of kept record `rec` of `server_id`.
    pub(crate) fn record_check(&self, server_id: &str, rec: &str) -> Option<&RecordChecked> {
        self.record_checks.get(server_id)?.get(rec)
    }

    /// Whether an answer of `server_id` that arrived within the wait (from `first`, the
    /// first ask) names a kept record never checked yet, until [`RECORD_WAIT_MAX_MS`].
    fn record_unchecked(&self, server_id: &str, first: i64, now_ms: i64) -> bool {
        let Some(kept) = self.records.get(server_id) else { return false };
        if now_ms.saturating_sub(first) >= RECORD_WAIT_MAX_MS {
            return false;
        }
        self.taken.get(server_id).into_iter().flatten().any(|t| {
            t.received_ms.saturating_sub(first) < WAIT_MAX_MS && kept.contains_key(&t.witness.rec) && self.record_check(server_id, &t.witness.rec).is_none()
        })
    }

    #[cfg(test)]
    pub(crate) fn set_ask_identity_for_test(&mut self, nonce: &str, identity: &str) {
        if let Some(a) = self.asked.get_mut(nonce) {
            a.identity = identity.to_string();
        }
    }

    /// Note a check of `rec`, while it is kept.
    pub(crate) fn note_record_check(&mut self, server_id: &str, rec: &str, checked: RecordChecked) {
        if self.records.get(server_id).is_some_and(|k| k.contains_key(rec)) {
            self.record_checks.entry(server_id.to_string()).or_default().insert(rec.to_string(), checked);
        }
    }

    /// The content ids of record `rec` of `server_id`, as a witness listed them.
    pub(crate) fn record_ids(&self, server_id: &str, rec: &str) -> Option<&[String]> {
        self.records.get(server_id)?.get(rec).map(Vec::as_slice)
    }

    /// The witnesses kept for `server_id` (receipt checks passed), with the content each
    /// carried and when it arrived.
    pub(crate) fn taken(&self, server_id: &str) -> &[Taken] {
        self.taken.get(server_id).map(Vec::as_slice).unwrap_or_default()
    }

    /// Identities the union list names as members of `server_id` (section 8.7), each with
    /// where we learned it.
    pub(crate) fn note_members(&mut self, server_id: &str, members: Vec<(String, MemberSource)>) {
        if !self.members.contains_key(server_id) && self.members.len() >= TAKEN_SERVERS {
            return;
        }
        let mut members = members;
        members.truncate(super::union_list::MAX_ASKED);
        self.members.insert(server_id.to_string(), members);
    }

    /// Restore `server_id` from witnesses for a recovery whose T is `t_ms` (0 = not sure:
    /// nothing to ask, only "I don't know").
    pub(crate) fn recover(&mut self, server_id: &str, t_ms: i64) {
        if self.recovering.contains_key(server_id) || self.recovering.len() >= TAKEN_SERVERS {
            return;
        }
        self.recovering.insert(server_id.to_string(), Recovery { t_ms: t_ms.max(0), ..Default::default() });
    }

    /// Servers still being restored here.
    pub(crate) fn restoring(&self) -> Vec<String> {
        self.recovering.iter().filter(|(_, r)| !r.done).map(|(s, _)| s.clone()).collect()
    }

    /// Whether `server_id` is still being restored here (no checkpoint of ours meanwhile).
    pub(crate) fn is_restoring(&self, server_id: &str) -> bool {
        self.recovering.get(server_id).is_some_and(|r| !r.done)
    }

    /// Whether a contact or a friend's entry named `identity` a member of `server_id`.
    pub(crate) fn listed(&self, server_id: &str, identity: &str) -> bool {
        self.members.get(server_id).is_some_and(|m| m.iter().any(|(i, src)| i == identity && matches!(src, MemberSource::Contact | MemberSource::FriendEntry)))
    }

    pub(crate) fn t_ms(&self, server_id: &str) -> Option<i64> {
        self.recovering.get(server_id).map(|r| r.t_ms)
    }

    /// The witness asks due for `server_id` now: the union list's identities in its order,
    /// then those `named` in checked contents, at most [`super::union_list::MAX_ASKED`]
    /// identities ever, each again only after [`ANSWER_EVERY_MS`] without an answer.
    /// `devices_of` gives an identity's reachable devices; `us` is our own identity.
    pub(crate) fn due_asks(
        &mut self,
        server_id: &str,
        named: &[String],
        devices_of: &dyn Fn(&str) -> Vec<String>,
        us: &str,
        device: &str,
        now_ms: i64,
    ) -> Vec<(String, WitnessAsk)> {
        let order: Vec<String> = {
            let listed = self.members.get(server_id).into_iter().flatten().map(|(m, _)| m.clone());
            let mut seen = std::collections::HashSet::new();
            listed.chain(named.iter().cloned()).filter(|m| m != us && seen.insert(m.clone())).collect()
        };
        let Some(rec) = self.recovering.get_mut(server_id) else { return Vec::new() };
        if rec.done || rec.chosen.is_some() || rec.t_ms <= 0 {
            return Vec::new();
        }
        let t_age_ms = now_ms.saturating_sub(rec.t_ms).clamp(0, MAX_T_AGE_MS);
        let mut out = Vec::new();
        let named_none = |j: &Judged, m: &str| j.counted.contains(m) && !j.points.iter().any(|p| p.named_by.iter().any(|n| n == m));
        for m in order {
            let since = rec.asked.get(&m).map(|at| now_ms.saturating_sub(*at));
            let again = named_none(&rec.judged, &m)
                && rec.judged.points.is_empty()
                && since.is_some_and(|gap| gap >= NONE_REASK_MS || (rec.reask.contains(&m) && gap >= ANSWER_EVERY_MS));
            if !again && (rec.judged.counted.contains(&m) || since.is_some_and(|gap| gap < ANSWER_EVERY_MS)) {
                continue;
            }
            rec.reask.remove(&m);
            if !rec.asked.contains_key(&m) && rec.asked.len() >= super::union_list::MAX_ASKED {
                break;
            }
            let devices = devices_of(&m);
            if devices.is_empty() {
                continue;
            }
            rec.asked.insert(m.clone(), now_ms);
            rec.first_ask_ms.get_or_insert(now_ms);
            for d in devices.into_iter().take(retire_round_asked()) {
                if let Some(nonce) = fresh_nonce() {
                    out.push((m.clone(), d, WitnessAsk { nonce, t_age_ms }));
                }
            }
        }
        out.retain(|(_, d, ask)| self.asked(us, d, server_id, &ask.nonce, ask.t_age_ms, now_ms));
        for (m, _, ask) in &out {
            if let Some(a) = self.asked.get_mut(&ask.nonce) {
                a.identity = m.clone();
            }
        }
        if !out.is_empty() {
            self.dirty.insert(server_id.to_string());
        }
        self.us = device.to_string();
        out.into_iter().map(|(_, d, ask)| (d, ask)).collect()
    }

    /// A device of `identity` came online: where its counted witness named nothing and
    /// the restore still waits with no point, ask it again (item 9).
    pub(crate) fn peer_arrived(&mut self, identity: &str) {
        for rec in self.recovering.values_mut().filter(|r| !r.done && r.chosen.is_none() && r.judged.points.is_empty()) {
            if rec.judged.counted.contains(identity) && rec.reask.len() < super::union_list::MAX_ASKED {
                rec.reask.insert(identity.to_string());
            }
        }
    }

    /// The latest judgment of `server_id`, noted for the wait (step 7).
    pub(crate) fn update(&mut self, server_id: &str, judged: Judged, now_ms: i64) {
        let Some(rec) = self.recovering.get_mut(server_id) else { return };
        if judged.counted.iter().any(|m| !rec.judged.counted.contains(m)) {
            rec.grew_at = Some(now_ms);
        }
        match (&judged.pick, rec.pick_since) {
            (Some(_), None) => rec.pick_since = Some(now_ms),
            (None, _) => rec.pick_since = None,
            _ => {}
        }
        rec.judged = judged;
    }

    pub(crate) fn judged(&self, server_id: &str) -> Option<&Judged> {
        self.recovering.get(server_id).map(|r| &r.judged)
    }

    /// Where the restore of `server_id` stands at `now_ms`.
    pub(crate) fn stage(&self, server_id: &str, now_ms: i64) -> Option<Stage> {
        let rec = self.recovering.get(server_id)?;
        if rec.done {
            return Some(Stage::Done);
        }
        if rec.t_ms <= 0 {
            return Some(Stage::Points);
        }
        let Some(first) = rec.first_ask_ms else { return Some(Stage::Checking) };
        let counted = &rec.judged.counted;
        let all_answered = rec.asked.keys().all(|m| counted.contains(m));
        let settled = rec.pick_since.is_some_and(|p| now_ms.saturating_sub(p.max(rec.grew_at.unwrap_or(p))) >= WAIT_MS);
        // Fail closed: a witness whose record was never checked counts for nothing yet,
        // so no judgment without it ends the wait (HOL-SEC-288 review 4), up to a bound;
        // past it such a record still counts for nothing (`rejudge`).
        if self.record_unchecked(server_id, first, now_ms) || !(all_answered || settled || now_ms.saturating_sub(first) >= WAIT_MAX_MS) {
            return Some(if counted.is_empty() { Stage::Checking } else { Stage::Waiting });
        }
        Some(if counted.is_empty() {
            Stage::NobodyReachable
        } else if rec.judged.points.is_empty() {
            Stage::WaitingForMember
        } else if rec.judged.pick.is_some() {
            Stage::Pick
        } else if counted.len() == 1 {
            Stage::OnlyOne
        } else {
            Stage::Points
        })
    }

    /// The person chose `cp` (`None` = "I don't know") for `server_id`: only once the wait
    /// is over, and only a point a counted witness named.
    pub(crate) fn choose(&mut self, server_id: &str, cp: Option<String>, now_ms: i64) -> Result<(), String> {
        let stage = self.stage(server_id, now_ms).ok_or("This server is not being restored.")?;
        if matches!(stage, Stage::NobodyReachable | Stage::WaitingForMember) {
            return Err("None of the members who answered remember how this server looked. Hollow keeps asking.".into());
        }
        if !matches!(stage, Stage::Pick | Stage::Points | Stage::OnlyOne) {
            return Err("Members are still answering. Try again in a moment.".into());
        }
        let rec = self.recovering.get_mut(server_id).ok_or("This server is not being restored.")?;
        if rec.chosen.is_some() {
            return Err("This server is already being restored.".into());
        }
        if let Some(cp) = &cp
            && !rec.judged.points.iter().any(|p| &p.cp == cp)
        {
            return Err("No member named that point.".into());
        }
        rec.chosen = Some((cp, now_ms));
        rec.round_at = Some(std::time::Instant::now());
        Ok(())
    }

    /// [`Self::chosen`] with the instant its round started.
    pub(crate) fn chosen_round(&self, server_id: &str) -> Option<(Option<String>, i64, std::time::Instant)> {
        let r = self.recovering.get(server_id).filter(|r| !r.done)?;
        let (cp, at) = r.chosen.clone()?;
        Some((cp, at, r.round_at?))
    }

    /// Whether the server list is due for another look (every `every_ms`).
    pub(crate) fn register_due(&mut self, now_ms: i64, every_ms: i64) -> bool {
        if self.registered_at != 0 && now_ms.saturating_sub(self.registered_at) < every_ms {
            return false;
        }
        self.registered_at = now_ms;
        true
    }

    /// Keep the contents that checked for `server_id` (bounded by the check).
    pub(crate) fn keep_contents(&mut self, server_id: &str, checked: std::collections::BTreeSet<String>) {
        if let Some(r) = self.recovering.get_mut(server_id) {
            r.checked = checked;
        }
    }

    /// The checked content `cp` of `server_id`.
    pub(crate) fn content(&self, server_id: &str, cp: &str) -> Option<CrdtOp> {
        self.recovering.get(server_id)?.checked.contains(cp).then(|| self.held_content(server_id, cp).cloned()).flatten()
    }

    /// Every server registered for a restore, done ones too (the chooser shows Done).
    pub(crate) fn all(&self) -> Vec<String> {
        self.recovering.keys().cloned().collect()
    }

    /// The choice for `server_id` and when its round started.
    pub(crate) fn chosen(&self, server_id: &str) -> Option<(Option<String>, i64)> {
        self.recovering.get(server_id).filter(|r| !r.done).and_then(|r| r.chosen.clone())
    }

    /// A choice whose settling could not be written: the person may choose again.
    pub(crate) fn unchoose(&mut self, server_id: &str) {
        if let Some(r) = self.recovering.get_mut(server_id) {
            r.chosen = None;
            r.round_at = None;
        }
    }

    /// The settling of `server_id` is written.
    pub(crate) fn finish(&mut self, server_id: &str) {
        if let Some(r) = self.recovering.get_mut(server_id) {
            r.done = true;
        }
        self.taken.remove(server_id);
        self.records.remove(server_id);
        self.held.remove(server_id);
        self.dirty.remove(server_id);
        self.content_rows.forget(server_id);
        self.record_rows.forget(server_id);
        self.record_checks.remove(server_id);
        self.asked.retain(|_, a| a.server != server_id);
    }

    /// The witness devices whose witness counted for `server_id`, one per identity, for
    /// the restore round.
    pub(crate) fn round_devices(&self, server_id: &str, place: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
        let counted = self.judged(server_id).map(|j| j.counted.clone()).unwrap_or_default();
        let mut identities = std::collections::HashSet::new();
        self.taken(server_id)
            .iter()
            .filter_map(|t| place(&t.witness.by).filter(|m| counted.contains(m) && identities.insert(m.clone())).map(|_| t.witness.by.clone()))
            .take(retire_round_asked())
            .collect()
    }
}

fn retire_round_asked() -> usize {
    super::retire_round::ASKED
}

/// Whether a witness names neither a point nor a record ("none").
fn names_nothing(w: &CpWitness) -> bool {
    w.rec.is_empty() && w.cp.is_empty()
}

/// The asked identity a taken answer is charged to (a device asked for none: itself).
fn taken_identity(t: &Taken) -> &str {
    if t.asked.identity.is_empty() { t.witness.by.as_str() } else { t.asked.identity.as_str() }
}

/// What the judgment needs of a checked checkpoint content (section 8.4 step 2).
#[derive(Debug, Clone)]
pub(crate) struct CpFacts {
    pub(crate) generation: u64,
    pub(crate) hlc: crate::crdt::hlc::HlcTimestamp,
    /// Ancestors by content id, newest first (`cp_lineage`). Shared: held facts are read
    /// every tick and a thief's state may list many.
    pub(crate) lineage: std::sync::Arc<Vec<String>>,
    /// Member identities of its state.
    pub(crate) members: std::sync::Arc<std::collections::BTreeSet<String>>,
}

impl CpFacts {
    pub(crate) fn of(base: &crate::crdt::fold::Base) -> Self {
        CpFacts {
            generation: base.generation,
            hlc: base.hlc.clone(),
            lineage: std::sync::Arc::new(base.state.cp_lineage.clone()),
            members: std::sync::Arc::new(base.state.members.keys().cloned().collect()),
        }
    }
}

/// One counted witness as the judgment reads it: the identity our view counts its device
/// for, the content it names ("" = none held before T) and when it says it first folded it.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub(crate) identity: String,
    pub(crate) cp: String,
    /// -1 = before the 0.14 update.
    pub(crate) folded_age_ms: i64,
    pub(crate) received_ms: i64,
}

impl Seen {
    fn date_ms(&self) -> Option<i64> {
        (self.folded_age_ms >= 0).then(|| self.received_ms.saturating_sub(self.folded_age_ms))
    }
}

/// A witnessed restore point: dated by its namers' first folds (`None` = before the 0.14
/// update), with the identities that named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Point {
    pub(crate) cp: String,
    pub(crate) date_ms: Option<i64>,
    pub(crate) named_by: Vec<String>,
}

/// Steps 1 to 6 of section 8.4 over what arrived so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Judged {
    pub(crate) pick: Option<String>,
    /// Every counted restore point, newest first.
    pub(crate) points: Vec<Point>,
    /// Identities whose witness counted, naming a point or none.
    pub(crate) counted: std::collections::BTreeSet<String>,
}

/// Two named ages further apart than this on one identity's devices make it a doubt.
const LINE_AGE_MS: i64 = 10 * 60 * 1000;
/// Distinct contents, and distinct records, held and checked per server: one per asked
/// identity, so a count flood never evicts (HOL-SEC-288). Their bytes: a byte flood gives
/// way by heaviest share ([`gives_way`]).
pub(crate) const CONTENTS_MAX: usize = super::union_list::MAX_ASKED;
pub(crate) const CONTENT_BYTES_MAX: usize = 64 * 1024 * 1024;
// A content at the wire cap always fits once heavier shares gave way.
const _: () = assert!(super::sync_ext::MAX_BASE_OP_BYTES <= CONTENT_BYTES_MAX);

fn order_key<'a>(facts: &'a std::collections::HashMap<String, CpFacts>, id: &'a str) -> (u64, &'a crate::crdt::hlc::HlcTimestamp, &'a str) {
    let f = &facts[id];
    (f.generation, &f.hlc, id)
}

/// The contents to check, in the order step 2 keeps them: named by a contact first, then
/// by how many identities name them, then the newest named.
pub(crate) fn content_order(seen: &[Seen], contact: &dyn Fn(&str) -> bool) -> Vec<String> {
    type Rank<'a> = (bool, std::collections::BTreeSet<&'a str>, i64);
    let mut by: std::collections::HashMap<&str, Rank<'_>> = std::collections::HashMap::new();
    for s in seen.iter().filter(|s| !s.cp.is_empty()) {
        let e = by.entry(s.cp.as_str()).or_insert((false, Default::default(), i64::MIN));
        e.0 |= contact(&s.identity);
        e.1.insert(s.identity.as_str());
        e.2 = e.2.max(s.date_ms().unwrap_or(i64::MIN));
    }
    let mut all: Vec<(&str, Rank<'_>)> = by.into_iter().collect();
    all.sort_by(|(a, x), (b, y)| y.0.cmp(&x.0).then(y.1.len().cmp(&x.1.len())).then(y.2.cmp(&x.2)).then(a.cmp(b)));
    all.into_iter().map(|(cp, _)| cp.to_string()).collect()
}

/// Section 8.4 steps 1 to 6 over `seen` (witnesses that passed the receipt checks, each
/// attributed to the identity our view counts its device for) and `facts`, the contents
/// that checked as bases of the server. A witness naming a content not in `facts`, or
/// one whose state does not list its identity, does not count. A counted "none" from an
/// identity `listed` (a contact or a friend's entry named it, not a content or a join
/// answer) leaves no pick, only the dated list: honest members holding no point before
/// T must not hand the pick to puppets that hold one.
pub(crate) fn judge(seen: &[Seen], facts: &std::collections::HashMap<String, CpFacts>, listed: &dyn Fn(&str) -> bool) -> Judged {
    use std::collections::{BTreeMap, BTreeSet};
    let on_line = |a: &str, b: &str| a == b || facts[a].lineage.iter().any(|x| x == b) || facts[b].lineage.iter().any(|x| x == a);
    let mut out = Judged::default();
    let mut per: BTreeMap<&str, Vec<&Seen>> = BTreeMap::new();
    for s in seen {
        if s.cp.is_empty() {
            out.counted.insert(s.identity.clone());
        } else if facts.get(&s.cp).is_some_and(|f| f.members.contains(&s.identity)) {
            out.counted.insert(s.identity.clone());
            per.entry(s.identity.as_str()).or_default().push(s);
        }
    }
    // Step 1: one witness per identity.
    let mut named: BTreeMap<&str, &Seen> = BTreeMap::new();
    for (m, ws) in per {
        let one_line = ws.iter().all(|a| ws.iter().all(|b| on_line(&a.cp, &b.cp)));
        let ages: Vec<i64> = ws.iter().map(|w| w.folded_age_ms).collect();
        let close = ages.iter().max().zip(ages.iter().min()).is_none_or(|(hi, lo)| hi - lo <= LINE_AGE_MS);
        let cmp = |a: &&&Seen, b: &&&Seen| order_key(facts, &a.cp).cmp(&order_key(facts, &b.cp));
        let pick = if one_line && close { ws.iter().max_by(cmp) } else { ws.iter().min_by(cmp) };
        if let Some(w) = pick {
            named.insert(m, w);
        }
    }
    let mut cps: Vec<&str> = named.values().map(|w| w.cp.as_str()).collect();
    cps.sort_by(|a, b| order_key(facts, b).cmp(&order_key(facts, a)));
    cps.dedup();
    for cp in &cps {
        let namers: Vec<&&Seen> = named.values().filter(|w| w.cp == *cp).collect();
        let date_ms = namers.iter().map(|w| w.date_ms()).try_fold(i64::MAX, |acc, d| d.map(|d| acc.min(d)));
        out.points.push(Point { cp: cp.to_string(), date_ms, named_by: namers.iter().map(|w| w.identity.clone()).collect() });
    }
    // Steps 3 to 6.
    let supporters = |x: &str| -> BTreeSet<&str> {
        named
            .iter()
            .filter(|(m, w)| facts[x].members.contains(**m) && (w.cp == x || facts[&w.cp].lineage.iter().any(|l| l == x)))
            .map(|(m, _)| *m)
            .collect()
    };
    let continuous = |x: &str| {
        let sup = supporters(x);
        cps.iter().all(|y| on_line(x, y))
            && cps
                .iter()
                .filter(|p| **p != x && facts[x].lineage.iter().any(|l| l == **p))
                .all(|p| sup.iter().filter(|m| facts[*p].members.contains(**m)).count() >= 2)
    };
    let picks: Vec<&str> = cps.iter().copied().filter(|x| supporters(x).len() >= 2 && continuous(x)).collect();
    let listed_none = seen.iter().any(|s| s.cp.is_empty() && listed(&s.identity));
    if !listed_none && picks.iter().all(|a| picks.iter().all(|b| on_line(a, b))) {
        out.pick = picks.into_iter().max_by(|a, b| order_key(facts, a).cmp(&order_key(facts, b))).map(str::to_string);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crdt::testkeys::keys;

    const NOW: i64 = 10_000;

    fn ask(nonce: &str, t_ms: i64) -> WitnessAsk {
        WitnessAsk { nonce: nonce.into(), t_age_ms: NOW - t_ms }
    }

    fn store() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).expect("store")
    }

    /// A witness whose fold still counts the device a roster it already holds dropped
    /// (the rebuild comes on a later tick) names nothing yet: a "none" counts at the
    /// asker for good. Once the rebuild formed part A's hold it answers, and an ask held
    /// past [`DEFER_MAX_MS`] is answered from the fold as it stands.
    #[test]
    fn a_witness_whose_fold_lags_its_view_answers_once_it_rebuilt() {
        use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, LAPTOP, MEMBER, MEMBER_PHONE};
        let (_, log) = baseless_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let fresh = view_after(false);
        let asker = keys(LAPTOP).1;
        let me = keys(MEMBER_PHONE).0;
        assert!(!m.fold_lags(&m.authority.clone()), "precondition: a fold never lags its own view");
        assert!(m.fold_lags(&fresh), "the fold still holds the dropped phone's admissions");
        let mut desk = WitnessDesk::default();
        assert!(desk.answer(&store(), &m, &fresh, &ask("n1", 3_000), &asker, &me, NOW).is_none(), "no answer from a lagging fold");
        assert!(desk.has_deferred(), "the ask waits for the rebuild");
        let held = desk.take_deferred();
        assert_eq!(held.len(), 1);
        assert!(
            desk.answer_heard(&store(), &m, &fresh, &held[0].ask, &held[0].asker, &me, held[0].heard_ms, NOW + 1_000).is_none() && desk.has_deferred(),
            "still lagging: held again",
        );
        let late = desk.take_deferred();
        assert!(
            desk.answer_heard(&store(), &m, &fresh, &late[0].ask, &late[0].asker, &me, late[0].heard_ms, NOW + DEFER_MAX_MS).is_some(),
            "past the wait the fold as it stands answers",
        );
        let mut desk = WitnessDesk::default();
        m.authority = fresh.clone();
        let _ = m.rebuild_now();
        assert!(m.in_recovery() && !m.fold_lags(&fresh), "precondition: the rebuild formed part A's hold");
        assert!(desk.answer(&store(), &m, &fresh, &ask("n2", 3_000), &asker, &me, NOW).is_some(), "a rebuilt fold answers at once");
        assert!(!desk.has_deferred());
    }

    /// Section 8.4: a witness names the newest checkpoint whose content it holds that it
    /// first folded before T on its own clock, dated by an age, signed by its device.
    #[test]
    fn a_witness_names_the_newest_checkpoint_first_folded_before_t() {
        let (state, view, cp1, thief_cp, phone, _) = crate::crdt::settle::tests::witness_world();
        let asker = phone.peer_id();
        let me = keys(30).0;
        let mut desk = WitnessDesk::default();
        let (w, op, _) = desk.answer(&store(), &state, &view, &ask("n1", 3_000), &asker, &me, NOW).expect("a counted asker is answered");
        assert_eq!(w.cp, hex::encode(cp1.content_hash()), "before T the phone's checkpoint, never the laptop's");
        assert_eq!(op.map(|o| o.hlc), Some(cp1.hlc.clone()), "and its op rides along");
        assert_eq!(w.folded_age_ms, NOW - 1_000);
        assert_eq!((w.asker.as_str(), w.by.as_str(), w.nonce.as_str()), (asker.as_str(), me.peer_id().as_str(), "n1"));
        assert!(w.verifies());

        let other = keys(31).0;
        let (w, _, _) = WitnessDesk::default().answer(&store(), &state, &view, &ask("n2", 6_000), &asker, &other, NOW).expect("answered");
        assert_eq!(w.cp, hex::encode(thief_cp.content_hash()), "a later T names the later checkpoint");

        let (w, op, _) = WitnessDesk::default().answer(&store(), &state, &view, &ask("n3", 500), &asker, &other, NOW).expect("answered");
        assert!(w.cp.is_empty() && op.is_none(), "nothing folded before T names nothing");

        let mut seeded = state.clone();
        std::sync::Arc::make_mut(&mut seeded.first_folds).insert(hex::encode(cp1.content_hash()), 0);
        let (w, _, _) = WitnessDesk::default().answer(&store(), &seeded, &view, &ask("n4", 3_000), &asker, &other, NOW).expect("answered");
        assert_eq!(w.folded_age_ms, -1, "the upgrade's seed is 'before the 0.14 update'");
    }

    /// C18: witness asks are refused to a device the view does not count for the owner,
    /// answered once per asker device per 10 minutes, and malformed asks get nothing.
    #[test]
    fn witness_asks_are_bounded_and_refused_to_an_uncounted_asker() {
        let (state, view, _, _, phone, _) = crate::crdt::settle::tests::witness_world();
        let asker = phone.peer_id();
        let me = keys(30).0;
        let mut desk = WitnessDesk::default();
        assert!(desk.answer(&store(), &state, &view, &ask("n1", 3_000), &keys(32).1, &me, NOW).is_none(), "an uncounted asker");
        assert!(desk.answer(&store(), &state, &view, &ask("bad\nnonce", 3_000), &asker, &me, NOW).is_none(), "a nonce out of shape");
        assert!(desk.answer(&store(), &state, &view, &WitnessAsk { nonce: "n".into(), t_age_ms: -1 }, &asker, &me, NOW).is_none(), "a T in the future");
        assert!(desk.answer(&store(), &state, &view, &ask("n1", 3_000), &asker, &me, NOW).is_some());
        assert!(desk.answer(&store(), &state, &view, &ask("n2", 3_000), &asker, &me, NOW + 1_000).is_none(), "once per 10 minutes");
        assert!(desk.answer(&store(), &state, &view, &ask("n3", 3_000), &asker, &me, NOW + ANSWER_EVERY_MS).is_some(), "then again");
    }

    /// A fresh install keeps only a witness that answers its own ask, from the device it
    /// names, whose signature and named content check.
    #[test]
    fn only_a_witness_answering_our_ask_from_its_signer_is_kept() {
        let (state, view, cp1, thief_cp, phone, owner) = crate::crdt::settle::tests::witness_world();
        let us = phone.peer_id();
        let me = keys(30).0;
        let (w, op, _) = WitnessDesk::default().answer(&store(), &state, &view, &ask("n1", 3_000), &us, &me, NOW).unwrap();
        let mut desk = WitnessDesk::default();
        desk.set_identity(&owner);
        desk.receive(&me.peer_id(), w.clone(), op.clone(), vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "an answer to no ask of ours");
        desk.asked(&us, &me.peer_id(), &state.server_id, "n1", w.t_age_ms, NOW);
        desk.receive(&keys(33).1, w.clone(), op.clone(), vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "relayed by a device it does not name");
        let mut forged = w.clone();
        forged.cp = hex::encode(thief_cp.content_hash());
        desk.receive(&me.peer_id(), forged, Some(thief_cp.clone()), vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "a changed field breaks the signature");
        desk.receive(&me.peer_id(), w.clone(), Some(thief_cp.clone()), vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "content that is not the named checkpoint");
        let mut aged = w.clone();
        aged.t_age_ms += 1;
        desk.receive(&me.peer_id(), aged, op.clone(), vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "an age our ask did not name");
        let (signed_other_age, other_op, _) = WitnessDesk::default().answer(&store(), &state, &view, &ask("n1", 2_000), &us, &me, NOW).unwrap();
        assert!(signed_other_age.verifies());
        desk.receive(&me.peer_id(), signed_other_age, other_op, vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "a well-signed witness to an age our ask did not name");
        let other = keys(34).0;
        let (unasked, unasked_op, _) = WitnessDesk::default().answer(&store(), &state, &view, &ask("n1", 3_000), &us, &other, NOW).unwrap();
        desk.receive(&other.peer_id(), unasked, unasked_op, vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty(), "a well-signed witness from a device the nonce never went to");
        let elsewhere = CpWitness::sign("zz", &us, &WitnessAsk { nonce: w.nonce.clone(), t_age_ms: w.t_age_ms }, w.cp.clone(), w.folded_age_ms, &me).unwrap();
        desk.receive(&me.peer_id(), elsewhere, None, vec![], Some(&state), NOW);
        assert!(desk.taken(&state.server_id).is_empty() && desk.taken("zz").is_empty(), "a well-signed witness for a server our ask did not name");
        desk.receive(&me.peer_id(), w.clone(), op, vec![], Some(&state), NOW);
        assert_eq!(desk.taken(&state.server_id).len(), 1, "the witness is kept");
        assert_eq!(desk.held_content(&state.server_id, &hex::encode(cp1.content_hash())).map(|o| o.hlc.clone()), Some(cp1.hlc));
    }

    fn facts(entries: &[(&str, u64, &[&str], &[&str])]) -> HashMap<String, CpFacts> {
        entries
            .iter()
            .map(|(id, generation, lineage, members)| {
                let hlc = crate::crdt::hlc::HlcTimestamp { physical_ms: *generation * 1_000, counter: 0, actor: "o".into() };
                let f = CpFacts { generation: *generation, hlc, lineage: std::sync::Arc::new(lineage.iter().map(|l| l.to_string()).collect()), members: std::sync::Arc::new(members.iter().map(|m| m.to_string()).collect()) };
                (id.to_string(), f)
            })
            .collect()
    }

    fn seen(identity: &str, cp: &str, age: i64) -> Seen {
        Seen { identity: identity.into(), cp: cp.into(), folded_age_ms: age, received_ms: 1_000_000 }
    }

    /// Review 3: thief checkpoints (the stolen owner device signs them, its own device
    /// proof) named by puppet identities fill the 16 held slots, each named by as many
    /// asked identities as the honest point X or more: X's only content is evicted, and an
    /// honest member's new answer carrying X never brings it back. Puppets are asked by
    /// the real `due_asks` (union list, three devices per identity per round; a puppet is
    /// not counted, so asked again every ten minutes, and new devices answer each time).
    fn review3_run(puppets: usize) -> (bool, bool, Vec<usize>, usize) {
        use crate::crdt::testkeys::keys_n;
        let (state, cp1, phone, owner, junk) = crate::crdt::settle::tests::thief_checkpoints(16);
        let us = phone.peer_id();
        let sid = state.server_id.clone();
        let x = hex::encode(cp1.content_hash());
        for j in &junk {
            assert!(j.author == owner && j.server_id == sid && j.proven_device().is_some() && j.verify_author().is_ok(), "precondition: a thief checkpoint the hold rule takes: author {} server {} ({sid}) dev {:?} verify {:?} payload cp {}", j.author == owner, j.server_id, j.proven_device(), j.verify_author().is_ok(), matches!(j.payload, crate::crdt::operations::CrdtPayload::ServerCheckpoint { .. }));
        }
        let size = |op: &CrdtOp| serde_json::to_string(op).unwrap().len();
        // device id -> (keys_n index, junk index or None for X)
        let mut dev: HashMap<String, (u32, Option<usize>)> = HashMap::new();
        let honest: Vec<(String, String)> = (0..2u32).map(|i| {
            let (id, d) = (keys_n(2_000 + i).1, keys_n(2_100 + i).1);
            dev.insert(d.clone(), (2_100 + i, None));
            (id, d)
        }).collect();
        let per = 3 * 7;
        let puppet: Vec<(String, Vec<String>)> = (0..puppets as u32).map(|p| {
            let id = keys_n(3_000 + p).1;
            let ds = (0..per as u32).map(|k| {
                let n = 4_000 + p * 100 + k;
                let d = keys_n(n).1;
                dev.insert(d.clone(), (n, Some(k as usize % 16)));
                d
            }).collect();
            (id, ds)
        }).collect();
        let mut desk = WitnessDesk::default();
        desk.set_identity(&owner);
        desk.recover(&sid, KEPT_T);
        let mut members: Vec<(String, MemberSource)> = honest.iter().map(|(m, _)| (m.clone(), MemberSource::Contact)).collect();
        members.extend(puppet.iter().map(|(m, _)| (m.clone(), MemberSource::JoinAnswer)));
        desk.note_members(&sid, members);
        let mut evicted_at = None;
        for round in 0..7usize {
            let now = NOW + round as i64 * ANSWER_EVERY_MS;
            let devices_of = |m: &str| -> Vec<String> {
                if let Some((_, d)) = honest.iter().find(|(i, _)| i == m) {
                    return vec![d.clone()];
                }
                puppet.iter().find(|(i, _)| i == m).map(|(_, ds)| ds[round * 3..round * 3 + 3].to_vec()).unwrap_or_default()
            };
            let asks = desk.due_asks(&sid, &[], &devices_of, &owner, &us, now);
            for (to, ask) in asks {
                let (n, j) = dev[&to];
                let op = match j { None => cp1.clone(), Some(j) => junk[j].clone() };
                let w = CpWitness::sign(&sid, &us, &ask, hex::encode(op.content_hash()), 0, &keys_n(n).0).unwrap();
                desk.receive(&to, w, Some(op), vec![], Some(&state), now + 10);
                if evicted_at.is_none() && desk.held_content(&sid, &x).is_none() {
                    evicted_at = Some(round);
                }
            }
        }
        let evicted = evicted_at.is_some();
        let back = desk.held_content(&sid, &x).is_some();
        hollow_log!("[REVIEW3] puppets={puppets} X bytes={} junk bytes={:?} evicted_at_round={evicted_at:?} X held at the end={back} held={}", size(&cp1), junk.iter().map(size).collect::<Vec<_>>(), desk.held(&sid).len());
        (evicted, back, junk.iter().map(size).collect(), size(&cp1))
    }

    #[test]
    fn review3_puppet_named_thief_checkpoints_never_evict_the_honest_point() {
        let (evicted, back, _, _) = review3_run(3);
        assert!(!evicted && back, "thief checkpoints named by 3 puppet identities evicted the honest point named by 2 honest members (evicted={evicted}, held at the end={back})");
    }

    #[test]
    fn review3_tie_by_size_with_as_many_puppets_as_honest_namers() {
        let (evicted, back, junk, x) = review3_run(2);
        assert!(!evicted && back, "2 puppet identities, as many as X's honest namers, evicted X by the size tie-break (X {x} bytes, junk {junk:?})");
    }

    /// A record flood, live: 11 puppet identities answer first, three devices each, naming
    /// 16 records two devices apiece; the one honest member's device names its own record
    /// last. Each asked identity is charged one record, so the honest one is kept (and
    /// checkable). Before, records were ranked by the DEVICES naming them, 16 at most, and
    /// a new one took a place only from a record named once: the honest record never got in.
    #[test]
    fn a_record_flood_never_keeps_an_honest_record_out() {
        use crate::crdt::testkeys::keys_n;
        let (sid, t_ms, now) = ("r", 3_000, 10_000);
        let (us, owner) = (keys_n(1_000).1, keys_n(1_001).1);
        let (honest, honest_dev) = (keys_n(2_000).1, keys_n(2_100).0);
        let puppets: Vec<(String, Vec<NativeKeypair>)> = (0..11u32).map(|p| (keys_n(3_000 + p).1, (0..3).map(|d| keys_n(4_000 + p * 10 + d).0).collect())).collect();
        let ids_of = |n: u32| vec![format!("{:064x}", 2 * n + 1), format!("{:064x}", 2 * n + 2)];
        let mut desk = WitnessDesk::default();
        desk.recover(sid, t_ms);
        let mut members: Vec<(String, MemberSource)> = puppets.iter().map(|(m, _)| (m.clone(), MemberSource::JoinAnswer)).collect();
        members.push((honest.clone(), MemberSource::JoinAnswer));
        desk.note_members(sid, members);
        let devices_of = |m: &str| -> Vec<String> {
            if m == honest {
                return vec![honest_dev.peer_id()];
            }
            puppets.iter().find(|(p, _)| p == m).map(|(_, ds)| ds.iter().map(|d| d.peer_id()).collect()).unwrap_or_default()
        };
        let key_of = |d: &str| puppets.iter().flat_map(|(_, ds)| ds.iter()).chain(std::iter::once(&honest_dev)).find(|k| k.peer_id() == d).unwrap();
        let asks = desk.due_asks(sid, &[], &devices_of, &owner, &us, now);
        assert_eq!(asks.len(), 34, "precondition: every device is asked");
        let mut k = 0u32;
        for (to, ask) in asks {
            let ids = if to == honest_dev.peer_id() {
                ids_of(100)
            } else {
                k += 1;
                ids_of(((k - 1) / 2).min(15))
            };
            let w = CpWitness::sign_with(sid, &us, &ask, String::new(), crate::crdt::record::record_id(sid, &ids), 5, key_of(&to)).unwrap();
            desk.receive(&to, w, None, ids, None, now + 10);
        }
        let honest_rec = crate::crdt::record::record_id(sid, &ids_of(100));
        assert!(desk.taken(sid).iter().any(|t| t.witness.rec == honest_rec), "precondition: the honest witness is taken");
        assert!(desk.record_ids(sid, &honest_rec).is_some(), "the honest member's record was kept out by puppet records");
    }

    /// Review F5b item 1: on a server without a point before T, two puppets naming one
    /// get no pick while a member a contact or a friend's entry lists answers none.
    #[test]
    fn a_counted_none_witness_turns_a_puppet_pick_into_the_list() {
        let f = facts(&[("x", 1, &[], &["p1", "p2", "h1", "h2"])]);
        let w = [seen("p1", "x", 5), seen("p2", "x", 5), seen("h1", "", 0), seen("h2", "", 0)];
        assert_eq!(judge(&w, &f, &|_| false).pick.as_deref(), Some("x"), "control: no listed none, the puppets' point is the pick");
        let j = judge(&w, &f, &|m| m == "h1");
        assert_eq!(j.pick, None, "a listed member's none leaves only the dated list");
        assert_eq!(j.points.len(), 1, "the point is still listed");
        assert_eq!(judge(&w[..2], &f, &|m| m == "h1").pick.as_deref(), Some("x"), "a listed identity that never answered blocks nothing");
    }

    /// Only a contact or a friend's entry lists a member for item 1, never a content or a
    /// join answer (puppets fill those).
    #[test]
    fn only_contacts_and_friend_entries_list_a_member() {
        let mut desk = WitnessDesk::default();
        desk.note_members("s", vec![("c".into(), MemberSource::Contact), ("f".into(), MemberSource::FriendEntry), ("j".into(), MemberSource::JoinAnswer), ("n".into(), MemberSource::NamedInContent)]);
        assert!(desk.listed("s", "c") && desk.listed("s", "f"));
        assert!(!desk.listed("s", "j") && !desk.listed("s", "n") && !desk.listed("t", "c"));
    }

    /// Steps 3 to 6: honest members on one line pick the newest point two of them support.
    #[test]
    fn honest_witnesses_on_one_line_pick_the_newest_supported_point() {
        let f = facts(&[("a", 1, &[], &["h1", "h2", "h3"]), ("b", 2, &["a"], &["h1", "h2", "h3"])]);
        let j = judge(&[seen("h1", "b", 10), seen("h2", "b", 10), seen("h3", "a", 50)], &f, &|_| false);
        assert_eq!(j.pick.as_deref(), Some("b"));
        assert_eq!(j.points.iter().map(|p| p.cp.as_str()).collect::<Vec<_>>(), ["b", "a"], "newest first");
        assert_eq!(j.points[0].named_by, ["h1", "h2"]);
        assert_eq!(j.points[1].date_ms, Some(1_000_000 - 50));
        let j = judge(&[seen("h1", "b", 10), seen("h3", "a", 50)], &f, &|_| false);
        assert_eq!(j.pick.as_deref(), Some("a"), "one supporter of b is no candidate; a has two");
        assert!(judge(&[seen("h1", "b", 10)], &f, &|_| false).pick.is_none(), "a lone witness is never a pick, continuous or not");
    }

    /// R31-1: puppets naming a thief line on top of an honest checkpoint never make it the
    /// pick past two honest witnesses, also through an intermediate puppet checkpoint.
    #[test]
    fn a_puppet_line_on_top_of_the_honest_point_is_never_the_pick() {
        let f = facts(&[
            ("ch", 1, &[], &["h1", "h2"]),
            ("y", 2, &["ch"], &["h1", "h2", "p1", "p2"]),
            ("xt", 3, &["y", "ch"], &["p1", "p2", "p3"]),
        ]);
        let w = [seen("h1", "ch", 9), seen("h2", "ch", 9), seen("p1", "y", 1), seen("p2", "xt", 1), seen("p3", "xt", 1)];
        assert_eq!(judge(&w, &f, &|_| false).pick.as_deref(), Some("ch"));
        // Without the honest witnesses the puppets pick their own line (section 17); p3,
        // never a member of y, cannot carry xt past it.
        assert_eq!(judge(&w[2..], &f, &|_| false).pick.as_deref(), Some("y"));
    }

    /// R3-8: two continuous candidates off one line make the choice ambiguous: no pick,
    /// every point listed.
    #[test]
    fn two_lines_are_ambiguous_and_list_every_point() {
        let f = facts(&[("a", 1, &[], &["m1", "m2", "m3", "m4"]), ("b", 2, &["a"], &["m1", "m2", "m3", "m4"]), ("c", 2, &["a"], &["m1", "m2", "m3", "m4"])]);
        let j = judge(&[seen("m1", "b", 1), seen("m2", "b", 1), seen("m3", "c", 1), seen("m4", "c", 1)], &f, &|_| false);
        assert_eq!(j.pick, None);
        assert_eq!(j.points.len(), 2);
        assert_eq!(j.counted.len(), 4);
    }

    /// Continuity (step 5): a point named off the candidate's line leaves no pick, even
    /// with a single candidate that two members support.
    #[test]
    fn a_point_named_off_the_line_leaves_no_pick() {
        let f = facts(&[("a", 1, &[], &["m1", "m2", "m3"]), ("b", 2, &["a"], &["m1", "m2", "m3"]), ("c", 2, &["a"], &["m1", "m2", "m3"])]);
        let j = judge(&[seen("m1", "b", 1), seen("m2", "b", 1), seen("m3", "c", 1)], &f, &|_| false);
        assert_eq!(j.pick, None, "{j:?}");
        assert_eq!(j.points.len(), 2);
    }

    /// Step 1: one witness per identity (the greatest on one line, else the oldest), and a
    /// witness counts only for a member of the state it names; -1 dates nothing.
    #[test]
    fn one_witness_per_identity_from_members_only() {
        let f = facts(&[("a", 1, &[], &["m1", "m2"]), ("b", 2, &["a"], &["m1", "m2"]), ("c", 2, &["a"], &["m1", "m2"])]);
        let j = judge(&[seen("m1", "a", 5), seen("m1", "b", 5), seen("m2", "b", 5)], &f, &|_| false);
        assert_eq!(j.pick.as_deref(), Some("b"), "m1's devices agree on a line: its greatest counts");
        let j = judge(&[seen("m1", "b", 5), seen("m1", "c", 5), seen("m2", "b", 5)], &f, &|_| false);
        assert!(j.points.iter().any(|p| p.cp == "a" || p.named_by.contains(&"m1".to_string()) && p.cp != "c"), "{j:?}");
        assert!(!j.points.iter().any(|p| p.cp == "c"), "m1's devices off one line: its oldest counts");
        let j = judge(&[seen("m1", "a", 1), seen("m1", "b", 1 + LINE_AGE_MS + 1), seen("m2", "b", 5)], &f, &|_| false);
        assert!(j.points.iter().find(|p| p.cp == "a").is_some_and(|p| p.named_by == ["m1"]), "ages far apart: the oldest");
        let j = judge(&[seen("stranger", "a", 1), seen("m1", "a", -1), seen("m2", "", 0)], &f, &|_| false);
        assert!(!j.counted.contains("stranger") && j.counted.contains("m2"), "a non-member counts nothing, a none-held witness counts");
        assert_eq!(j.points[0].date_ms, None, "a seeded record is undated");
        assert!(judge(&[seen("m1", "zz", 1)], &f, &|_| false).counted.is_empty(), "a content that did not check");
    }

    /// Step 7 and the chooser: progress until every asked identity answered or the wait
    /// ran out, choices only among named points after it, asks bounded and paced.
    #[test]
    fn the_restore_waits_then_offers_only_named_points() {
        let mut desk = WitnessDesk::default();
        desk.recover("s", 5_000);
        assert_eq!(desk.stage("s", 0), Some(Stage::Checking));
        let devices = |m: &str| vec![format!("{m}-dev")];
        desk.note_members("s", vec![("h1".into(), MemberSource::Contact), ("h2".into(), MemberSource::FriendEntry), ("me".into(), MemberSource::Contact)]);
        let asks = desk.due_asks("s", &["h3".into()], &devices, "me", "my-dev", 10_000);
        assert_eq!(asks.iter().map(|(d, _)| d.as_str()).collect::<Vec<_>>(), ["h1-dev", "h2-dev", "h3-dev"], "never ourselves");
        assert!(asks.iter().all(|(_, a)| a.t_age_ms == 5_000));
        assert!(desk.due_asks("s", &[], &devices, "me", "my-dev", 20_000).is_empty(), "asked once per 10 minutes");
        assert_eq!(desk.stage("s", 20_000), Some(Stage::Checking));
        assert!(desk.choose("s", None, 20_000).is_err(), "no choice before the wait ends");
        let f = facts(&[("a", 1, &[], &["h1", "h2", "h3"])]);
        desk.update("s", judge(&[seen("h1", "a", 1), seen("h2", "a", 1)], &f, &|_| false), 30_000);
        assert_eq!(desk.stage("s", 30_000), Some(Stage::Waiting), "a pick waits W for more");
        assert_eq!(desk.stage("s", 30_000 + WAIT_MS), Some(Stage::Pick));
        assert!(desk.choose("s", Some("zz".into()), 70_000).is_err(), "only a named point");
        desk.choose("s", Some("a".into()), 70_000).expect("a named point");
        assert!(desk.choose("s", None, 70_001).is_err(), "one choice at a time");
        assert!(desk.due_asks("s", &[], &devices, "me", "my-dev", 10_000 + ANSWER_EVERY_MS).is_empty(), "no asks once chosen");
        desk.finish("s");
        assert_eq!(desk.stage("s", 80_000), Some(Stage::Done));

        let mut lone = WitnessDesk::default();
        lone.recover("t", 5_000);
        lone.note_members("t", vec![("h1".into(), MemberSource::Contact)]);
        lone.due_asks("t", &[], &devices, "me", "my-dev", 10_000);
        assert_eq!(lone.stage("t", 10_000 + WAIT_MAX_MS), Some(Stage::NobodyReachable), "nobody answered in two minutes");
        let mut cap = WitnessDesk::default();
        cap.recover("u", 5_000);
        cap.note_members("u", (0..200).map(|i| (format!("m{i}"), MemberSource::JoinAnswer)).collect());
        let named: Vec<String> = (0..200).map(|i| format!("n{i}")).collect();
        assert_eq!(cap.due_asks("u", &named, &devices, "me", "my-dev", 10_000).len(), super::super::union_list::MAX_ASKED);
        assert!(cap.due_asks("u", &named, &devices, "me", "my-dev", 10_000 + ANSWER_EVERY_MS).len() <= super::super::union_list::MAX_ASKED);
        assert!(lone.choose("t", None, 10_000 + WAIT_MAX_MS).is_err(), "\"I don't know\" with nobody naming anything");
        let mut unsure = WitnessDesk::default();
        unsure.recover("v", 0);
        assert_eq!(unsure.stage("v", 1), Some(Stage::Points), "T unknown: only \"I don't know\"");
        assert!(unsure.due_asks("v", &named, &devices, "me", "my-dev", 1).is_empty());
    }

    /// Item 9 (Vitalik, 0.14.3): when every member that answered named nothing, the
    /// server waits for a member that does. "I don't know" is never offered; a member that
    /// named nothing is asked again when a device of its comes online (once its last answer
    /// is ten minutes old) and every few hours, and one naming a point then ends the wait.
    #[test]
    fn a_restore_nobody_named_a_point_for_waits_and_asks_again() {
        let mut desk = WitnessDesk::default();
        desk.recover("s", 5_000);
        let devices = |m: &str| vec![format!("{m}-dev")];
        desk.note_members("s", vec![("h1".into(), MemberSource::Contact), ("h2".into(), MemberSource::FriendEntry)]);
        assert_eq!(desk.due_asks("s", &[], &devices, "me", "my-dev", 10_000).len(), 2);
        let f = facts(&[("a", 1, &[], &["h1", "h2"])]);
        desk.update("s", judge(&[seen("h1", "", 0), seen("h2", "", 0)], &f, &|_| false), 20_000);
        assert_eq!(desk.stage("s", 20_000), Some(Stage::WaitingForMember), "every asked member named nothing");
        assert!(desk.choose("s", None, 20_000).is_err(), "\"I don't know\" was offered with nothing named");
        desk.peer_arrived("h1");
        assert!(desk.due_asks("s", &[], &devices, "me", "my-dev", 30_000).is_empty(), "asked again inside the witness's ten minutes");
        let again = desk.due_asks("s", &[], &devices, "me", "my-dev", 10_000 + ANSWER_EVERY_MS);
        assert_eq!(again.iter().map(|(d, _)| d.as_str()).collect::<Vec<_>>(), ["h1-dev"], "a device of h1 came online: h1 is asked again, h2 not yet");
        assert!(desk.due_asks("s", &[], &devices, "me", "my-dev", 20_000 + ANSWER_EVERY_MS).is_empty(), "one ask per arrival");
        let later = desk.due_asks("s", &[], &devices, "me", "my-dev", 10_000 + NONE_REASK_MS);
        assert_eq!(later.iter().map(|(d, _)| d.as_str()).collect::<Vec<_>>(), ["h2-dev"], "h2 is asked again after the long gap");
        desk.update("s", judge(&[seen("h1", "a", 1), seen("h2", "a", 1)], &f, &|_| false), 10_000 + NONE_REASK_MS);
        assert_eq!(desk.stage("s", 10_000 + NONE_REASK_MS), Some(Stage::Pick), "a named point ends the wait");
        assert!(desk.due_asks("s", &[], &devices, "me", "my-dev", 10_000 + 3 * NONE_REASK_MS).is_empty(), "nobody is asked again once a point is named");
    }

    /// Part B: a v2 witness still verifies as before; a record's witness signs the v3
    /// text over its id, names no checkpoint beside it, and its ids must recompute it.
    #[test]
    fn a_v2_witness_still_verifies_and_a_v3_record_binds_its_id() {
        let me = keys(30).0;
        let asker = keys(31).1;
        let a = ask("n1", 3_000);
        let v2 = CpWitness::sign("s", &asker, &a, String::new(), 0, &me).unwrap();
        assert!(v2.verifies() && signed_text(&v2).starts_with(WITNESS_TAG), "v2 unchanged");
        let ids = vec!["a".repeat(64), "b".repeat(64)];
        let rec = crate::crdt::record::record_id("s", &ids);
        let v3 = CpWitness::sign_with("s", &asker, &a, String::new(), rec.clone(), 5, &me).unwrap();
        assert!(v3.verifies() && signed_text(&v3).starts_with(WITNESS_REC_TAG));
        let mut swapped = v3.clone();
        swapped.rec = crate::crdt::record::record_id("s", &ids[..1]);
        assert!(!swapped.verifies(), "the signature binds the record");
        let mut stripped = v3.clone();
        stripped.rec.clear();
        assert!(!stripped.verifies(), "nor reads as a v2 witness naming none");
        assert!(CpWitness::sign_with("s", &asker, &a, "c".repeat(64), rec.clone(), 5, &me).is_none(), "a checkpoint and a record at once");
        assert!(CpWitness::sign_with("s", &asker, &a, String::new(), "X".repeat(64), 5, &me).is_none(), "a record id out of shape");
        let json = serde_json::to_string(&v2).unwrap();
        assert!(!json.contains("\"rec\""), "a v2 witness carries no record field");

        let mut desk = WitnessDesk::default();
        assert!(desk.asked(&asker, &me.peer_id(), "s", "n1", a.t_age_ms, NOW));
        desk.receive(&me.peer_id(), v3.clone(), None, ids[..1].to_vec(), None, NOW);
        assert!(desk.taken("s").is_empty(), "ids that do not recompute the record");
        desk.receive(&me.peer_id(), v3.clone(), None, vec![ids[1].clone(), ids[0].clone()], None, NOW);
        assert!(desk.taken("s").is_empty(), "ids out of order");
        desk.receive(&me.peer_id(), v2.clone(), None, ids.clone(), None, NOW);
        assert!(desk.taken("s").is_empty(), "ids beside a witness naming no record");
        desk.receive(&me.peer_id(), v3, None, ids.clone(), None, NOW);
        assert_eq!(desk.taken("s").len(), 1);
        assert_eq!(desk.record_ids("s", &rec), Some(ids.as_slice()));
    }

    /// T of [`desk_with_a_taken_witness`]'s restore.
    pub(crate) const KEPT_T: i64 = 3_000;

    /// A taken witness for a restore from T = [`KEPT_T`].
    pub(crate) struct TakenWorld {
        pub(crate) desk: WitnessDesk,
        pub(crate) sid: String,
        pub(crate) us: String,
        pub(crate) owner: String,
        pub(crate) member_dev: String,
        pub(crate) member: NativeKeypair,
        pub(crate) w: CpWitness,
        pub(crate) cp1: CrdtOp,
        pub(crate) thief_cp: CrdtOp,
        pub(crate) state: ServerState,
    }

    /// A restore from T = [`KEPT_T`] that asked one member's device at `NOW` and took its
    /// witness naming cp1 (carried, held, checked) at `NOW + 100`.
    pub(crate) fn desk_with_a_taken_witness() -> TakenWorld {
        let (state, view, cp1, thief_cp, phone, owner) = crate::crdt::settle::tests::witness_world();
        let sid = state.server_id.clone();
        let us = phone.peer_id();
        let (member, member_dev, _) = keys(30);
        let mut desk = WitnessDesk::default();
        desk.set_identity(&owner);
        desk.recover(&sid, KEPT_T);
        desk.note_members(&sid, vec![(keys(40).1, MemberSource::Contact)]);
        let asks = desk.due_asks(&sid, &[], &|_| vec![member_dev.clone()], &owner, &us, NOW);
        let (to, a) = asks.into_iter().next().expect("the member is asked");
        let (w, op, _) = WitnessDesk::default().answer(&store(), &state, &view, &a, &us, &member, NOW).expect("answered");
        desk.receive(&to, w.clone(), op, vec![], Some(&state), NOW + 100);
        assert_eq!(desk.taken(&sid).len(), 1, "precondition: the witness is taken");
        assert!(desk.held_content(&sid, &w.cp).is_some(), "precondition: its content is held");
        desk.keep_contents(&sid, [w.cp.clone()].into());
        TakenWorld { desk, sid, us, owner, member_dev, member, w, cp1, thief_cp, state }
    }

    fn kept_row(desk: &WitnessDesk, sid: &str) -> KeptRestore {
        serde_json::from_str(&serde_json::to_string(&desk.kept(sid).unwrap()).unwrap()).unwrap()
    }

    /// A restart keeps the witnesses a restore took, since a member answers one asking
    /// device once per 10 minutes. They come back only while the server restores from the
    /// same T, for the device that asked, and only as they passed every receipt check: a
    /// kept answer changed in any field the check reads, or dated outside its ask, is
    /// dropped, and a kept content is held again only under its own id.
    #[test]
    fn kept_witnesses_come_back_after_a_restart_only_as_they_were_taken() {
        let TakenWorld { mut desk, sid, us, owner, member_dev, member, w, cp1, thief_cp, state } = desk_with_a_taken_witness();
        assert!(desk.take_dirty(&sid), "a taken witness is due to be kept");
        let row = kept_row(&desk, &sid);
        let contents = vec![(w.cp.clone(), cp1.clone())];
        let fresh = |t: i64| {
            let mut d = WitnessDesk::default();
            d.set_identity(&owner);
            d.recover(&sid, t);
            d.note_members(&sid, vec![(keys(40).1, MemberSource::Contact)]);
            d
        };
        let later = NOW + 60_000;

        let mut back = fresh(KEPT_T);
        assert!(back.restore_kept(&sid, &us, row.clone(), Vec::new(), contents.clone(), Some(&state), later));
        assert_eq!(back.taken(&sid).len(), 1, "the kept witness did not come back");
        let t = &back.taken(&sid)[0];
        assert_eq!((&t.witness, t.received_ms), (&w, NOW + 100));
        assert_eq!(back.held_content(&sid, &w.cp).map(|o| o.hlc.clone()), Some(cp1.hlc.clone()), "its content came back with it");
        assert!(!back.take_dirty(&sid), "what was just loaded is not written again");
        let (rewrite, gone) = back.take_content_changes(&sid);
        assert!(rewrite.is_empty() && gone.is_empty(), "a loaded content is written again");
        assert!(back.due_asks(&sid, &[], &|_| vec![member_dev.clone()], &owner, &us, later).is_empty(), "the member was asked again inside its ten minutes");

        let none = |d: &WitnessDesk| d.taken(&sid).is_empty();
        let mut moved = fresh(KEPT_T + 1);
        assert!(!moved.restore_kept(&sid, &us, row.clone(), Vec::new(), contents.clone(), Some(&state), later) && none(&moved), "a restore moved to another T took the old answers");
        let mut idle = WitnessDesk::default();
        assert!(!idle.restore_kept(&sid, &us, row.clone(), Vec::new(), contents.clone(), Some(&state), later) && none(&idle), "a server no longer restored took answers");
        let mut other = fresh(KEPT_T);
        assert!(other.restore_kept(&sid, &keys(33).1, row.clone(), Vec::new(), contents.clone(), Some(&state), later) && none(&other), "answers to another device's asks");

        let mut changed: Vec<(&str, KeptRestore)> = Vec::new();
        let mut r = row.clone();
        r.answers[0].witness.cp = hex::encode(thief_cp.content_hash());
        changed.push(("a changed field breaks the signature", r));
        let mut r = row.clone();
        r.answers[0].witness = CpWitness::sign("zz", &us, &WitnessAsk { nonce: w.nonce.clone(), t_age_ms: w.t_age_ms }, w.cp.clone(), w.folded_age_ms, &member).unwrap();
        changed.push(("a well-signed answer for another server", r));
        let mut r = row.clone();
        r.answers[0].nonce = "another".into();
        changed.push(("an answer to another nonce", r));
        let mut r = row.clone();
        r.answers[0].device = keys(34).1;
        changed.push(("an ask that went to another device", r));
        let mut r = row.clone();
        r.answers[0].t_age_ms += 1;
        changed.push(("an age our ask did not name", r));
        let mut r = row.clone();
        r.answers[0].asked_ms += 1;
        changed.push(("an ask made for another T", r));
        let mut r = row.clone();
        r.answers[0].received_ms = NOW - 1;
        changed.push(("an answer from before its ask", r));
        for (why, r) in changed {
            let mut d = fresh(KEPT_T);
            assert!(d.restore_kept(&sid, &us, r, Vec::new(), contents.clone(), Some(&state), later) && none(&d), "{why}");
            assert!(d.held_content(&sid, &w.cp).is_none(), "{why}: its content was held with no answer naming it");
        }
        let mut early = fresh(KEPT_T);
        assert!(early.restore_kept(&sid, &us, row.clone(), Vec::new(), contents.clone(), Some(&state), NOW) && none(&early), "an answer from our future");
        let mut d = fresh(KEPT_T);
        assert!(d.restore_kept(&sid, &us, row.clone(), Vec::new(), vec![(w.cp.clone(), thief_cp.clone())], Some(&state), later));
        assert!(d.held_content(&sid, &w.cp).is_none(), "a content that is not the one named was held under its id");
        assert_eq!(d.take_content_changes(&sid).1, vec![w.cp.clone()], "its row goes");

        desk.finish(&sid);
        assert!(desk.kept(&sid).is_none(), "a finished restore keeps nothing");
        assert!(!desk.restore_kept(&sid, &us, row, Vec::new(), contents, Some(&state), later) && none(&desk), "a finished restore took answers back");
    }

    /// A kept restore takes back one answer per witness device, at most
    /// [`TAKEN_PER_SERVER`], as the live receipt does.
    #[test]
    fn kept_witnesses_are_bounded_one_per_device() {
        let us = keys(31).1;
        let t_age_ms = NOW - KEPT_T;
        let answer = |n: u32| {
            let (kp, dev, _) = crate::crdt::testkeys::keys_n(n);
            let a = WitnessAsk { nonce: format!("n{n}"), t_age_ms };
            let witness = CpWitness::sign("s", &us, &a, String::new(), 0, &kp).expect("well-formed");
            KeptAnswer { witness, nonce: a.nonce, device: dev, t_age_ms, asked_ms: NOW, identity: String::new(), received_ms: NOW }
        };
        let mut answers = vec![answer(0)];
        answers.extend((0..TAKEN_PER_SERVER as u32 + 10).map(answer));
        let mut desk = WitnessDesk::default();
        desk.recover("s", KEPT_T);
        assert!(desk.restore_kept("s", &us, KeptRestore { t_ms: KEPT_T, answers, ..Default::default() }, Vec::new(), Vec::new(), None, NOW));
        let taken = desk.taken("s");
        assert_eq!(taken.len(), TAKEN_PER_SERVER, "more answers than a server takes");
        let devices: std::collections::HashSet<&str> = taken.iter().map(|t| t.witness.by.as_str()).collect();
        assert_eq!(devices.len(), taken.len(), "two answers of one device");
    }

    /// Every identity the restore asked comes back with its ask time, answered or not, so
    /// a restart neither asks it again inside its ten minutes nor ends the wait early; only
    /// identity-shaped ones, never from our future, at most `MAX_ASKED`.
    #[test]
    fn a_kept_restore_keeps_every_asked_identity() {
        let us = keys(31).1;
        let silent = keys(41).1;
        let mut desk = WitnessDesk::default();
        desk.recover("s", KEPT_T);
        desk.note_members("s", vec![(silent.clone(), MemberSource::Contact)]);
        let asked = vec![(silent.clone(), NOW), ("not an id".into(), NOW), (keys(42).1, NOW + 120_000)];
        let kept = KeptRestore { t_ms: KEPT_T, asked, first_ask_ms: Some(NOW), ..Default::default() };
        assert!(desk.restore_kept("s", &us, kept, Vec::new(), Vec::new(), None, NOW + 60_000));
        let devices = |_: &str| vec![keys(43).1];
        assert_eq!(desk.stage("s", NOW + 60_000), Some(Stage::Checking), "an asked member that has not answered ended the wait");
        assert!(desk.due_asks("s", &[], &devices, "owner", &us, NOW + 60_000).is_empty(), "the silent member was asked again inside its ten minutes");
        assert_eq!(desk.recovering["s"].asked.len(), 1, "an ask from a malformed identity or from our future came back");
        assert_eq!(desk.stage("s", NOW + WAIT_MAX_MS), Some(Stage::NobodyReachable), "the wait restarted from the restart, not the first ask");
        assert_eq!(desk.due_asks("s", &[], &devices, "owner", &us, NOW + ANSWER_EVERY_MS).len(), 1, "then it is asked again");

        let mut asking = WitnessDesk::default();
        asking.recover("s", KEPT_T);
        asking.note_members("s", vec![(silent.clone(), MemberSource::Contact)]);
        assert!(!asking.take_dirty("s"));
        assert_eq!(asking.due_asks("s", &[], &devices, "owner", &us, NOW).len(), 1);
        assert!(asking.take_dirty("s"), "an ask is not kept until an answer arrives");
        assert!(asking.kept("s").unwrap().asked.iter().any(|(m, at)| *m == silent && *at == NOW), "the kept row lacks the ask");

        let many: Vec<(String, i64)> = (0..super::super::union_list::MAX_ASKED as u32 + 6).map(|n| (crate::crdt::testkeys::keys_n(n).1, NOW)).collect();
        let mut desk = WitnessDesk::default();
        desk.recover("s", KEPT_T);
        assert!(desk.restore_kept("s", &us, KeptRestore { t_ms: KEPT_T, asked: many, ..Default::default() }, Vec::new(), Vec::new(), None, NOW));
        assert_eq!(desk.recovering["s"].asked.len(), super::super::union_list::MAX_ASKED, "more asked identities than a restore asks");
    }

    /// Review 2 (f719a893): a point's content is held ONCE per content id, while any taken
    /// witness names it. A puppet that carried it first and then answers anew (it is
    /// asked again after ten minutes) never takes the honest point's content with it,
    /// live or after a restart.
    #[test]
    fn review2_a_puppets_new_answer_never_takes_an_honest_points_content_after_a_restart() {
        let (state, _, cp1, _, phone, owner) = crate::crdt::settle::tests::witness_world();
        let us = phone.peer_id();
        let sid = state.server_id.as_str();
        let cp = hex::encode(cp1.content_hash());
        let t_age_ms = NOW - KEPT_T;
        let (puppet, _, _) = crate::crdt::testkeys::keys_n(1);
        let (honest, _, _) = crate::crdt::testkeys::keys_n(2);
        let sign = |n: &str, cp: String, kp: &NativeKeypair, age: i64| {
            CpWitness::sign(sid, &us, &WitnessAsk { nonce: n.into(), t_age_ms: age }, cp, 0, kp).expect("well-formed")
        };
        let mut desk = WitnessDesk::default();
        desk.set_identity(&owner);
        desk.recover(sid, KEPT_T);
        assert!(desk.asked(&us, &puppet.peer_id(), sid, "p1", t_age_ms, NOW));
        assert!(desk.asked(&us, &honest.peer_id(), sid, "h1", t_age_ms, NOW));
        // The puppet answers first, naming the honest point with its content.
        desk.receive(&puppet.peer_id(), sign("p1", cp.clone(), &puppet, t_age_ms), Some(cp1.clone()), vec![], Some(&state), NOW + 10);
        desk.receive(&honest.peer_id(), sign("h1", cp.clone(), &honest, t_age_ms), Some(cp1.clone()), vec![], Some(&state), NOW + 20);
        assert_eq!(desk.taken(sid).len(), 2, "precondition: both taken");
        assert_eq!(desk.held(sid).len(), 1, "one copy per content id");
        desk.keep_contents(sid, [cp.clone()].into());
        let row: KeptRestore = serde_json::from_str(&serde_json::to_string(&desk.kept(sid).unwrap()).unwrap()).unwrap();

        let reask_at = NOW + ANSWER_EVERY_MS;
        let reanswer = |d: &mut WitnessDesk| {
            let age = reask_at - KEPT_T;
            assert!(d.asked(&us, &puppet.peer_id(), sid, "p2", age, reask_at));
            d.receive(&puppet.peer_id(), sign("p2", String::new(), &puppet, age), None, vec![], None, reask_at + 10);
        };
        let x_checkable = |d: &WitnessDesk| d.held_content(sid, &cp).is_some();

        reanswer(&mut desk);
        assert!(x_checkable(&desk), "live, the puppet's new answer took the honest point's content");

        let mut back = WitnessDesk::default();
        back.set_identity(&owner);
        back.recover(sid, KEPT_T);
        assert!(back.restore_kept(sid, &us, row, Vec::new(), vec![(cp.clone(), cp1.clone())], Some(&state), NOW + 500));
        assert_eq!(back.taken(sid).len(), 2, "precondition: both answers came back");
        assert!(x_checkable(&back), "precondition: X came back");
        reanswer(&mut back);
        assert!(x_checkable(&back), "after a restart the puppet's new answer took the honest point's only content");

        let age = reask_at - KEPT_T;
        assert!(back.asked(&us, &honest.peer_id(), sid, "h2", age, reask_at));
        back.receive(&honest.peer_id(), sign("h2", String::new(), &honest, age), None, vec![], None, reask_at + 20);
        assert!(!x_checkable(&back), "a content no taken witness names is still held");
        assert_eq!(back.take_content_changes(sid).1, vec![cp], "its row is not deleted");
    }

    /// Only a checkpoint of the server our identity signed with a device proof, that
    /// checks as a base and that an asked identity is charged with, is held. When a table
    /// is full the heaviest share (bytes split across the identities naming it) gives way,
    /// the newcomer too; an identity counts once, whatever its devices name.
    #[test]
    fn held_contents_are_ours_bounded_and_fair() {
        let (state, _, cp1, thief_cp, phone, owner) = crate::crdt::settle::tests::witness_world();
        let us = phone.peer_id();
        let sid = state.server_id.clone();
        assert_eq!((cp1.author.as_str(), thief_cp.author.as_str()), (owner.as_str(), owner.as_str()), "precondition");
        let (x, y) = (hex::encode(cp1.content_hash()), hex::encode(thief_cp.content_hash()));
        let t_age_ms = NOW - KEPT_T;
        let mut n = 0u32;
        let mut d = WitnessDesk::default();
        d.set_identity(&owner);
        let (kp, dev, _) = crate::crdt::testkeys::keys_n(999);
        assert!(d.asked(&us, &dev, "other", "o1", t_age_ms, NOW));
        let w = CpWitness::sign("other", &us, &WitnessAsk { nonce: "o1".into(), t_age_ms }, x.clone(), 0, &kp).unwrap();
        d.receive(&dev, w, Some(cp1.clone()), vec![], Some(&state), NOW);
        assert!(d.taken("other").len() == 1 && d.held("other").is_empty(), "a checkpoint of another server");
        let mut name = |d: &mut WitnessDesk, cp: &str, identity: &str, content: Option<CrdtOp>| {
            n += 1;
            let (kp, dev, _) = crate::crdt::testkeys::keys_n(1_000 + n);
            let nonce = format!("q{n}");
            assert!(d.asked(&us, &dev, &sid, &nonce, t_age_ms, NOW));
            d.asked.get_mut(&nonce).unwrap().identity = identity.to_string();
            let w = CpWitness::sign(&sid, &us, &WitnessAsk { nonce, t_age_ms }, cp.to_string(), 0, &kp).unwrap();
            d.receive(&dev, w, content, vec![], Some(&state), NOW + i64::from(n));
        };
        let desk_with = |caps: (usize, usize)| {
            let mut d = WitnessDesk::default();
            d.set_identity(&owner);
            d.recover(&sid, KEPT_T);
            d.held_caps = Some(caps);
            d
        };

        let mut d = desk_with((CONTENTS_MAX, CONTENT_BYTES_MAX));
        d.set_identity(&keys(44).1);
        name(&mut d, &x, "a", Some(cp1.clone()));
        assert!(d.held(&sid).is_empty(), "a checkpoint another identity signed");
        let founding = state.op_log.iter().find(|o| !matches!(o.payload, crate::crdt::operations::CrdtPayload::ServerCheckpoint { .. })).cloned().unwrap();
        let mut d = desk_with((CONTENTS_MAX, CONTENT_BYTES_MAX));
        name(&mut d, &hex::encode(founding.content_hash()), "a", Some(founding));
        assert!(d.held(&sid).is_empty(), "an op that is no checkpoint");
        let no_base = crate::crdt::settle::tests::checkpoint_no_base(&state);
        assert!(no_base.author == owner && no_base.server_id == sid && no_base.proven_device().is_some() && no_base.verify_author().is_ok() && state.base_of_content(&no_base).is_none(), "precondition");
        let mut d = desk_with((CONTENTS_MAX, CONTENT_BYTES_MAX));
        name(&mut d, &hex::encode(no_base.content_hash()), "a", Some(no_base));
        assert!(d.held(&sid).is_empty(), "a checkpoint that is no base took room");

        let size = |op: &CrdtOp| serde_json::to_string(op).unwrap().len();
        let (small, large, small_op, large_op) = if size(&cp1) < size(&thief_cp) { (x.clone(), y.clone(), cp1.clone(), thief_cp.clone()) } else { (y.clone(), x.clone(), thief_cp.clone(), cp1.clone()) };
        let held = |d: &WitnessDesk| d.held(&sid).keys().cloned().collect::<Vec<_>>();
        let mut d = desk_with((1, CONTENT_BYTES_MAX));
        name(&mut d, &small, "a", Some(small_op.clone()));
        name(&mut d, &large, "b", Some(large_op.clone()));
        assert_eq!(held(&d), vec![small.clone()], "a heavier share took the place of a lighter one");
        name(&mut d, &large, "c", Some(large_op.clone()));
        assert_eq!(held(&d), vec![large.clone()], "a content two identities share did not take the place of one's alone");
        name(&mut d, &small, "a", Some(small_op.clone()));
        assert_eq!(held(&d), vec![large.clone()], "one identity naming it twice counted twice");
        name(&mut d, &small, "d", Some(small_op.clone()));
        assert_eq!(held(&d), vec![small.clone()], "a lighter share (two identities, fewer bytes) did not take the place of a heavier one");

        let mut d = desk_with((CONTENTS_MAX, size(&cp1).max(size(&thief_cp))));
        name(&mut d, &large, "a", Some(large_op.clone()));
        name(&mut d, &small, "b", Some(small_op.clone()));
        assert_eq!(held(&d), vec![small.clone()], "past the byte budget the heavier of two shares stays");

        // An identity is charged one content (folded equally long ago: the newest answer's),
        // its other devices' contents stop being held, and a device naming none frees nothing.
        let mut d = desk_with((CONTENTS_MAX, CONTENT_BYTES_MAX));
        name(&mut d, &small, "a", Some(small_op));
        assert_eq!(held(&d), vec![small.clone()], "precondition");
        name(&mut d, &large, "a", Some(large_op));
        assert_eq!(held(&d), vec![large.clone()], "an identity kept two contents held");
        name(&mut d, "", "a", None);
        assert_eq!(held(&d), vec![large.clone()], "a sibling's none released what another device named");
    }

    /// Each asked identity holds its own record, past the old cap of 16: 20 puppet
    /// identities name a record each before the honest member names its own.
    #[test]
    fn every_asked_identity_keeps_its_own_record_past_sixteen() {
        use crate::crdt::testkeys::keys_n;
        let (sid, t_ms, now) = ("r", 3_000, 10_000);
        let (us, owner) = (keys_n(1_000).1, keys_n(1_001).1);
        let who: Vec<(String, NativeKeypair)> = (0..21u32).map(|p| (keys_n(3_100 + p).1, keys_n(4_100 + p).0)).collect();
        let ids_of = |n: usize| vec![format!("{:064x}", 2 * n + 1), format!("{:064x}", 2 * n + 2)];
        let mut desk = WitnessDesk::default();
        desk.recover(sid, t_ms);
        desk.note_members(sid, who.iter().map(|(m, _)| (m.clone(), MemberSource::JoinAnswer)).collect());
        let devices_of = |m: &str| who.iter().find(|(i, _)| i == m).map(|(_, k)| vec![k.peer_id()]).unwrap_or_default();
        let asks = desk.due_asks(sid, &[], &devices_of, &owner, &us, now);
        assert_eq!(asks.len(), who.len(), "precondition: every identity is asked");
        for (to, ask) in asks {
            let n = who.iter().position(|(_, k)| k.peer_id() == to).unwrap();
            let w = CpWitness::sign_with(sid, &us, &ask, String::new(), crate::crdt::record::record_id(sid, &ids_of(n)), 5, &who[n].1).unwrap();
            desk.receive(&to, w, None, ids_of(n), None, now + n as i64);
        }
        let kept = (0..who.len()).filter(|n| desk.record_ids(sid, &crate::crdt::record::record_id(sid, &ids_of(*n))).is_some()).count();
        assert_eq!(kept, who.len(), "an asked identity's record was left out");
    }

    /// A record an identity's newer answer (folded as long ago) moved its charge off is
    /// never kept, in whatever order a restart takes the answers back; a "none" moves nothing.
    #[test]
    fn a_record_an_identitys_newer_answer_dropped_is_not_kept_after_a_restart() {
        let us = keys(31).1;
        let sid = "r";
        let t_age_ms = NOW - KEPT_T;
        let ids = vec!["a".repeat(64), "b".repeat(64)];
        let rec = crate::crdt::record::record_id(sid, &ids);
        let mut d = WitnessDesk::default();
        d.recover(sid, KEPT_T);
        let answer = |d: &mut WitnessDesk, n: u32, rec: &str, ids: Vec<String>| {
            let (kp, dev, _) = crate::crdt::testkeys::keys_n(1_200 + n);
            let nonce = format!("x{n}");
            assert!(d.asked(&us, &dev, sid, &nonce, t_age_ms, NOW));
            d.asked.get_mut(&nonce).unwrap().identity = "a".into();
            let w = CpWitness::sign_with(sid, &us, &WitnessAsk { nonce, t_age_ms }, String::new(), rec.to_string(), 5, &kp).unwrap();
            d.receive(&dev, w, None, ids, None, NOW + i64::from(n));
        };
        answer(&mut d, 1, &rec, ids.clone());
        assert!(d.record_ids(sid, &rec).is_some(), "precondition: the record is kept");
        answer(&mut d, 2, "", Vec::new());
        assert!(d.record_ids(sid, &rec).is_some(), "a sibling's none dropped the record");
        let ids2 = vec!["c".repeat(64), "d".repeat(64)];
        let rec2 = crate::crdt::record::record_id(sid, &ids2);
        answer(&mut d, 3, &rec2, ids2.clone());
        assert!(d.record_ids(sid, &rec).is_none(), "a record the identity's newer answer dropped is still kept");
        let mut row = kept_row(&d, sid);
        row.answers.reverse();
        let mut back = WitnessDesk::default();
        back.recover(sid, KEPT_T);
        assert!(back.restore_kept(sid, &us, row, vec![(rec.clone(), ids), (rec2.clone(), ids2)], Vec::new(), None, NOW + 60_000));
        assert_eq!(back.taken(sid).len(), 3, "precondition: every answer came back");
        assert!(back.record_ids(sid, &rec).is_none(), "the older answer's record was kept after a restart");
        assert!(back.record_ids(sid, &rec2).is_some(), "the charged record was not kept after a restart");
    }

    /// Whether a content's namers include a member a contact or a friend's entry lists.
    #[test]
    fn a_contents_namers_note_a_listed_member() {
        let us = keys(31).1;
        let t_age_ms = NOW - KEPT_T;
        let cp = "c".repeat(64);
        let mut d = WitnessDesk::default();
        d.recover("s", KEPT_T);
        d.note_members("s", vec![("listed".into(), MemberSource::Contact), ("answered".into(), MemberSource::JoinAnswer)]);
        for (n, who) in [(1u32, "answered"), (2, "listed")] {
            let (kp, dev, _) = crate::crdt::testkeys::keys_n(1_300 + n);
            let nonce = format!("l{n}");
            assert!(d.asked(&us, &dev, "s", &nonce, t_age_ms, NOW));
            d.asked.get_mut(&nonce).unwrap().identity = who.into();
            let w = CpWitness::sign("s", &us, &WitnessAsk { nonce, t_age_ms }, cp.clone(), 0, &kp).unwrap();
            d.receive(&dev, w, None, vec![], None, NOW);
            assert_eq!(d.namers("s").get(&cp).copied(), Some((n as usize, who == "listed")), "after {who}");
        }
    }

    /// A content our replica cannot judge yet (it names no anchor owner) is held
    /// unchecked, never refused for good; with no replica it is not held.
    #[test]
    fn a_content_our_replica_cannot_judge_yet_is_held_unchecked() {
        let (state, view, cp1, _, phone, owner) = crate::crdt::settle::tests::witness_world();
        let sid = state.server_id.clone();
        let us = phone.peer_id();
        let (member, member_dev, _) = keys(30);
        let bare = ServerState::skeleton(sid.clone());
        assert!(bare.anchor_owner().is_none() && state.anchor_owner().is_some(), "precondition");
        for replica in [None, Some(&bare)] {
            let mut desk = WitnessDesk::default();
            desk.set_identity(&owner);
            desk.recover(&sid, KEPT_T);
            desk.note_members(&sid, vec![(keys(40).1, MemberSource::Contact)]);
            let (to, a) = desk.due_asks(&sid, &[], &|_| vec![member_dev.clone()], &owner, &us, NOW).into_iter().next().expect("asked");
            let (w, op, _) = WitnessDesk::default().answer(&store(), &state, &view, &a, &us, &member, NOW).expect("answered");
            assert!(op.as_ref().is_some_and(|o| o.content_hash() == cp1.content_hash()), "precondition: the witness carries cp1");
            desk.receive(&to, w.clone(), op, vec![], replica, NOW + 100);
            let held = desk.held(&sid);
            match replica {
                None => assert!(held.is_empty(), "a content held with no replica to judge it by"),
                Some(_) => assert!(held.get(&w.cp).is_some_and(|h| h.facts.is_none()), "a content our replica cannot judge yet was refused or judged"),
            }
        }
    }

    /// A byte flood gives way by heaviest share: one honest identity names X, 63 puppet
    /// identities each name a heavier thief checkpoint, and the budget is 64 times X. X is
    /// held at the end whether it arrives first or last; a share at most the budget over
    /// [`CONTENTS_MAX`] never gives way, since each asked identity carries one share.
    #[test]
    fn a_byte_flood_gives_way_by_heaviest_share() {
        let (state, cp1, phone, owner, junk) = crate::crdt::settle::tests::thief_checkpoints(CONTENTS_MAX - 1);
        let us = phone.peer_id();
        let sid = state.server_id.clone();
        let x = hex::encode(cp1.content_hash());
        let size = |op: &CrdtOp| serde_json::to_string(op).unwrap().len();
        assert!(junk.iter().all(|j| size(j) > size(&cp1)), "precondition: every thief checkpoint is heavier than X");
        let budget = CONTENTS_MAX * size(&cp1);
        assert!(junk.iter().map(size).sum::<usize>() + size(&cp1) > budget, "precondition: the flood passes the budget");
        let t_age_ms = NOW - KEPT_T;
        for x_last in [false, true] {
            let mut d = WitnessDesk::default();
            d.set_identity(&owner);
            d.recover(&sid, KEPT_T);
            d.held_caps = Some((CONTENTS_MAX, budget));
            let mut order: Vec<(u32, &CrdtOp)> = junk.iter().enumerate().map(|(i, j)| (i as u32 + 1, j)).collect();
            if x_last {
                order.push((0, &cp1));
            } else {
                order.insert(0, (0, &cp1));
            }
            for (k, (n, op)) in order.into_iter().enumerate() {
                let (kp, dev, _) = crate::crdt::testkeys::keys_n(5_000 + n);
                let nonce = format!("b{n}");
                assert!(d.asked(&us, &dev, &sid, &nonce, t_age_ms, NOW));
                d.asked.get_mut(&nonce).unwrap().identity = crate::crdt::testkeys::keys_n(6_000 + n).1;
                let w = CpWitness::sign(&sid, &us, &WitnessAsk { nonce, t_age_ms }, hex::encode(op.content_hash()), 0, &kp).unwrap();
                d.receive(&dev, w, Some(op.clone()), vec![], Some(&state), NOW + k as i64);
            }
            let held = d.held(&sid);
            assert!(held.contains_key(&x), "the honest point gave way to heavier shares (X last: {x_last}, held {})", held.len());
            assert!(held.values().map(|h| h.bytes).sum::<usize>() <= budget, "past the budget");
        }
    }

    /// The heaviest share gives way (bytes over namers); among equal shares the one fewer
    /// identities name, then one no contact or friend's entry lists, then the newcomer.
    #[test]
    fn the_heaviest_share_gives_way_then_the_fewest_namers_then_the_unlisted_then_the_newcomer() {
        let pick = |e: &[(&'static str, usize, usize, bool)], incoming: &str| gives_way(e.iter().copied(), incoming);
        assert_eq!(pick(&[("a", 100, 1, false), ("b", 150, 2, false)], "z"), Some("a"), "a heavier share stayed");
        assert_eq!(pick(&[("a", 100, 1, false), ("b", 200, 2, false)], "z"), Some("a"), "of equal shares the one more identities name gave way");
        assert_eq!(pick(&[("a", 100, 1, true), ("b", 100, 1, false)], "z"), Some("b"), "of equal shares the one a listed member names gave way");
        assert_eq!(pick(&[("i", 100, 1, false), ("h", 100, 1, false)], "i"), Some("i"), "an equal newcomer displaced the held one");
        assert_eq!(pick(&[("b", 100, 1, false), ("a", 100, 1, false)], "a"), Some("a"), "an equal newcomer displaced the held one");
    }

    fn rec_facts(sets: &[(&str, &[u8], &[&str])]) -> HashMap<String, CpFacts> {
        let owned: Vec<(String, std::collections::BTreeSet<[u8; 32]>)> = sets.iter().map(|(x, ids, _)| (x.to_string(), ids.iter().map(|b| [*b; 32]).collect())).collect();
        let lines = crate::crdt::record::record_lineage(&owned);
        sets.iter()
            .map(|(x, ids, members)| {
                let f = CpFacts {
                    generation: ids.len() as u64,
                    hlc: crate::crdt::hlc::HlcTimestamp { physical_ms: 1, counter: 0, actor: "a".into() },
                    lineage: std::sync::Arc::new(lines[*x].clone()),
                    members: std::sync::Arc::new(members.iter().map(|m| m.to_string()).collect()),
                };
                (x.to_string(), f)
            })
            .collect()
    }

    fn named(identity: &str, cp: &str) -> Seen {
        Seen { identity: identity.into(), cp: cp.into(), folded_age_ms: 0, received_ms: NOW }
    }

    /// Part B judging: the honest record two members name is the pick over a puppet
    /// superset; a stale subset an honest member names leaves the dated list.
    #[test]
    fn one_honest_record_blocks_a_puppet_superset_and_a_stale_subset_lists() {
        let none = |_: &str| false;
        let facts = rec_facts(&[("h", &[1, 2], &["M", "J", "K"]), ("p", &[1, 2, 3], &["M", "J", "K", "P1", "P2"])]);
        let seen = [named("J", "h"), named("K", "h"), named("P1", "p"), named("P2", "p")];
        assert_eq!(judge(&seen, &facts, &none).pick.as_deref(), Some("h"), "the puppets' superset is not continuous");
        let puppets_only = [named("P1", "p"), named("P2", "p")];
        assert_eq!(judge(&puppets_only, &facts, &none).pick.as_deref(), Some("p"), "the known residual: only puppets answer");
        let facts = rec_facts(&[("h", &[1, 2], &["M", "J", "K"]), ("s", &[1], &["M", "L"])]);
        let seen = [named("J", "h"), named("K", "h"), named("L", "s")];
        let j = judge(&seen, &facts, &none);
        assert!(j.pick.is_none() && j.points.len() == 2, "a stale honest subset: the dated list ({:?})", j.pick);
    }
}

#[cfg(test)]
#[path = "witness_review_b_tests.rs"]
mod review_b_tests;
