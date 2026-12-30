//! The join lock as a member's replica holds it (`CrdtPayload::JoinLock`): the chain
//! it republishes, the door secrets that open requests, and the sealed change keys.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use zeroize::Zeroizing;

use super::hlc::HlcTimestamp;
use super::operations::JoinSecret;
use crate::node::join_lock::{self, LockLink};

/// Door secrets kept below the newest one, so a request sealed just before a
/// change still opens.
const DOORS_KEPT: u64 = 8;
/// Change keys whose grants are kept: the newest lock's and the one before it, as far
/// back as `lock_keeper::fork_point` extends; past that the owner starts over.
pub(crate) const KEPT_CHANGES: usize = 2;
/// Grant keys kept per change key (HOL-SEC-260), the owner's own included: past it the
/// holder with the most keys loses one.
pub(crate) const MAX_GRANT_KEYS: usize = 256;
/// Grants kept per key the owner's own ops filed for its own devices: a garbage grant
/// cannot push out a real one unless the owner repeated it this often.
pub(crate) const OWNER_GRANTS_PER_KEY: usize = 4;
/// Grants kept per grant key in the shared pool: the newest.
pub(crate) const GRANTS_PER_KEY: usize = 1;

/// A grant key as the gate takes one (HOL-SEC-260): a holder of peer id shape and, for a
/// device grant, a device of peer id shape, so a key weighs at most two ids.
pub(crate) fn grant_key_shape(key: &str) -> bool {
    match key.split_once('/') {
        Some((master, device)) => super::peer_id_shape(master) && super::peer_id_shape(device),
        None => super::peer_id_shape(key),
    }
}

/// A key of one of `owner`'s own devices, which an op the owner authored may file in the
/// owner's pool.
fn owner_device_key(owner: &str, key: &str) -> bool {
    join_lock::grant_device(key).is_some() && join_lock::grant_holder(key) == owner
}

/// The grant keys of `change` the shared pool keeps out of `keys`, at most `cap`, a pure
/// function of the set: within each holder its keys in key order, then round by round
/// one key of every holder (a holder past the others loses first), holders within a
/// round in an order the change key reshuffles, never by id or arrival.
pub(crate) fn kept_grant_keys<'a>(change: &str, cap: usize, keys: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut by_holder: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for key in keys {
        by_holder.entry(join_lock::grant_holder(key)).or_default().insert(key);
    }
    let total: usize = by_holder.values().map(BTreeSet::len).sum();
    if total <= cap {
        return by_holder.into_values().flatten().collect();
    }
    let mut ranked: Vec<(usize, [u8; 32], &str)> = Vec::with_capacity(total);
    for (holder, held) in by_holder {
        let shuffle: [u8; 32] = sha2::Sha256::digest([b"hollow-grant-order1\0", change.as_bytes(), b"\0", holder.as_bytes()].concat()).into();
        for (r, key) in held.into_iter().enumerate() {
            ranked.push((r, shuffle, key));
        }
    }
    ranked.sort_unstable();
    ranked.into_iter().take(cap).map(|(.., key)| key).collect()
}

/// The owner pool's keys of one change key kept out of `keys`: the first
/// `GRANT_DEVICES` in key order. Only the owner's own ops write that pool.
fn kept_owner_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    keys.into_iter().collect::<BTreeSet<_>>().into_iter().take(join_lock::GRANT_DEVICES).collect()
}

/// Which pool a grant sits in: every grant is in the shared pool, and one an op of the
/// owner filed for its own device is in the owner's pool too.
#[derive(Clone, Copy)]
enum Pool {
    Shared,
    Owner,
}

/// What `grant_at` files one grant's clock under: the pool, change key, grant key and
/// grant, so the same grant string elsewhere never moves this one's clock (F7).
fn element(pool: Pool, change: &str, key: &str, grant: &str) -> String {
    let tag: &[u8] = match pool {
        Pool::Shared => b"s",
        Pool::Owner => b"o",
    };
    let digest = sha2::Sha256::digest([b"hollow-grant-at1\0", tag, b"\0", change.as_bytes(), b"\0", key.as_bytes(), b"\0", grant.as_bytes()].concat());
    hex::encode(&digest[..16])
}

/// The order links are held in, so every replica holds (and picks between) siblings alike.
fn link_order(l: &LockLink) -> impl Ord + '_ {
    let dev = l.dev.as_deref().map(|d| (&d.device, &d.master, &d.sig));
    (l.n, &l.door, &l.change, &l.sig, &l.owner, &l.nonce, dev)
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Door {
    n: u64,
    secret: JoinSecret,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JoinLockState {
    /// Chain links by number, owner-signed ones included. Two links may share a
    /// number: a fork, or a lock and the owner's re-signing of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<LockLink>,
    /// Door secrets by the door's public half.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    doors: BTreeMap<String, Door>,
    /// The shared pool of sealed change keys: change key -> grant key -> grants.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    grants: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    /// Clock of the newest op that set a door, and of the newest removal from the
    /// server or from its moderation: the lock is due to move when the second is later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    door_hlc: Option<HlcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removal_hlc: Option<HlcTimestamp>,
    /// The newest clock of the ops that carried each grant, by [`element`]: a key keeps
    /// its newest few by clock, never by the order they arrived in. A 0.14 state files
    /// it by the grant string, which `prune` moves over.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    grant_at: BTreeMap<String, HlcTimestamp>,
    /// The clock of the op that first applied each owner-signed base (by its door): what
    /// tells a new start below a frozen chain from an old base.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    base_at: BTreeMap<String, HlcTimestamp>,
    /// The owner's pool: grants an op the owner authored filed for one of its own
    /// devices, at most `GRANT_DEVICES` keys per change key, which no one else can
    /// push out (HOL-SEC-260, F3). A 0.14 reader sees their shared-pool copies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owner_grants: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

impl std::fmt::Debug for JoinLockState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JoinLockState(links={}, doors={}, due={})", self.links.len(), self.doors.len(), self.rotation_due())
    }
}

