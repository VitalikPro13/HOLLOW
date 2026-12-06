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
/// Grant keys kept per change key (HOL-SEC-260): past it the holder with the most keys
/// loses one, and the owner's first `GRANT_DEVICES` keys always stay.
pub(crate) const MAX_GRANT_KEYS: usize = 256;
/// Grants kept per grant key of the owner: a garbage grant cannot push out a real one
/// unless it is repeated this often.
pub(crate) const OWNER_GRANTS_PER_KEY: usize = 4;
/// Grants kept per grant key of an admin or mod: the newest.
pub(crate) const GRANTS_PER_KEY: usize = 1;

fn grants_per_key(owner: &str, key: &str) -> usize {
    if join_lock::grant_holder(key) == owner { OWNER_GRANTS_PER_KEY } else { GRANTS_PER_KEY }
}

/// The grant keys of `change` the fold keeps out of `keys`, a pure function of the set:
/// within each holder its keys in key order, the owner's first `GRANT_DEVICES` first,
/// then round by round one key of every holder (a holder past the others loses first),
/// holders within a round in an order the change key reshuffles. `lock_keeper` offers
/// only keys this keeps, so a keeper never re-grants what the fold evicts.
pub(crate) fn kept_grant_keys<'a>(change: &str, owner: &str, keys: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut by_holder: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for key in keys {
        by_holder.entry(join_lock::grant_holder(key)).or_default().insert(key);
    }
    let total: usize = by_holder.values().map(BTreeSet::len).sum();
    if total <= MAX_GRANT_KEYS {
        return by_holder.into_values().flatten().collect();
    }
    let mut ranked: Vec<(bool, usize, [u8; 32], &str)> = Vec::with_capacity(total);
    for (holder, held) in by_holder {
        let shuffle: [u8; 32] = sha2::Sha256::digest([b"hollow-grant-order1\0", change.as_bytes(), b"\0", holder.as_bytes()].concat()).into();
        for (r, key) in held.into_iter().enumerate() {
            let exempt = holder == owner && r < join_lock::GRANT_DEVICES;
            ranked.push((!exempt, r, shuffle, key));
        }
    }
    ranked.sort_unstable();
    ranked.into_iter().take(MAX_GRANT_KEYS).map(|(.., key)| key).collect()
}

