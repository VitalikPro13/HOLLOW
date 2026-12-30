//! What a device of a server's owner remembers of its identity's own devices there. The
//! evidence (a retire, a settling) can leave the log, and the master key alone signs ops of
//! any number of made-up devices, so the ops held cannot say by themselves which device
//! still waits for a settling of ours.
//!
//! Saved with our state, so it rides a device link and a backup of our own, and may come
//! back stale: what it says of a device it did not see come back is checked against the
//! roster (`Decided::removed_under`). No checkpoint holds or brings one: what it decides
//! goes out as our word (`cp_decided`), which readers judge by who gave it.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use super::authority::Verdict;
use super::operations::{CrdtOp, CrdtPayload, DecidedDevice, MAX_DECIDED_DEVICES};
use super::server_state::ServerState;

/// Devices `counted` names. A roster counts far fewer at once, so only an identity with
/// a long history gets there, and past it every device may owe (`knew`).
const MAX_DEVICES: usize = 256;
/// Voided decisions kept per device before those off the line go.
const MAX_VOID: usize = 32;
/// How far the clocks of two devices are taken to disagree where only dates tell whether a
/// recovery or a server came first.
const CLOCK_SLACK_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OwnerMark {
    /// Every device of ours our view counted here, with the decisions (`hold::Decision::id`) that
    /// stood while it did: what dropped it once says nothing about its next loss.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    counted: BTreeMap<String, BTreeSet<String>>,
    /// The devices a retire or settling we held decided: compaction is no change of mind.
    /// Only devices we can be asked about (removed, or counted here before), so made-up ones
    /// take no place. Cleared once the view counts the device again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    decided: BTreeMap<String, Decided>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    under: Option<SettledUnder>,
}

/// The newest signed evidence we held that a device of ours is decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Decided {
    /// The retire or settling.
    id: String,
    /// The devices that signed it; one that still counts is enough.
    by: BTreeSet<String>,
    at_ms: i64,
    /// The roster base whose removals named the device then. A removal it is not from means
    /// the device was let back in and lost since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removed_under: Option<String>,
}

/// Our base rests on a settling written under recovery `base` (a roster base id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SettledUnder {
    base: String,
    /// The first settling seen under it, whose T dates what it left out
    /// (`recovery_settled_t`).
    pub(crate) id: String,
    pub(crate) t_ms: i64,
    /// The newest.
    pub(crate) last: String,
}

impl OwnerMark {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether our view ever counted `device` here, as far as the table can say.
    pub(crate) fn knew(&self, device: &str) -> bool {
        self.counted.contains_key(device) || self.counted.len() >= MAX_DEVICES
    }

    pub(crate) fn settled_under(&self, recovery: &str) -> Option<&SettledUnder> {
        self.under.as_ref().filter(|u| u.base == recovery)
    }

    /// Whether `decision` stood while `device` counted again, so it decides nothing any more.
    pub(super) fn void(&self, device: &str, decision: &str) -> bool {
        self.counted.get(device).is_some_and(|ids| ids.contains(decision))
    }
}