impl JoinLockState {
    pub fn is_empty(&self) -> bool {
        self.links.is_empty() && self.doors.is_empty() && self.removal_hlc.is_none()
    }

    pub fn has_lock(&self) -> bool {
        !self.links.is_empty()
    }

    /// Whether `link` may enter: the owner's own signature on a base, or a successor
    /// of a link we hold. A link we already hold (a later op adding grants) passes. A
    /// new base must be made by an owner device `counts` (master, device), and so must
    /// any link with a device proof or after one (DEVICE_PROOF_DESIGN section 12 item 1,
    /// t14-lock REQUESTS R3).
    pub fn link_allowed(&self, server_id: &str, link: &LockLink, owner: &str, counts: &dyn Fn(&str, &str) -> bool) -> bool {
        if self.links.iter().any(|l| l == link) {
            return true;
        }
        let made_counted = || join_lock::link_device(server_id, link).is_some_and(|(m, d)| counts(&m, &d));
        if link.is_base() {
            return join_lock::base_owner(server_id, link).as_deref() == Some(owner)
                && join_lock::link_device(server_id, link).is_some_and(|(m, _)| m == owner)
                && made_counted();
        }
        self.links
            .iter()
            .filter(|prev| join_lock::extends(server_id, prev, link))
            .any(|prev| (prev.dev.is_none() && link.dev.is_none()) || made_counted())
    }

    /// Fold one `JoinLock` op that someone other than the owner authored.
    #[cfg(test)]
    pub(super) fn apply(&mut self, link: &LockLink, door: Option<&JoinSecret>, grants: &BTreeMap<String, String>, hlc: &HlcTimestamp, owner: &str) {
        self.apply_op(link, door, grants, hlc, owner, false);
    }

    /// Fold one `JoinLock` op of a server whose anchor owner is `owner`; `by_owner` = the
    /// op's author is that owner, which only the op's own signature tells (never a
    /// resolver), so every replica files its grants alike.
    pub(super) fn apply_op(&mut self, link: &LockLink, door: Option<&JoinSecret>, grants: &BTreeMap<String, String>, hlc: &HlcTimestamp, owner: &str, by_owner: bool) {
        if !self.links.iter().any(|l| l == link) {
            let at = self.links.partition_point(|l| link_order(l) <= link_order(link));
            self.links.insert(at, link.clone());
        }
        if link.is_base() {
            let at = self.base_at.entry(link.door.clone()).or_insert_with(|| hlc.clone());
            if hlc < at {
                *at = hlc.clone();
            }
        }
        if let Some(secret) = door.filter(|s| door_matches(s, link)) {
            self.doors.insert(link.door.clone(), Door { n: link.n, secret: secret.clone() });
            if self.door_hlc.as_ref().is_none_or(|h| hlc > h) {
                self.door_hlc = Some(hlc.clone());
            }
        }
        for (key, grant) in grants {
            let owner_pool = by_owner && owner_device_key(owner, key);
            for pool in [Pool::Shared, Pool::Owner].into_iter().filter(|p| matches!(p, Pool::Shared) || owner_pool) {
                // The newest clock that carried it: a copy replayed after it was pushed
                // out lands where a fold of every op in clock order puts it.
                let at = self.grant_at.entry(element(pool, &link.change, key, grant)).or_insert_with(|| hlc.clone());
                if hlc > at {
                    *at = hlc.clone();
                }
                let map = match pool {
                    Pool::Shared => &mut self.grants,
                    Pool::Owner => &mut self.owner_grants,
                };
                let held = map.entry(link.change.clone()).or_default().entry(key.clone()).or_default();
                if !held.contains(grant) {
                    held.push(grant.clone());
                }
            }
        }
        self.prune();
    }

    /// Whether this lock already holds everything `JoinLock { link, door, grants }`
    /// writes, so folding it changes nothing: the base it is then leaves the op out of
    /// every fold. Asked of the fold itself, so it is exact by construction.
    pub(super) fn decides(&self, link: &LockLink, door: Option<&JoinSecret>, grants: &BTreeMap<String, String>, at: &HlcTimestamp, owner: &str, by_owner: bool) -> bool {
        if !self.links.iter().any(|l| l == link) {
            return false;
        }
        let mut after = self.clone();
        after.apply_op(link, door, grants, at, owner, by_owner);
        after == *self
    }

    /// Bound a lock no fold made (a checkpoint's base, a stored state; HOL-SEC-260 F11):
    /// links in the fold's order, grant keys the gate would take, then every bound
    /// `apply` keeps, so what a base decides is what a fold from it changes.
    pub(super) fn rebound(&mut self, owner: &str) {
        self.links.sort_by(|a, b| link_order(a).cmp(&link_order(b)));
        self.links.dedup();
        for map in [&mut self.grants, &mut self.owner_grants] {
            for by_key in map.values_mut() {
                by_key.retain(|key, _| grant_key_shape(key));
            }
        }
        for by_key in self.owner_grants.values_mut() {
            by_key.retain(|key, _| owner_device_key(owner, key));
        }
        self.prune();
    }

    /// A member left, was removed or banned, or an owner, admin or mod lost that rank.
    pub(super) fn note_removal(&mut self, hlc: &HlcTimestamp) {
        if self.removal_hlc.as_ref().is_none_or(|h| hlc > h) {
            self.removal_hlc = Some(hlc.clone());
        }
    }

    /// Someone who held the door or the change key lost the right to since the newest
    /// door was set.
    pub fn rotation_due(&self) -> bool {
        match (&self.removal_hlc, &self.door_hlc) {
            (Some(removed), Some(set)) => removed > set,
            _ => false,
        }
    }