#[derive(Clone, Serialize, Deserialize)]
struct Door {
    n: u64,
    secret: JoinSecret,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct JoinLockState {
    /// Chain links by number, owner-signed ones included. Two links may share a
    /// number: a fork, or a lock and the owner's re-signing of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<LockLink>,
    /// Door secrets by the door's public half.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    doors: BTreeMap<String, Door>,
    /// Sealed change keys: change key -> master -> grants.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    grants: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    /// Clock of the newest op that set a door, and of the newest removal from the
    /// server or from its moderation: the lock is due to move when the second is later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    door_hlc: Option<HlcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removal_hlc: Option<HlcTimestamp>,
    /// The clock of the op that carried each grant: a master keeps its newest few by
    /// clock, never by the order they arrived in.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    grant_at: BTreeMap<String, HlcTimestamp>,
    /// The clock of the op that first applied each owner-signed base (by its door): what
    /// tells a new start below a frozen chain from an old base.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    base_at: BTreeMap<String, HlcTimestamp>,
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

    /// Fold one `JoinLock` op of a server whose anchor owner is `owner`.
    pub(super) fn apply(&mut self, link: &LockLink, door: Option<&JoinSecret>, grants: &BTreeMap<String, String>, hlc: &HlcTimestamp, owner: &str) {
        if !self.links.iter().any(|l| l == link) {
            let at = self.links.partition_point(|l| l.n <= link.n);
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
            let at = self.grant_at.entry(grant.clone()).or_insert_with(|| hlc.clone());
            if hlc < at {
                *at = hlc.clone();
            }
            let held = self.grants.entry(link.change.clone()).or_default().entry(key.clone()).or_default();
            if !held.contains(grant) {
                held.push(grant.clone());
            }
        }
        self.prune(owner);
    }

    /// Whether this lock already holds everything `JoinLock { link, door, grants }`
    /// writes, so folding it changes nothing: the link, its door (or one too old to
    /// keep) and every grant at no later clock, or one the fold would evict at once
    /// (its change key not kept, its key ranked out by `kept_grant_keys`, or newer
    /// grants filling its key). Mirrors `apply` and `prune` exactly.
    pub(super) fn decides(&self, link: &LockLink, door: Option<&JoinSecret>, grants: &BTreeMap<String, String>, at: &HlcTimestamp, owner: &str) -> bool {
        let top = self.doors.values().map(|d| d.n).max().unwrap_or(0);
        let floor = top.saturating_sub(DOORS_KEPT);
        // `apply` raises `door_hlc` and lowers `base_at` and `grant_at` to the op's clock.
        let door_set = door.filter(|s| door_matches(s, link)).is_none_or(|_| {
            (self.doors.contains_key(&link.door) || link.n < floor) && self.door_hlc.as_ref().is_some_and(|h| h >= at)
        });
        if !self.links.iter().any(|l| l == link)
            || !door_set
            || link.is_base() && self.base_at.get(&link.door).is_none_or(|h| h > at)
            || grants.values().any(|g| self.grant_at.get(g).is_some_and(|h| h > at))
        {
            return false;
        }
        if grants.is_empty() || !self.kept_changes().contains(link.change.as_str()) {
            return true;
        }
        let held_keys = self.grants.get(&link.change);
        let keys = held_keys.into_iter().flat_map(|m| m.keys()).chain(grants.keys()).map(String::as_str);
        let kept = kept_grant_keys(&link.change, owner, keys);
        grants.iter().all(|(key, grant)| {
            if !kept.contains(key.as_str()) {
                return true;
            }
            let held = self.grants_for(&link.change, key);
            let when = |g: &String| self.grant_at.get(g);
            if held.contains(grant) {
                return true;
            }
            // The clock `apply` files it under: one this grant already has, else the op's.
            let mine = (when(grant).unwrap_or(at), grant.as_str());
            let limit = grants_per_key(owner, key);
            let newer = held.iter().filter(|g| when(g).map(|h| (h, g.as_str())) > Some(mine)).count();
            held.len() <= limit && newer >= limit
        })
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
    /// we hold the door of where a fork offers two.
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

    /// The grants sealed to `master` for this change key.
    pub fn grants_for(&self, change: &str, master: &str) -> &[String] {
        self.grants.get(change).and_then(|m| m.get(master)).map(Vec::as_slice).unwrap_or(&[])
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

    /// The change keys whose grants are kept: those of the links at the highest numbers,
    /// at most `KEPT_CHANGES`, a fork's siblings ordered by change key. A pure function of
    /// the links, so a late op never finds a set its order would have made otherwise.
    fn kept_changes(&self) -> BTreeSet<&str> {
        let mut links: Vec<&LockLink> = self.links.iter().collect();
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

    /// The grant keys of `change` held now.
    pub fn grant_keys(&self, change: &str) -> impl Iterator<Item = &str> {
        self.grants.get(change).into_iter().flat_map(|m| m.keys()).map(String::as_str)
    }

    /// Links from the chain's start on, doors for the newest few numbers, grants for the
    /// kept change keys within their bounds.
    fn prune(&mut self, owner: &str) {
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
        let grant_at = &self.grant_at;
        let when = |g: &String| grant_at.get(g).cloned();
        for (change, by_key) in self.grants.iter_mut() {
            let kept: BTreeSet<String> = kept_grant_keys(change, owner, by_key.keys().map(String::as_str)).into_iter().map(str::to_string).collect();
            by_key.retain(|key, _| kept.contains(key));
            for (key, held) in by_key.iter_mut() {
                held.sort_by(|a, b| when(a).cmp(&when(b)).then_with(|| a.cmp(b)));
                let excess = held.len().saturating_sub(grants_per_key(owner, key));
                held.drain(..excess);
            }
        }
        let kept: std::collections::HashSet<&String> = self.grants.values().flat_map(|m| m.values().flatten()).collect();
        self.grant_at.retain(|g, _| kept.contains(g));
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

    /// A chain of `len` locks of one server, each with its change key.
    fn chain_of(len: usize) -> (String, Vec<LockLink>) {
        let (server, locks) = locks_of(len);
        (server, locks.into_iter().map(|(l, _)| l).collect())
    }

    /// [`chain_of`] with each lock's door secret.
    fn locks_of(len: usize) -> (String, Vec<(LockLink, JoinSecret)>) {
        let owner = NativeKeypair::from_secret_bytes(&[1; 32]);
        let device = NativeKeypair::from_secret_bytes(&[11; 32]);
        let nonce = "00112233445566778899aabbccddeeff".to_string();
        let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), &nonce);
        let door = |l: &join_lock::NewLock| JoinSecret(hex::encode(l.door.as_slice()));
        let mut lock = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
        let mut locks = vec![(lock.link.clone(), door(&lock))];
        for _ in 1..len {
            lock = mint_successor(&server, &lock.link, &lock.change, &owner.peer_id(), &device).unwrap();
            locks.push((lock.link.clone(), door(&lock)));
        }
        (server, locks)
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

    /// Grant ops of every kind the bounds meet: the owner's keys past `GRANT_DEVICES`
    /// and past its grant cap, staff holders past the key cap, one holder flooding, a
    /// 0.13 master key, repeated keys at older and newer clocks, older change keys.
    fn flood(links: &[LockLink], rng: &mut Rng, ops: usize) -> Vec<(LockLink, BTreeMap<String, String>, HlcTimestamp)> {
        let mut out = Vec::new();
        let mut g = 0;
        for op in 0..ops {
            let link = links[rng.below(links.len())].clone();
            let mut grants = BTreeMap::new();
            for _ in 0..1 + rng.below(64) {
                let key = match rng.below(5) {
                    0 => format!("owner/d{:02}", rng.below(12)),
                    1 => format!("flood/d{:03}", rng.below(400)),
                    2 => "legacy".to_string(),
                    _ => format!("mod{:02}/d{}", rng.below(60), rng.below(9)),
                };
                g += 1;
                grants.insert(key, grant(g));
            }
            out.push((link, grants, clock(1_000 + rng.below(50) as u64, op as u32)));
        }
        out
    }

    fn folded(ops: &[(LockLink, BTreeMap<String, String>, HlcTimestamp)]) -> JoinLockState {
        let mut lock = JoinLockState::default();
        for (link, grants, at) in ops {
            lock.apply(link, None, grants, at, "owner");
        }
        lock
    }

    /// HOL-SEC-260: whatever grants arrive, the fold keeps those of the newest
    /// `KEPT_CHANGES` change keys, at most `MAX_GRANT_KEYS` keys each, the owner's first
    /// `GRANT_DEVICES` keys among them with up to `OWNER_GRANTS_PER_KEY` grants and every
    /// other key one; a flooding holder loses its own keys first.
    #[test]
    fn a_grant_flood_keeps_the_lock_within_its_bounds() {
        let (_, links) = chain_of(4);
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let lock = folded(&flood(&links, &mut rng, 400));
        let newest: BTreeSet<&str> = links[2..].iter().map(|l| l.change.as_str()).collect();
        assert_eq!(lock.grants.keys().map(String::as_str).collect::<BTreeSet<_>>(), newest, "only the two newest change keys");
        for by_key in lock.grants.values() {
            assert_eq!(by_key.len(), MAX_GRANT_KEYS, "precondition: the flood filled the cap");
            let owner: Vec<&String> = by_key.keys().filter(|k| k.starts_with("owner/")).collect();
            assert_eq!(owner.len(), join_lock::GRANT_DEVICES, "the owner's first eight keys stay");
            assert!(owner.iter().all(|k| by_key[*k].len() == OWNER_GRANTS_PER_KEY), "each with its four newest grants");
            assert!(by_key.iter().filter(|(k, _)| !k.starts_with("owner/")).all(|(_, v)| v.len() == GRANTS_PER_KEY));
            let flood = by_key.keys().filter(|k| k.starts_with("flood/")).count();
            let mods: BTreeSet<&str> = by_key.keys().filter(|k| k.starts_with("mod")).map(|k| join_lock::grant_holder(k)).collect();
            assert!(by_key.contains_key("legacy"), "a holder with one key keeps it");
            assert!(flood <= by_key.len() / mods.len().max(1) + 1, "the flooding holder loses first ({flood})");
        }
        let held: usize = lock.grants.values().flat_map(|m| m.values()).map(Vec::len).sum();
        assert_eq!(lock.grant_at.len(), held, "a clock for every grant held, none for one gone");
    }

    /// The kept set is a function of the grants ever folded, not of their order: a late
    /// op folded on top of a checkpoint's lock lands where a fold in clock order puts it.
    #[test]
    fn the_kept_grants_do_not_depend_on_the_order_ops_fold_in() {
        let (_, links) = chain_of(3);
        for seed in 1..6u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
            let ops = flood(&links, &mut rng, 120);
            let want = serde_json::to_string(&folded(&ops)).unwrap();
            let mut reversed = ops.clone();
            reversed.reverse();
            assert_eq!(serde_json::to_string(&folded(&reversed)).unwrap(), want, "seed {seed}: reversed");
            let mut shuffled = ops.clone();
            for i in (1..shuffled.len()).rev() {
                shuffled.swap(i, rng.below(i + 1));
            }
            assert_eq!(serde_json::to_string(&folded(&shuffled)).unwrap(), want, "seed {seed}: shuffled");
        }
    }

    /// `decides` (what a checkpoint's lock leaves out of a fold) is true exactly when
    /// folding the op changes nothing: else an op the base said it decided would be lost
    /// to every replica folding from that base, or one it did not would ride every log.
    #[test]
    fn decides_is_true_exactly_when_folding_the_op_changes_nothing() {
        let (_, locks) = locks_of(4);
        let links: Vec<LockLink> = locks.iter().map(|(l, _)| l.clone()).collect();
        let mut rng = Rng(0xddb1a5e5);
        let history = flood(&links[..3], &mut rng, 200);
        let mut lock = folded(&history);
        // Doors at a known clock, and the newest lock with no grant yet.
        for (link, door) in &locks[..3] {
            lock.apply(link, Some(door), &BTreeMap::new(), &clock(1_020, 0), "owner");
        }
        lock.apply(&links[3], None, &BTreeMap::new(), &clock(1_020, 1), "owner");
        let before = serde_json::to_string(&lock).unwrap();
        type Candidate = (LockLink, Option<JoinSecret>, BTreeMap<String, String>, HlcTimestamp);
        let mut candidates: Vec<Candidate> =
            flood(&links, &mut rng, 300).into_iter().map(|(l, g, at)| (l, None, g, at)).collect();
        // Ops already folded, at their own clock, an earlier and a later one.
        for (link, grants, at) in history.iter().step_by(7) {
            for ms in [at.physical_ms - 1, at.physical_ms, at.physical_ms + 1] {
                candidates.push((link.clone(), None, grants.clone(), clock(ms, at.counter)));
            }
        }
        // A grant already filed under another key, at a later clock: it keeps its own.
        for (link, grants, at) in history.iter().step_by(11) {
            for (i, g) in grants.values().enumerate() {
                let key = format!("mod{:02}/d{}", rng.below(60), i % 9);
                candidates.push((link.clone(), None, BTreeMap::from([(key, g.clone())]), clock(at.physical_ms + 30, 0)));
            }
        }
        // A door again, below and above the clock that set it.
        for (link, door) in &locks[..3] {
            for ms in [1_019, 1_020, 1_021] {
                candidates.push((link.clone(), Some(door.clone()), BTreeMap::new(), clock(ms, 0)));
            }
        }
        let (mut decided, mut open) = (0, 0);
        for (link, door, grants, at) in &candidates {
            let mut after = lock.clone();
            after.apply(link, door.as_ref(), grants, at, "owner");
            let unchanged = serde_json::to_string(&after).unwrap() == before;
            assert_eq!(lock.decides(link, door.as_ref(), grants, at, "owner"), unchanged, "{grants:?} door {} at {at:?} on {}", door.is_some(), link.n);
            if unchanged { decided += 1 } else { open += 1 }
        }
        assert!(decided > 20 && open > 20, "precondition: both answers exercised ({decided} decided, {open} open)");

        // A key holding more than its cap (a 0.14 base kept four for every key): a grant
        // older than all four is evicted, yet folding it trims the other three.
        let mut loose = JoinLockState::default();
        let key = "mod01/d1".to_string();
        for i in 0..4 {
            loose.apply(&links[3], None, &BTreeMap::from([(key.clone(), grant(9_000 + i))]), &clock(2_000 + i as u64, 0), "mod01");
        }
        assert_eq!(loose.grants_for(&links[3].change, &key).len(), 4, "precondition: four kept under the 0.14 rule");
        let old = BTreeMap::from([(key, grant(8_999))]);
        assert!(!loose.decides(&links[3], None, &old, &clock(1_999, 0), "owner"), "folding it changes the key");
    }

    /// Past the cap a tie between equally heavy holders is broken by an order the change
    /// key reshuffles, never by the holders' ids: no identity always loses.
    #[test]
    fn a_tie_between_holders_is_not_broken_by_their_ids() {
        let keys: Vec<String> = (0..=MAX_GRANT_KEYS).map(|h| format!("h{h:03}/d")).collect();
        let lost: BTreeSet<String> = (0..20)
            .map(|c| {
                let kept = kept_grant_keys(&format!("change-{c}"), "owner", keys.iter().map(String::as_str));
                assert_eq!(kept.len(), MAX_GRANT_KEYS);
                keys.iter().find(|k| !kept.contains(k.as_str())).cloned().unwrap()
            })
            .collect();
        assert!(lost.len() > 5, "the holder that loses changes with the change key: {lost:?}");
    }
}