impl ServerState {
    /// A device of `me` that proved a held op of ours is uncounted and nothing decides it:
    /// our own settling is still to come, and a checkpoint or a leaf before it would bake
    /// the step back in. Only a device the owner lost can be waited for (`may_owe`).
    pub(crate) fn settle_owed(&self, me: &str) -> bool {
        self.undecided(self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o)), me)
            .into_iter()
            .any(|d| self.remembered(me, d).is_none() && self.may_owe(me, d))
    }

    /// The devices of `me` nothing held here decides, those known only by an op
    /// our fold refuses and holds in memory included: a member may hold for each of them.
    pub(crate) fn unsettled_devices(&self, me: &str) -> Vec<String> {
        self.undecided(self.held_ops(), me).into_iter().map(str::to_string).collect()
    }

    /// Of [`Self::unsettled_devices`], those not even this device's memory decides, which its
    /// next checkpoint would tell everybody (`word_due`).
    pub(crate) fn open_devices(&self, me: &str) -> Vec<String> {
        self.unsettled_devices(me).into_iter().filter(|d| self.remembered(me, d).is_none()).collect()
    }

    fn undecided<'a>(&'a self, ops: impl Iterator<Item = &'a CrdtOp>, me: &str) -> BTreeSet<&'a str> {
        let deciders = Self::deciders(self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o)));
        let devices: BTreeSet<&str> = ops.filter(|o| o.author == me).filter_map(|o| o.proven_device()).filter(|d| *d != me).collect();
        devices.into_iter().filter(|d| !self.device_decided(&deciders, self.base.as_deref(), Some(me), me, d, &|x| self.owner_mark.void(d, &x.id))).collect()
    }

    /// The id of what we remember deciding `device`, and a counted device that signed it.
    fn remembered(&self, me: &str, device: &str) -> Option<(&str, &str)> {
        let auth = self.authority.entry(me)?.auth.as_ref()?;
        let m = self.owner_mark.decided.get(device)?;
        if auth.removed.contains_key(device) && m.removed_under.as_ref() != Some(&auth.base) {
            return None;
        }
        m.by.iter().find(|d| auth.counts(d)).map(|d| (m.id.as_str(), d.as_str()))
    }

    /// What the writer of `base` says decides `device`, and that writer, while it and every
    /// device its word rests on count.
    pub(super) fn word_on<'a>(&'a self, base: &'a super::fold::Base, master: &str, device: &str) -> Option<(&'a DecidedDevice, &'a str)> {
        let writer = base.writer.as_deref().filter(|d| self.authority.counts(master, d))?;
        let w = base.state.cp_decided.iter().find(|w| w.device == device).filter(|w| w.well_formed())?;
        w.on.iter().all(|d| self.authority.counts(master, d)).then_some((w, writer))
    }

    /// What our next checkpoint says of our decided devices: what we remember on the word of
    /// its signer, the newest first, else what the base's writer says with that writer added,
    /// so a word a stolen device started ends with it whoever passed it on.
    pub(super) fn decided_words(&self, me: &str) -> Vec<DecidedDevice> {
        let mut ours: Vec<(&String, i64)> = self.owner_mark.decided.iter().map(|(d, m)| (d, m.at_ms)).collect();
        ours.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        let mut out: Vec<DecidedDevice> = ours
            .into_iter()
            .filter_map(|(d, _)| {
                let (id, by) = self.remembered(me, d)?;
                Some(DecidedDevice { device: d.clone(), id: id.to_string(), on: vec![by.to_string()] })
            })
            .collect();
        let named: HashSet<String> = out.iter().map(|w| w.device.clone()).collect();
        if let Some(base) = &self.base {
            let theirs = base.state.cp_decided.iter().filter(|w| !named.contains(&w.device) && !self.authority.counts(me, &w.device) && !self.owner_mark.void(&w.device, &w.id));
            out.extend(theirs.filter_map(|w| self.word_on(base, me, &w.device)).map(|(w, writer)| {
                let on: BTreeSet<String> = w.on.iter().cloned().chain([writer.to_string()]).collect();
                DecidedDevice { on: on.into_iter().collect(), ..w.clone() }
            }));
        }
        out.retain(DecidedDevice::well_formed);
        out.truncate(MAX_DECIDED_DEVICES);
        out
    }

    /// Whether our next checkpoint would say of a device what nobody else can read here any
    /// more: no retire or settling a sync serves, and no word of the base's. It is due for
    /// that alone, at most an hour after the last.
    pub(super) fn word_due(&self, me: &str, now_ms: u64) -> bool {
        let Some(base) = self.base.as_deref().filter(|b| now_ms.saturating_sub(b.hlc.physical_ms) > super::fold::CHECKPOINT_MIN_GAP_MS) else { return false };
        let served = Self::deciders(self.op_log.iter().chain(self.stored.iter().filter(|(_, k)| k.served()).map(|(o, _)| o)));
        let words = if self.owner_mark.decided.is_empty() { Vec::new() } else { self.decided_words(me) };
        words.iter().any(|w| !self.device_decided(&served, Some(base), Some(me), me, &w.device, &|x| self.owner_mark.void(&w.device, &x.id)))
    }

    /// Whether a settling for `device` can still be owed: our roster removed it or our view
    /// counted it once, or our recovery dropped devices no settling here has named yet. A
    /// device the master key alone made up is none of these once we settled, and never is
    /// for an owner whose last recovery is older than the server.
    pub(super) fn may_owe(&self, me: &str, device: &str) -> bool {
        let Some(auth) = self.authority.entry(me).and_then(|e| e.auth.as_ref()) else { return true };
        auth.removed.contains_key(device) || self.owner_mark.knew(device) || (self.recovery_settled(me, &auth.base).is_none() && self.founded_before_recovery(auth))
    }

    /// The settling our base rests on that settled `recovery` here, while a device we count
    /// signed it.
    pub(super) fn recovery_settled(&self, me: &str, recovery: &str) -> Option<&SettledUnder> {
        self.owner_mark.settled_under(recovery).filter(|u| self.counted_on_line(me, &u.id) || self.counted_on_line(me, &u.last))
    }

    /// Its T, which dates what it left out, while that first settling is on our line and a
    /// device we count signed it.
    pub(super) fn recovery_settled_t(&self, me: &str, recovery: &str) -> Option<i64> {
        self.recovery_settled(me, recovery).filter(|u| self.counted_on_line(me, &u.id)).map(|u| u.t_ms)
    }

    fn counted_on_line(&self, me: &str, settling: &str) -> bool {
        self.counted_settlings(me, 0).any(|l| l.id == settling)
    }

    /// Whether this server is older than our current recovery, as far as this device can
    /// tell. A founder that recovery dropped tells it without any clock: a fresh install
    /// with a slow one dates its recovery before the founding op.
    fn founded_before_recovery(&self, auth: &crate::identity::roster::Authority) -> bool {
        let Some((founding, recovered)) = super::authority::founding_op(self).zip(auth.base_at) else { return true };
        let founder = founding.proven_device();
        if founder.is_some_and(|d| !auth.counts(d) && !auth.removed.contains_key(d)) {
            return true;
        }
        // A device it kept was there when it was signed; one linked or approved since
        // founded by another clock.
        let slack = if founder.is_some_and(|d| auth.base_keep.contains(d)) { 0 } else { CLOCK_SLACK_MS };
        i64::try_from(founding.hlc.physical_ms).map_or(true, |at| recovered.saturating_add(slack) >= at)
    }

    /// Bring the mark up to date with the fold just installed. A settling on the line brought
    /// its roster into the view before that fold (`took_cp_rosters`), so a device it names
    /// that the view counts was let back in since.
    pub(super) fn note_owner_devices(&mut self) {
        let Some(me) = self.hlc.as_ref().map(|h| h.actor().to_string()) else { return };
        if self.anchor_owner().as_deref() != Some(me.as_str()) {
            return;
        }
        let Some(auth) = self.authority.entry(&me).and_then(|e| e.auth.as_ref()) else { return };
        let mut mark = self.owner_mark.clone();
        // What the base's writer said before our last recovery of a device that counts now:
        // only that recovery let it back in. A later word may be ahead of our roster.
        let old_word = |d: &str| {
            let base = self.base.as_deref().filter(|b| auth.base_at.is_some_and(|at| i64::try_from(b.hlc.physical_ms).is_ok_and(|ms| ms < at)))?;
            self.word_on(base, &me, d).map(|(w, _)| w.id.clone())
        };
        for d in auth.counted.iter().filter(|d| **d != me) {
            mark.decided.remove(d);
            if mark.counted.len() >= MAX_DEVICES && !mark.counted.contains_key(d) {
                continue;
            }
            let void = mark.counted.entry(d.clone()).or_default();
            void.extend(self.line_settles.iter().filter(|l| l.names(d)).map(|l| l.id.clone()));
            void.extend(old_word(d));
            if void.len() > MAX_VOID {
                let word = old_word(d);
                void.retain(|id| self.on_line(id) || word.as_ref() == Some(id));
            }
        }
        let retires = Self::deciders(self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o))).into_iter().filter(|o| o.author == me && self.direct_verdict(o) == Verdict::Counted).filter_map(|o| match &o.payload {
            CrdtPayload::DeviceRetired { device, .. } => Some((device.as_str(), hex::encode(self.content_of(o)), vec![o.proven_device()?], i64::try_from(o.hlc.physical_ms).ok()?)),
            _ => None,
        });
        let settlings = self.counted_settlings(&me, 0).flat_map(|l| {
            let by: Vec<&str> = l.signers.iter().map(String::as_str).collect();
            l.devices.iter().map(move |d| (d.as_str(), l.id.clone(), by.clone(), l.at_ms))
        });
        for (device, id, by, at_ms) in retires.chain(settlings) {
            let removed = auth.removed.contains_key(device);
            let void = mark.counted.get(device).map(|ids| ids.contains(&id));
            if auth.counts(device) || void == Some(true) || !(removed || void.is_some()) {
                continue;
            }
            let by: BTreeSet<String> = by.into_iter().map(str::to_string).collect();
            // Only later evidence moves `removed_under`: what we held already says nothing of
            // a removal since.
            match mark.decided.get_mut(device) {
                Some(m) if m.id == id => m.by.extend(by),
                Some(m) if m.at_ms >= at_ms => {}
                _ => {
                    let removed_under = removed.then(|| auth.base.clone());
                    mark.decided.insert(device.to_string(), Decided { id, by, at_ms, removed_under });
                }
            }
        }
        let newest = [&self.base, &self.parent].into_iter().flatten().find_map(|b| {
            let roster = b.state.cp_roster.as_ref().filter(|r| r.master == me)?;
            Some((b.state.cp_settles.as_ref()?, roster))
        });
        if let Some((stamp, roster)) = newest {
            let (id, base) = (stamp.id(), roster.base());
            match mark.under.as_mut().filter(|u| u.base == base) {
                Some(u) => u.last = id,
                None => mark.under = Some(SettledUnder { base, t_ms: stamp.t_ms, last: id.clone(), id }),
            }
        }
        if mark != self.owner_mark {
            self.owner_mark = mark;
        }
    }
}