    /// The newest door we hold: its number, public half and secret.
    pub fn newest_door(&self) -> Option<(u64, [u8; 32], Zeroizing<[u8; 32]>)> {
        let (public, door) = self.newest()?;
        Some((door.n, crate::node::sealed_box::key_from_text(public)?, secret_bytes(&door.secret)?))
    }

    /// [`Self::newest_door`]'s number and public half as text, decoding nothing.
    pub fn newest_door_id(&self) -> Option<(u64, &str)> {
        self.newest().map(|(public, door)| (door.n, public.as_str()))
    }

    /// When the newest op that set a door was written, by its author's clock.
    pub fn door_ms(&self) -> Option<u64> {
        self.door_hlc.as_ref().map(|h| h.physical_ms)
    }

    fn newest(&self) -> Option<(&String, &Door)> {
        self.doors.iter().max_by(|a, b| a.1.n.cmp(&b.1.n).then_with(|| b.0.cmp(a.0)))
    }

    /// Every door secret with number `n` (a fork can hold two).
    pub fn door_secrets(&self, n: u64) -> Vec<Zeroizing<[u8; 32]>> {
        self.doors.values().filter(|d| d.n == n).filter_map(|d| secret_bytes(&d.secret)).collect()
    }

    /// The link holding this exact lock (number, door and change key), if we hold it.
    pub fn find(&self, lock: &LockLink) -> Option<&LockLink> {
        self.links.iter().find(|l| l.same_lock(lock))
    }

    /// The secret of the door `link` names, if we hold it.
    pub fn door_of(&self, link: &LockLink) -> Option<JoinSecret> {
        self.doors.get(&link.door).map(|d| d.secret.clone())
    }

    pub fn holds_door(&self, door: &str) -> bool {
        self.doors.contains_key(door)
    }

    /// The chain we republish: from the newest owner-signed link, each next lock one
    /// we hold the door of where a fork offers two (the last such in the held order).
    pub fn chain(&self) -> Vec<LockLink> {
        let Some(base) = self.start() else {
            return Vec::new();
        };
        let mut chain = vec![base.clone()];
        loop {
            let last = chain.last().expect("never empty");
            let next = self
                .links
                .iter()
                .filter(|l| !l.is_base() && l.n == last.n + 1)
                .max_by_key(|l| self.holds_door(&l.door));
            let Some(next) = next.cloned() else { break };
            chain.push(next);
            if chain.len() >= join_lock::MAX_CHAIN {
                break;
            }
        }
        chain
    }

    /// The grants sealed for `key` (a device's grant key, or a 0.13 master) under this
    /// change key: the owner's pool first, then the shared pool.
    pub fn grants_for(&self, change: &str, key: &str) -> Vec<&String> {
        let mut out: Vec<&String> = Vec::new();
        for map in [&self.owner_grants, &self.grants] {
            for g in map.get(change).and_then(|m| m.get(key)).into_iter().flatten() {
                if !out.contains(&g) {
                    out.push(g);
                }
            }
        }
        out
    }

    pub(super) fn clamp_hlcs(&mut self, max_ms: u64) -> usize {
        let mut clamped = 0;
        for hlc in [&mut self.door_hlc, &mut self.removal_hlc].into_iter().flatten().chain(self.grant_at.values_mut()) {
            if hlc.physical_ms > max_ms {
                hlc.physical_ms = max_ms;
                clamped += 1;
            }
        }
        clamped
    }

    /// Where the chain starts: the newest owner-signed link, unless it is frozen (past
    /// `FROZEN_FROM`, where no successor fits) and an op later than the one that applied
    /// it brought a base below the line (any dated base, when the frozen one came from a
    /// state that dates nothing): then the latest such base starts over (t14-lock
    /// REQUESTS R2, the relay's `relay_put`).
    fn start(&self) -> Option<&LockLink> {
        let top = self.links.iter().filter(|l| l.is_base()).max_by_key(|l| l.n)?;
        if top.n <= join_lock::FROZEN_FROM {
            return Some(top);
        }
        let top_at = self.base_at.get(&top.door);
        let restart = self
            .links
            .iter()
            .filter(|l| l.is_base() && l.n <= join_lock::FROZEN_FROM)
            .filter_map(|l| self.base_at.get(&l.door).map(|at| (at, l)))
            .filter(|(at, _)| top_at.is_none_or(|t| *at > t))
            .max_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.n.cmp(&b.1.n)));
        Some(restart.map_or(top, |(_, l)| l))
    }

    /// The change keys whose grants are kept: of the links whose door is held, those at
    /// the highest numbers, at most `KEPT_CHANGES`, a fork's siblings ordered by change
    /// key (F2: a door-less sibling, which no member republishes, never pushes the
    /// relay's lock out). A door only ever arrives, so a change key the fold dropped
    /// stays dropped whatever order the ops fold in; a grant folded before its lock's
    /// door is dropped with it (the keeper grants again).
    fn kept_changes(&self) -> BTreeSet<&str> {
        let mut links: Vec<&LockLink> = self.links.iter().filter(|l| self.holds_door(&l.door)).collect();
        links.sort_by(|a, b| b.n.cmp(&a.n).then_with(|| a.change.cmp(&b.change)));
        let mut kept = BTreeSet::new();
        for l in links {
            if kept.len() >= KEPT_CHANGES {
                break;
            }
            kept.insert(l.change.as_str());
        }
        kept
    }

    /// Whether the fold keeps grants of `change` at all.
    pub fn change_kept(&self, change: &str) -> bool {
        self.kept_changes().contains(change)
    }

    /// The keys of `change`'s owner pool.
    #[cfg(test)]
    pub(crate) fn owner_pool_keys(&self, change: &str) -> Vec<&str> {
        self.owner_grants.get(change).into_iter().flat_map(|m| m.keys()).map(String::as_str).collect()
    }

    /// The grant keys of `change` held now, in either pool.
    #[cfg(test)]
    pub fn grant_keys(&self, change: &str) -> impl Iterator<Item = &str> {
        let keys: BTreeSet<&str> =
            [&self.owner_grants, &self.grants].into_iter().filter_map(|m| m.get(change)).flat_map(|m| m.keys()).map(String::as_str).collect();
        keys.into_iter()
    }

    /// The keys of `wanted` a grant op of `change` should carry: those not held yet in the
    /// pool an op whose author `by_owner` tells files them in, and that the fold keeps
    /// there beside what it holds (the fold's own rules, so a keeper never re-offers a
    /// key the fold drops at once).
    pub(crate) fn keys_to_offer<'a>(&self, change: &str, owner: &str, by_owner: bool, wanted: &[&'a str]) -> BTreeSet<&'a str> {
        let held = |map: &BTreeMap<String, BTreeMap<String, Vec<String>>>, key: &str| map.get(change).is_some_and(|m| m.contains_key(key));
        let owned = |key: &str| by_owner && owner_device_key(owner, key);
        let held_owner: Vec<&str> = self.owner_grants.get(change).into_iter().flat_map(|m| m.keys()).map(String::as_str).collect();
        let owner_keys = kept_owner_keys(held_owner.iter().copied().chain(wanted.iter().copied().filter(|k| owned(k))));
        let held_shared: Vec<&str> = self.grants.get(change).into_iter().flat_map(|m| m.keys()).map(String::as_str).collect();
        let cap = MAX_GRANT_KEYS.saturating_sub(owner_keys.len());
        let shared = kept_grant_keys(change, cap, held_shared.iter().copied().chain(wanted.iter().copied()));
        wanted
            .iter()
            .copied()
            .filter(|k| if owned(k) { owner_keys.contains(k) && !held(&self.owner_grants, k) } else { shared.contains(k) && !held(&self.grants, k) })
            .collect()
    }

    /// Links from the chain's start on, doors for the newest few numbers, grants for the
    /// kept change keys within their bounds, a clock for every grant held.
    fn prune(&mut self) {
        if let Some(start) = self.start().cloned() {
            let restarted = start.n <= join_lock::FROZEN_FROM;
            self.links.retain(|l| l.n >= start.n && !(restarted && l.n > join_lock::FROZEN_FROM));
            let doors: std::collections::HashSet<&str> = self.links.iter().map(|l| l.door.as_str()).collect();
            self.base_at.retain(|door, _| doors.contains(door.as_str()));
        }
        if self.links.len() > join_lock::MAX_CHAIN {
            let excess = self.links.len() - join_lock::MAX_CHAIN;
            self.links.drain(..excess);
        }
        if let Some(top) = self.doors.values().map(|d| d.n).max() {
            let floor = top.saturating_sub(DOORS_KEPT);
            self.doors.retain(|_, d| d.n >= floor);
        }
        let live: BTreeSet<String> = self.kept_changes().into_iter().map(str::to_string).collect();
        self.grants.retain(|change, _| live.contains(change));
        self.owner_grants.retain(|change, _| live.contains(change));
        let grant_at = &self.grant_at;
        // A 0.14 state dates a grant by its string alone.
        let when = |pool: Pool, change: &str, key: &str, g: &str| grant_at.get(&element(pool, change, key, g)).or_else(|| grant_at.get(g)).cloned();
        let trim = |pool: Pool, change: &str, by_key: &mut BTreeMap<String, Vec<String>>, per_key: usize| {
            for (key, held) in by_key.iter_mut() {
                held.sort_by(|a, b| when(pool, change, key, a).cmp(&when(pool, change, key, b)).then_with(|| a.cmp(b)));
                let excess = held.len().saturating_sub(per_key);
                held.drain(..excess);
            }
        };
        let mut owner_counts: BTreeMap<String, usize> = BTreeMap::new();
        for (change, by_key) in self.owner_grants.iter_mut() {
            let kept: BTreeSet<String> = kept_owner_keys(by_key.keys().map(String::as_str)).into_iter().map(str::to_string).collect();
            by_key.retain(|key, _| kept.contains(key));
            trim(Pool::Owner, change, by_key, OWNER_GRANTS_PER_KEY);
            owner_counts.insert(change.clone(), by_key.len());
        }
        for (change, by_key) in self.grants.iter_mut() {
            let cap = MAX_GRANT_KEYS.saturating_sub(owner_counts.get(change).copied().unwrap_or(0));
            let kept: BTreeSet<String> = kept_grant_keys(change, cap, by_key.keys().map(String::as_str)).into_iter().map(str::to_string).collect();
            by_key.retain(|key, _| kept.contains(key));
            trim(Pool::Shared, change, by_key, GRANTS_PER_KEY);
        }
        self.grants.retain(|_, by_key| !by_key.is_empty());
        self.owner_grants.retain(|_, by_key| !by_key.is_empty());
        let mut dated: BTreeMap<String, HlcTimestamp> = BTreeMap::new();
        for (pool, map) in [(Pool::Shared, &self.grants), (Pool::Owner, &self.owner_grants)] {
            for (change, by_key) in map {
                for (key, held) in by_key {
                    for g in held {
                        if let Some(at) = when(pool, change, key, g) {
                            dated.insert(element(pool, change, key, g), at);
                        }
                    }
                }
            }
        }
        self.grant_at = dated;
    }
}

fn secret_bytes(secret: &JoinSecret) -> Option<Zeroizing<[u8; 32]>> {
    if secret.0.len() != 64 {
        return None;
    }
    let bytes = Zeroizing::new(hex::decode(&secret.0).ok()?);
    Some(Zeroizing::new(bytes.as_slice().try_into().ok()?))
}

/// Whether `secret` is the door `link` names.
pub fn door_matches(secret: &JoinSecret, link: &LockLink) -> bool {
    secret_bytes(secret)
        .is_some_and(|s| Some(crate::node::sealed_box::public_of(&s)) == link.door_key())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::join_lock::{mint_owner_base, mint_successor, FROZEN_FROM, MAX_N};

    fn at(ms: u64) -> HlcTimestamp {
        HlcTimestamp { physical_ms: ms, counter: 0, actor: "o".into() }
    }

    /// t14-lock REQUESTS R2: a chain a master-key holder froze at the ceiling gives way to
    /// the owner's later base below the line, and only to a later one.
    #[test]
    fn a_frozen_chain_gives_way_to_a_later_base_below_the_line() {
        let owner = NativeKeypair::from_secret_bytes(&[1; 32]);
        let device = NativeKeypair::from_secret_bytes(&[11; 32]);
        let nonce = "00112233445566778899aabbccddeeff".to_string();
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), &nonce);
        let frozen = mint_owner_base(&server, MAX_N, &owner, Some(&nonce), &device).unwrap();
        let early = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
        let none = BTreeMap::new();

        let mut lock = JoinLockState::default();
        lock.apply(&early.link, None, &none, &at(1), "");
        lock.apply(&frozen.link, None, &none, &at(2), "");
        assert_eq!(lock.chain().first().map(|l| l.n), Some(MAX_N), "an older base below the line starts nothing over");

        let restart = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
        lock.apply(&restart.link, None, &none, &at(3), "");
        assert_eq!(lock.chain().first(), Some(&restart.link), "a later base below the line is the start");
        assert!(lock.links.iter().all(|l| l.n <= FROZEN_FROM), "and the frozen links go");
        let next = mint_successor(&server, &restart.link, &restart.change, &owner.peer_id(), &device).unwrap();
        lock.apply(&next.link, None, &none, &at(4), "");
        assert_eq!(lock.chain().len(), 2, "members follow the new chain");

        let mut below = JoinLockState::default();
        let high = mint_owner_base(&server, FROZEN_FROM, &owner, Some(&nonce), &device).unwrap();
        below.apply(&high.link, None, &none, &at(1), "");
        below.apply(&restart.link, None, &none, &at(2), "");
        assert_eq!(below.chain().first().map(|l| l.n), Some(FROZEN_FROM), "a chain below the line is not frozen");
    }

    /// t14-lock REQUESTS R3: the fold takes a new base only from an owner device the view
    /// counts, and a link with a device proof (or after one) only from a counted device.
    #[test]
    fn a_link_enters_only_from_a_device_the_view_counts() {
        let owner = NativeKeypair::from_secret_bytes(&[1; 32]);
        let device = NativeKeypair::from_secret_bytes(&[11; 32]);
        let removed = NativeKeypair::from_secret_bytes(&[12; 32]);
        let nonce = "00112233445566778899aabbccddeeff".to_string();
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), &nonce);
        let o = owner.peer_id();
        let counted = |m: &str, d: &str| m == o && d == device.peer_id();
        let empty = JoinLockState::default();

        let base = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
        assert!(empty.link_allowed(&server, &base.link, &o, &counted));
        let mut bare = base.link.clone();
        bare.dev = None;
        assert!(!empty.link_allowed(&server, &bare, &o, &counted), "a base with no device proof (the master key alone)");
        let by_removed = mint_owner_base(&server, 1, &owner, Some(&nonce), &removed).unwrap();
        assert!(!empty.link_allowed(&server, &by_removed.link, &o, &counted), "a base by a device the view does not count");

        let mut lock = JoinLockState::default();
        lock.apply(&base.link, None, &BTreeMap::new(), &at(1), "");
        let next = mint_successor(&server, &base.link, &base.change, &o, &device).unwrap();
        assert!(lock.link_allowed(&server, &next.link, &o, &counted));
        let stolen = mint_successor(&server, &base.link, &base.change, &o, &removed).unwrap();
        assert!(!lock.link_allowed(&server, &stolen.link, &o, &counted), "a successor by an uncounted device");
        let mut no_dev = next.link.clone();
        no_dev.dev = None;
        assert!(!lock.link_allowed(&server, &no_dev, &o, &counted), "a successor after a proven link needs its own proof");
        assert!(lock.link_allowed(&server, &base.link, &o, &|_: &str, _: &str| false), "a link already held stays");
    }

    /// Locks with their door secrets.
    type Locks = Vec<(LockLink, JoinSecret)>;

    /// A chain of `len` locks of one server with their doors, and two forks of the newest
    /// lock (its predecessor's successors, made by another device).
    fn locks_of(len: usize) -> (String, Locks, Locks) {
        let owner = NativeKeypair::from_secret_bytes(&[1; 32]);
        let device = NativeKeypair::from_secret_bytes(&[11; 32]);
        let other = NativeKeypair::from_secret_bytes(&[12; 32]);
        let nonce = "00112233445566778899aabbccddeeff".to_string();
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), &nonce);
        let door = |l: &join_lock::NewLock| JoinSecret(hex::encode(l.door.as_slice()));
        let mut all = vec![mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap()];
        for _ in 1..len {
            let last = all.last().expect("never empty");
            all.push(mint_successor(&server, &last.link, &last.change, &owner.peer_id(), &device).unwrap());
        }
        let prev = &all[all.len().saturating_sub(2)];
        let forks = (0..2)
            .map(|_| {
                let f = mint_successor(&server, &prev.link, &prev.change, &owner.peer_id(), &other).unwrap();
                (f.link.clone(), door(&f))
            })
            .collect();
        (server, all.iter().map(|l| (l.link.clone(), door(l))).collect(), forks)
    }

    fn grant(i: usize) -> String {
        format!("{:0>44}.{:0>64}", i, i)
    }

    fn clock(ms: u64, c: u32) -> HlcTimestamp {
        HlcTimestamp { physical_ms: ms, counter: c, actor: "o".into() }
    }

    /// A tiny deterministic generator: the property tests below need no crate for it.
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// One `JoinLock` op as the fold takes it: link, door, grants, clock, by the owner.
    type Op = (LockLink, Option<JoinSecret>, BTreeMap<String, String>, HlcTimestamp, bool);

    /// Grant ops of every kind the bounds meet: the owner's own keys past `GRANT_DEVICES`
    /// and past its grant cap, the same keys filed by others, staff holders past the key
    /// cap, one holder flooding, a 0.13 master key, grant strings replayed under their key
    /// and others at older and newer clocks, older change keys. Each op on a lock with a
    /// door carries it (`doors` = which do), so every order holds the door before a grant.
    fn flood(links: &[(LockLink, Option<JoinSecret>)], rng: &mut Rng, ops: usize) -> Vec<Op> {
        let mut out = Vec::new();
        let mut g = 0;
        for op in 0..ops {
            let (link, door) = links[rng.below(links.len())].clone();
            let mut grants = BTreeMap::new();
            for _ in 0..1 + rng.below(64) {
                let key = match rng.below(5) {
                    0 => format!("owner/d{:02}", rng.below(12)),
                    1 => format!("flood/d{:03}", rng.below(400)),
                    2 => "legacy".to_string(),
                    _ => format!("mod{:02}/d{}", rng.below(60), rng.below(9)),
                };
                g += 1;
                // Now and then a grant string seen before comes back.
                let replay = g > 10 && rng.below(8) == 0;
                grants.insert(key, grant(if replay { 1 + rng.below(g - 1) } else { g }));
            }
            out.push((link, door, grants, clock(1_000 + rng.below(50) as u64, op as u32), rng.below(3) == 0));
        }
        out
    }

    fn folded(ops: &[Op]) -> JoinLockState {
        let mut lock = JoinLockState::default();
        for (link, door, grants, at, by_owner) in ops {
            lock.apply_op(link, door.as_ref(), grants, at, "owner", *by_owner);
        }
        lock
    }

    /// The chain's locks with their doors, a fork that holds its door and one that never
    /// does: what the property tests fold.
    fn fork_links(len: usize) -> Vec<(LockLink, Option<JoinSecret>)> {
        let (_, locks, forks) = locks_of(len);
        let mut links: Vec<(LockLink, Option<JoinSecret>)> = locks.into_iter().map(|(l, d)| (l, Some(d))).collect();
        links.push((forks[0].0.clone(), Some(forks[0].1.clone())));
        links.push((forks[1].0.clone(), None));
        links
    }

    /// HOL-SEC-260: whatever grants arrive, the fold keeps those of the newest
    /// `KEPT_CHANGES` change keys whose door it holds, the shared pool at most
    /// `MAX_GRANT_KEYS` keys less the owner pool's, one grant each, the owner pool at most
    /// `GRANT_DEVICES` keys of `OWNER_GRANTS_PER_KEY`, only what the owner's own ops filed
    /// for its own devices; a flooding holder loses first.
    #[test]
    fn a_grant_flood_keeps_the_lock_within_its_bounds() {
        let (_, locks, _) = locks_of(4);
        let links: Vec<(LockLink, Option<JoinSecret>)> = locks.iter().map(|(l, d)| (l.clone(), Some(d.clone()))).collect();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let ops = flood(&links, &mut rng, 400);
        let lock = folded(&ops);
        let newest: BTreeSet<&str> = locks[2..].iter().map(|(l, _)| l.change.as_str()).collect();
        assert_eq!(lock.grants.keys().map(String::as_str).collect::<BTreeSet<_>>(), newest, "only the two newest change keys");
        for (change, by_key) in &lock.grants {
            let pool = lock.owner_grants.get(change).expect("the owner filed grants for its devices");
            assert_eq!(pool.len(), join_lock::GRANT_DEVICES, "the owner pool keeps eight keys");
            assert!(pool.keys().all(|k| k.starts_with("owner/")), "only the owner's own devices");
            assert!(pool.values().all(|v| v.len() == OWNER_GRANTS_PER_KEY), "each with its four newest grants");
            for (key, held) in pool {
                let filed: BTreeSet<&String> = ops
                    .iter()
                    .filter(|(l, _, _, _, by)| *by && l.change == *change)
                    .filter_map(|(_, _, g, ..)| g.get(key))
                    .collect();
                assert!(held.iter().all(|g| filed.contains(g)), "an owner-pool grant is one the owner filed");
            }
            assert_eq!(by_key.len(), MAX_GRANT_KEYS - pool.len(), "precondition: the flood filled the shared pool");
            assert!(by_key.values().all(|v| v.len() == GRANTS_PER_KEY), "one grant per shared key");
            let flood = by_key.keys().filter(|k| k.starts_with("flood/")).count();
            let mods: BTreeSet<&str> = by_key.keys().filter(|k| k.starts_with("mod")).map(|k| join_lock::grant_holder(k)).collect();
            assert!(by_key.contains_key("legacy"), "a holder with one key keeps it");
            assert!(flood <= by_key.len() / mods.len().max(1) + 1, "the flooding holder loses first ({flood})");
        }
        let held: usize = [&lock.grants, &lock.owner_grants].iter().flat_map(|m| m.values()).flat_map(|m| m.values()).map(Vec::len).sum();
        assert_eq!(lock.grant_at.len(), held, "a clock for every grant held, none for one gone");
    }

    /// The kept set is a function of the ops ever folded, not of their order: a late op
    /// folded on top of a checkpoint's lock lands where a fold in clock order puts it,
    /// forks and replayed grant strings included (HOL-SEC-260 F2, F7).
    #[test]
    fn the_kept_grants_do_not_depend_on_the_order_ops_fold_in() {
        let links = fork_links(3);
        for seed in 1..6u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
            let ops = flood(&links, &mut rng, 160);
            let want = serde_json::to_string(&folded(&ops)).unwrap();
            let mut reversed = ops.clone();
            reversed.reverse();
            assert_eq!(serde_json::to_string(&folded(&reversed)).unwrap(), want, "seed {seed}: reversed");
            let mut shuffled = ops.clone();
            for i in (1..shuffled.len()).rev() {
                shuffled.swap(i, rng.below(i + 1));
            }
            assert_eq!(serde_json::to_string(&folded(&shuffled)).unwrap(), want, "seed {seed}: shuffled");
            // A base: half the ops, then the rest on top of it.
            let (first, rest) = shuffled.split_at(shuffled.len() / 2);
            let mut base = folded(first);
            for (link, door, grants, at, by_owner) in rest {
                base.apply_op(link, door.as_ref(), grants, at, "owner", *by_owner);
            }
            assert_eq!(serde_json::to_string(&base).unwrap(), want, "seed {seed}: on a base");
        }
    }

    /// `decides` (what a checkpoint's lock leaves out of a fold) is true exactly when
    /// folding the op changes nothing: else an op the base said it decided would be lost
    /// to every replica folding from that base, or one it did not would ride every log.
    #[test]
    fn decides_is_true_exactly_when_folding_the_op_changes_nothing() {
        let links = fork_links(4);
        let mut rng = Rng(0xddb1a5e5);
        let history = flood(&links[..3], &mut rng, 200);
        let mut lock = folded(&history);
        // Doors at a known clock, and the newest lock and the forks with no grant yet.
        for (link, door) in &links[..3] {
            lock.apply(link, door.as_ref(), &BTreeMap::new(), &clock(1_020, 0), "owner");
        }
        for (link, _) in &links[3..] {
            lock.apply(link, None, &BTreeMap::new(), &clock(1_020, 1), "owner");
        }
        let before = serde_json::to_string(&lock).unwrap();
        let mut candidates: Vec<Op> = flood(&links, &mut rng, 300);
        // Ops already folded, at their own clock, an earlier and a later one, by either author.
        for (link, door, grants, at, by_owner) in history.iter().step_by(7) {
            for ms in [at.physical_ms - 1, at.physical_ms, at.physical_ms + 1] {
                for by in [*by_owner, !*by_owner] {
                    candidates.push((link.clone(), door.clone(), grants.clone(), clock(ms, at.counter), by));
                }
            }
        }
        // A grant already filed under another key, at a later clock.
        for (link, door, grants, at, _) in history.iter().step_by(11) {
            for (i, g) in grants.values().enumerate() {
                let key = format!("mod{:02}/d{}", rng.below(60), i % 9);
                candidates.push((link.clone(), door.clone(), BTreeMap::from([(key, g.clone())]), clock(at.physical_ms + 30, 0), false));
            }
        }
        // A door again, below and above the clock that set it, and a fork's door at last.
        for (link, door) in &links {
            for ms in [1_019, 1_020, 1_021] {
                candidates.push((link.clone(), door.clone(), BTreeMap::new(), clock(ms, 0), false));
            }
        }
        let (mut decided, mut open) = (0, 0);
        for (link, door, grants, at, by_owner) in &candidates {
            let mut after = lock.clone();
            after.apply_op(link, door.as_ref(), grants, at, "owner", *by_owner);
            let unchanged = serde_json::to_string(&after).unwrap() == before;
            assert_eq!(lock.decides(link, door.as_ref(), grants, at, "owner", *by_owner), unchanged, "{grants:?} door {} at {at:?} on {}", door.is_some(), link.n);
            if unchanged { decided += 1 } else { open += 1 }
        }
        assert!(decided > 20 && open > 20, "precondition: both answers exercised ({decided} decided, {open} open)");
    }

    /// A peer id of the gate's shape per `i`.
    fn pid(i: usize) -> String {
        const B58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
        let mut id = String::from("12D3KooW");
        let mut n = i;
        for _ in 0..4 {
            id.push(B58[n % B58.len()] as char);
            n /= B58.len();
        }
        format!("{id:z<52}")
    }

    /// HOL-SEC-260 F3, F6: what a mod files under the owner's identity is the shared
    /// pool's, one grant a key, ranked with every other holder's; the owner pool holds
    /// only what the owner's own ops filed for its own devices, four deep, out of reach.
    #[test]
    fn a_mods_grants_under_the_owner_get_no_owner_allowance() {
        let (_, locks, _) = locks_of(1);
        let (base, door) = &locks[0];
        let mut lock = JoinLockState::default();
        let real = "owner/real".to_string();
        lock.apply_op(base, Some(door), &BTreeMap::from([(real.clone(), grant(1))]), &clock(1, 0), "owner", true);
        lock.apply_op(base, None, &BTreeMap::from([("mod01/d1".to_string(), grant(2))]), &clock(2, 0), "owner", true);
        for i in 0..6 {
            let grants = BTreeMap::from([(real.clone(), grant(100 + i)), ("owner/junk".to_string(), grant(200 + i))]);
            lock.apply(base, None, &grants, &clock(10 + i as u64, 0), "owner");
        }
        let pool = &lock.owner_grants[&base.change];
        assert_eq!(pool.keys().collect::<Vec<_>>(), vec![&real], "only the owner's own device key, filed by the owner");
        assert_eq!(pool[&real], vec![grant(1)], "a mod's grants never enter the owner pool");
        assert_eq!(lock.grants[&base.change]["owner/junk"], vec![grant(205)], "a mod's key under the owner keeps one grant");
        assert_eq!(lock.grants[&base.change][&real], vec![grant(105)], "the shared pool keeps its newest");
        assert_eq!(lock.grants_for(&base.change, &real), vec![&grant(1), &grant(105)], "the owner's own grant still opens");
        assert!(lock.grants[&base.change].contains_key("mod01/d1"), "the owner's grant to a mod is the shared pool's");
    }

    /// HOL-SEC-260: past the cap the shared pool takes one key of every holder a round,
    /// so a light holder keeps its keys whatever order the change key gives the holders.
    #[test]
    fn a_light_holder_keeps_its_keys_past_the_cap() {
        let mut keys: Vec<String> = (0..300).map(|i| format!("heavy/d{i:03}")).collect();
        keys.extend((0..10).map(|i| format!("light/d{i}")));
        for c in 0..20 {
            let kept = kept_grant_keys(&format!("change-{c}"), MAX_GRANT_KEYS, keys.iter().map(String::as_str));
            assert_eq!(kept.iter().filter(|k| k.starts_with("light/")).count(), 10, "change key {c}");
        }
    }

    /// HOL-SEC-260 F3: the owner's keeper offers its own device's key while the owner pool
    /// lacks it, even when a mod already filed it in the shared pool; anyone else does not.
    #[test]
    fn the_owner_offers_its_own_key_the_shared_pool_holds() {
        let (_, locks, _) = locks_of(1);
        let (base, door) = &locks[0];
        let mut lock = JoinLockState::default();
        lock.apply(base, Some(door), &BTreeMap::from([("owner/d1".to_string(), grant(1))]), &clock(1, 0), "owner");
        let wanted = ["owner/d1"];
        assert_eq!(lock.keys_to_offer(&base.change, "owner", true, &wanted).into_iter().collect::<Vec<_>>(), vec!["owner/d1"]);
        assert!(lock.keys_to_offer(&base.change, "owner", false, &wanted).is_empty(), "a mod sees it held");
    }

    /// HOL-SEC-260 F11: a lock no fold made (a 0.14 base: four grants under every key,
    /// keys past the cap, links out of order, a key the gate refuses, clocks by grant
    /// string) is bounded when adopted, so an op it holds already is one it decides.
    #[test]
    fn a_base_lock_is_bounded_when_adopted() {
        let (_, locks, _) = locks_of(2);
        let mut lock = JoinLockState::default();
        for (l, d) in &locks {
            lock.apply(l, Some(d), &BTreeMap::new(), &clock(1, 0), "owner");
        }
        let change = locks[1].0.change.clone();
        let (mut keys, mut dated) = (serde_json::Map::new(), serde_json::Map::new());
        for k in 0..300 {
            let held: Vec<String> = (0..4).map(|i| grant(k * 4 + i)).collect();
            for (i, g) in held.iter().enumerate() {
                dated.insert(g.clone(), serde_json::to_value(clock(10 + (k * 4 + i) as u64, 0)).unwrap());
            }
            keys.insert(format!("{}/{}", pid(k % 40), pid(1_000 + k)), serde_json::to_value(held).unwrap());
        }
        // Keys the gate refuses, each its holder's only key so no cap drops it first.
        let wide_device = format!("{}/{}", pid(900), "1".repeat(500));
        let wide_holder = format!("{}/{}", "1".repeat(500), pid(901));
        keys.insert(wide_device.clone(), serde_json::json!([grant(9_999)]));
        keys.insert(wide_holder.clone(), serde_json::json!([grant(9_997)]));
        let mut json = serde_json::to_value(&lock).unwrap();
        json["grants"] = serde_json::json!({ change.clone(): keys });
        // An owner pool holding a key that is no device of the owner's.
        json["owner_grants"] = serde_json::json!({ change.clone(): { format!("{}/{}", pid(2), pid(2_000)): [grant(9_998)] } });
        json["grant_at"] = serde_json::Value::Object(dated);
        let reversed: Vec<serde_json::Value> = json["links"].as_array().unwrap().iter().rev().cloned().collect();
        json["links"] = serde_json::Value::Array(reversed);
        let unbounded: JoinLockState = serde_json::from_value(json).unwrap();
        let mut base = unbounded.clone();
        base.rebound("owner");
        let by_key = &base.grants[&change];
        assert_eq!(by_key.len(), MAX_GRANT_KEYS, "the shared pool's cap");
        assert!(by_key.values().all(|v| v.len() == GRANTS_PER_KEY), "one grant a key");
        assert!(!by_key.contains_key(&wide_device) && !by_key.contains_key(&wide_holder), "the keys the gate refuses are gone");
        assert!(base.links.windows(2).all(|w| link_order(&w[0]) <= link_order(&w[1])), "links in the fold's order");
        assert!(base.owner_pool_keys(&change).is_empty(), "the owner pool keeps only the owner's own devices");
        let (key, held) = by_key.iter().next().unwrap();
        let at = base.grant_at[&element(Pool::Shared, &change, key, &held[0])].clone();
        assert_eq!(at, clock(10 + held[0][..44].parse::<u64>().unwrap(), 0), "a 0.14 clock moves to its element");
        let op = BTreeMap::from([(key.clone(), held[0].clone())]);
        assert!(base.decides(&locks[1].0, None, &op, &at, "owner", false), "a held grant at its clock is decided");
        assert!(!unbounded.decides(&locks[1].0, None, &op, &at, "owner", false), "precondition: unbounded, folding it trims the rest");
    }

    /// Past the cap a tie between equally heavy holders is broken by an order the change
    /// key reshuffles, never by the holders' ids: no identity always loses.
    #[test]
    fn a_tie_between_holders_is_not_broken_by_their_ids() {
        let keys: Vec<String> = (0..=MAX_GRANT_KEYS).map(|h| format!("h{h:03}/d")).collect();
        let lost: BTreeSet<String> = (0..20)
            .map(|c| {
                let kept = kept_grant_keys(&format!("change-{c}"), MAX_GRANT_KEYS, keys.iter().map(String::as_str));
                assert_eq!(kept.len(), MAX_GRANT_KEYS);
                keys.iter().find(|k| !kept.contains(k.as_str())).cloned().unwrap()
            })
            .collect();
        assert!(lost.len() > 5, "the holder that loses changes with the change key: {lost:?}");
    }
}

#[cfg(test)]
#[path = "lock_state_review_tests.rs"]
mod review_tests;
