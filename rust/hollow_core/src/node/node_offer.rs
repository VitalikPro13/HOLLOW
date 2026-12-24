//! Storage node offers between friends (storage nodes phase 1, decision D3, design V2 B).
//!
//! An owner offers its node to friends it picked; each friend accepts that exact address
//! once or declines, and may change its mind. Offers, choices and the owner's own node
//! settings are statements signed by a DEVICE key under their own domains: the master key
//! sits on every device (a removed one and a restored backup too), so it proves nothing.
//! A statement counts only while `Roster::authority()` over the roster we hold for its
//! identity counts the signing device, the same verdict the node itself writes by. Each
//! verifies alone, so a sibling that forwards one is never taken at its word.
//!
//! Everything here is store-level, so the app and the push fetch run the same gates.

use std::collections::{BTreeSet, HashMap};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::identity::native_identity::NativeKeypair;
use crate::storage::messages::node_store::NodeOfferRow;
use crate::storage::MessageStore;

pub(crate) const OFFER_DOMAIN: &[u8] = b"hollow-node-offer1";
pub(crate) const CHOICE_DOMAIN: &[u8] = b"hollow-node-choice2";
pub(crate) const OWN_DOMAIN: &[u8] = b"hollow-node-own1";
pub(crate) const ADDR_DOMAIN: &[u8] = b"hollow-node-addr1";
pub(crate) const NODE_ID_DOMAIN: &[u8] = b"hollow-node-id1";

/// Largest offer or choice on the wire; an own grant list may run larger.
pub(crate) const MAX_STMT_BYTES: usize = 2048;
pub(crate) const MAX_OWN_STMT_BYTES: usize = 60 * 1024;
/// Largest NodeBook frame; a bigger book goes as several, each judged alone.
pub(crate) const MAX_BOOK_BYTES: usize = 64 * 1024;
pub(crate) const MAX_PICKS: usize = 1000;
/// Signers whose newest own setting is kept per kind, so an uncounted signer's setting
/// falls back to a counted one's.
pub(crate) const OWN_KEPT_PER_KIND: usize = 16;
/// Addresses remembered per friend that we once offered (F10 tells them from strangers).
pub(crate) const OFFER_HISTORY_PER_FRIEND: usize = 8;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A node our identity used stays a removal target this long (design V2 A3, F4).
pub(crate) const ENDPOINT_KEEP_MS: i64 = 30 * DAY_MS;
/// Nodes kept per signer of our node setting, so one signer's flood evicts only its own.
pub(crate) const ENDPOINTS_PER_SIGNER: usize = 4;
/// A withdraw to a former friend is kept as long as B4 re-sends withdraws, then dropped.
pub(crate) const WITHDRAW_KEEP_MS: i64 = 30 * DAY_MS;
/// Once [`HEALTH_NOTICE_BURST`] changes of a link's answer were shown at once, one more
/// is shown per this long, and the last one always is.
const HEALTH_NOTICE_MS: i64 = 10 * 60 * 1000;
const HEALTH_NOTICE_BURST: i64 = 4;
/// Links the health book holds before it drops those of former friends.
const HEALTH_LINKS: usize = 512;

pub(crate) const KIND_NODE: &str = "node";
pub(crate) const KIND_GRANTS: &str = "grants";
pub(crate) const KIND_DEFAULT: &str = "default";

fn lp(out: &mut Vec<u8>, x: &[u8]) {
    out.extend_from_slice(&(x.len() as u32).to_be_bytes());
    out.extend_from_slice(x);
}

fn sha(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

fn key_of(id: &str) -> Option<[u8; 32]> {
    crate::crypto::safety_number::pubkey_from_peer_id(id)
}

fn verify(id: &str, msg: &[u8], sig_b64: &str) -> bool {
    let Some(k) = key_of(id) else { return false };
    let Ok(sig) = B64.decode(sig_b64) else { return false };
    let Ok(sig) = <[u8; 64]>::try_from(sig.as_slice()) else { return false };
    let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&k) else { return false };
    vk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig)).is_ok()
}

fn hex_key(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || s.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    hex::decode(s).ok()?.try_into().ok()
}

/// A node's short public name, the `nodes` hint of a BlobRef.
pub(crate) fn node_id(node_key: &[u8; 32]) -> String {
    let mut b = NODE_ID_DOMAIN.to_vec();
    b.extend_from_slice(node_key);
    hex::encode(&sha(&b)[..16])
}

/// What a choice accepts: one node key at one endpoint.
pub(crate) fn addr_digest(node_key: &[u8; 32], endpoint: &str) -> String {
    let mut b = ADDR_DOMAIN.to_vec();
    lp(&mut b, node_key);
    lp(&mut b, endpoint.as_bytes());
    hex::encode(sha(&b))
}

// -- Statements --

/// Debug names neither field: a node's endpoint and key never reach a log line.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeAddr {
    /// Hex of the node's Ed25519 public key.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub endpoint: String,
}

impl std::fmt::Debug for NodeAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NodeAddr(..)")
    }
}

impl NodeAddr {
    pub(crate) fn key_bytes(&self) -> Option<[u8; 32]> {
        hex_key(&self.key)
    }
    pub(crate) fn digest(&self) -> Option<String> {
        self.key_bytes().map(|k| addr_digest(&k, &self.endpoint))
    }
    pub(crate) fn node_id(&self) -> Option<String> {
        self.key_bytes().map(|k| node_id(&k))
    }
}

/// An owner offers `node` to `friend`; no node = withdrawn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeOfferStmt {
    #[serde(default)]
    pub v: u8,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub friend: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeAddr>,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub sig: String,
}

/// A friend accepts or declines one exact offer of an owner: the address, and the offer
/// statement itself, so an answer to an offer since withdrawn never answers a re-offer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeChoiceStmt {
    #[serde(default)]
    pub v: u8,
    #[serde(default)]
    pub friend: String,
    #[serde(default)]
    pub owner: String,
    /// Hex [`addr_digest`] of the offered address.
    #[serde(default)]
    pub addr: String,
    /// Hex [`offer_hash`] of the offer this answers.
    #[serde(default)]
    pub offer: String,
    #[serde(default)]
    pub accept: bool,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub sig: String,
}

/// One of our own node settings, signed by the device that made it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OwnStmt {
    #[serde(default)]
    pub v: u8,
    #[serde(default)]
    pub master: String,
    #[serde(default)]
    pub body: OwnBody,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub sig: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum OwnBody {
    /// Our node; `removed` forgets it.
    Node {
        #[serde(default)]
        endpoint: String,
        #[serde(default)]
        key: String,
        #[serde(default)]
        removed: bool,
    },
    /// Who may use our node: `none`, `all` (every accepted friend but those left out, so
    /// a friend added later still gets an offer) or `picked` (only those picked). Each
    /// choice keeps its own list, so switching away and back never forgets who was left out.
    Grants {
        #[serde(default)]
        mode: String,
        /// The picked friends; see `left_out` for a statement that predates it.
        #[serde(default)]
        picks: Vec<String>,
        /// The friends left out. `None` = a statement from before both lists were kept,
        /// whose one list `picks` belongs to its mode (under `all`, the left out); signed
        /// only when present, so such a statement keeps its exact bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_out: Option<Vec<String>>,
    },
    /// What to do with an incoming offer: `ask`, `always` or `never`.
    Default {
        #[serde(default)]
        value: String,
    },
}

impl Default for OwnBody {
    fn default() -> Self {
        OwnBody::Default { value: String::new() }
    }
}

impl OwnBody {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            OwnBody::Node { .. } => KIND_NODE,
            OwnBody::Grants { .. } => KIND_GRANTS,
            OwnBody::Default { .. } => KIND_DEFAULT,
        }
    }

    fn canonical(&self) -> Vec<u8> {
        let mut b = Vec::new();
        match self {
            OwnBody::Node { endpoint, key, removed } => {
                lp(&mut b, endpoint.as_bytes());
                lp(&mut b, key.as_bytes());
                b.push(u8::from(*removed));
            }
            OwnBody::Grants { mode, picks, left_out } => {
                lp(&mut b, mode.as_bytes());
                list(&mut b, picks);
                if let Some(left_out) = left_out {
                    b.push(1);
                    list(&mut b, left_out);
                }
            }
            OwnBody::Default { value } => lp(&mut b, value.as_bytes()),
        }
        b
    }

    /// The shape every holder checks; own endpoints skip the public-address rule.
    fn well_formed(&self) -> bool {
        match self {
            OwnBody::Node { endpoint, key, removed } => {
                (*removed && endpoint.is_empty() && key.is_empty())
                    || (hex_key(key).is_some()
                        && super::node_addr::endpoint_canonical(endpoint, false).as_deref() == Ok(endpoint.as_str()))
            }
            OwnBody::Grants { mode, picks, left_out } => {
                let ok = |l: &[String]| l.len() <= MAX_PICKS && l.windows(2).all(|w| w[0] < w[1]) && l.iter().all(|p| key_of(p).is_some());
                matches!(mode.as_str(), "none" | "all" | "picked") && ok(picks) && left_out.as_deref().is_none_or(ok)
            }
            OwnBody::Default { value } => matches!(value.as_str(), "ask" | "always" | "never"),
        }
    }
}

fn list(b: &mut Vec<u8>, items: &[String]) {
    b.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for p in items {
        lp(b, p.as_bytes());
    }
}

pub(crate) fn offer_bytes(s: &NodeOfferStmt) -> Vec<u8> {
    let mut b = OFFER_DOMAIN.to_vec();
    lp(&mut b, s.owner.as_bytes());
    lp(&mut b, s.friend.as_bytes());
    b.extend_from_slice(&(s.at as u64).to_be_bytes());
    match &s.node {
        Some(n) => {
            b.push(1);
            lp(&mut b, &n.key_bytes().unwrap_or_default());
            lp(&mut b, n.endpoint.as_bytes());
        }
        None => b.push(0),
    }
    lp(&mut b, s.by.as_bytes());
    b
}

pub(crate) fn choice_bytes(s: &NodeChoiceStmt) -> Vec<u8> {
    let mut b = CHOICE_DOMAIN.to_vec();
    lp(&mut b, s.friend.as_bytes());
    lp(&mut b, s.owner.as_bytes());
    lp(&mut b, &hex_key(&s.addr).unwrap_or_default());
    lp(&mut b, &hex_key(&s.offer).unwrap_or_default());
    b.push(u8::from(s.accept));
    b.extend_from_slice(&(s.at as u64).to_be_bytes());
    lp(&mut b, s.by.as_bytes());
    b
}

pub(crate) fn own_bytes(s: &OwnStmt) -> Vec<u8> {
    let mut b = OWN_DOMAIN.to_vec();
    lp(&mut b, s.master.as_bytes());
    lp(&mut b, s.body.kind().as_bytes());
    lp(&mut b, &s.body.canonical());
    b.extend_from_slice(&(s.at as u64).to_be_bytes());
    lp(&mut b, s.by.as_bytes());
    b
}

pub(crate) fn sign_offer(device: &NativeKeypair, owner: &str, friend: &str, at: i64, node: Option<NodeAddr>) -> NodeOfferStmt {
    let mut s = NodeOfferStmt { v: 1, owner: owner.into(), friend: friend.into(), at, node, by: device.peer_id(), sig: String::new() };
    s.sig = B64.encode(device.sign(&offer_bytes(&s)));
    s
}

/// What a choice names of the offer it answers: its whole signed bytes.
pub(crate) fn offer_hash(s: &NodeOfferStmt) -> String {
    hex::encode(sha(&offer_bytes(s)))
}

/// An answer to `offer` (its address, or none for a withdraw, which nobody answers).
pub(crate) fn sign_choice(device: &NativeKeypair, friend: &str, owner: &str, offer: &NodeOfferStmt, accept: bool, at: i64) -> NodeChoiceStmt {
    let addr = offer.node.as_ref().and_then(|n| n.digest()).unwrap_or_default();
    let mut s = NodeChoiceStmt {
        v: 2,
        friend: friend.into(),
        owner: owner.into(),
        addr,
        offer: offer_hash(offer),
        accept,
        at,
        by: device.peer_id(),
        sig: String::new(),
    };
    s.sig = B64.encode(device.sign(&choice_bytes(&s)));
    s
}

pub(crate) fn sign_own(device: &NativeKeypair, master: &str, body: OwnBody, at: i64) -> OwnStmt {
    let mut s = OwnStmt { v: 1, master: master.into(), body, at, by: device.peer_id(), sig: String::new() };
    s.sig = B64.encode(device.sign(&own_bytes(&s)));
    s
}

fn offer_well_formed(s: &NodeOfferStmt) -> bool {
    s.v == 1
        && key_of(&s.owner).is_some()
        && key_of(&s.friend).is_some()
        && key_of(&s.by).is_some()
        && s.owner != s.friend
        && s.node.as_ref().is_none_or(|n| {
            n.key_bytes().is_some()
                && super::node_addr::endpoint_canonical(&n.endpoint, true).as_deref() == Ok(n.endpoint.as_str())
        })
        && serde_json::to_vec(s).is_ok_and(|b| b.len() <= MAX_STMT_BYTES)
        && verify(&s.by, &offer_bytes(s), &s.sig)
}

fn choice_well_formed(s: &NodeChoiceStmt) -> bool {
    s.v == 2
        && key_of(&s.owner).is_some()
        && key_of(&s.friend).is_some()
        && key_of(&s.by).is_some()
        && s.owner != s.friend
        && hex_key(&s.addr).is_some()
        && hex_key(&s.offer).is_some()
        && serde_json::to_vec(s).is_ok_and(|b| b.len() <= MAX_STMT_BYTES)
        && verify(&s.by, &choice_bytes(s), &s.sig)
}

fn own_well_formed(s: &OwnStmt) -> bool {
    s.v == 1
        && key_of(&s.by).is_some()
        && s.body.well_formed()
        && serde_json::to_vec(s).is_ok_and(|b| b.len() <= MAX_OWN_STMT_BYTES)
        && verify(&s.by, &own_bytes(s), &s.sig)
}

// -- Who counts --

/// Whether `master`'s roster as we hold it counts `device` under `Roster::authority()`:
/// clock-free, no pending join, so a device that only waited seven days, a removed one
/// or the bare master key never speaks for an identity here.
pub(crate) fn counted_for(store: &MessageStore, master: &str, device: &str) -> bool {
    super::roster_book::load(store, master).is_some_and(|r| r.authority().counts(device))
}

pub(crate) fn accepted_friend(store: &MessageStore, master: &str) -> bool {
    !super::blocklist::is_blocked(master) && friend_row_accepted(store, master)
}

/// An accepted friend row, blocked or not: a blocked friend still gets our withdraw.
fn friend_row_accepted(store: &MessageStore, master: &str) -> bool {
    store.get_friend_status(master).ok().flatten().as_deref() == Some("accepted")
}

/// How the statement reached us: from the identity it speaks for, or from our own device.
fn from_own_device(sender: &str, local_master: &str) -> bool {
    super::resolver::is_own_unrevoked_device(sender, local_master) && !super::resolver::is_bare_master(sender)
}

fn transport_ok(store: &MessageStore, local_master: &str, sender: &str, speaker: &str, by: &str) -> bool {
    let from_speaker = sender == by;
    let forwarded = sender != by && from_own_device(sender, local_master);
    (from_speaker || forwarded) && counted_for(store, speaker, by)
}

/// Last writer wins among COUNTED signers (F8): a held statement whose signer no longer
/// counts gives way to any valid one; else the strictly newer `at` wins.
fn replaces(store: &MessageStore, speaker: &str, held_by: &str, held_at: i64, new_at: i64) -> bool {
    !counted_for(store, speaker, held_by) || new_at > held_at
}

/// [`replaces`] for offers, except that a withdraw gives way only to a newer offer,
/// whoever signed it: its signer's later removal never revives an older offer (an owner
/// device away for the withdraw re-sends its own). The owner re-signs it (`offers_due`).
fn offer_replaces(store: &MessageStore, speaker: &str, held: &NodeOfferStmt, new_at: i64) -> bool {
    if held.node.is_none() {
        return new_at > held.at;
    }
    replaces(store, speaker, &held.by, held.at, new_at)
}

/// Our identity's answer to the offer `row` holds now: the choice names that very offer
/// and it is live. An answer to an earlier offer of the same address answers nothing.
pub(crate) fn current_choice(row: &NodeOfferRow) -> Option<NodeChoiceStmt> {
    let offer = row.offer()?;
    let addr = offer.node.as_ref()?.digest()?;
    row.choice().filter(|c| c.offer == offer_hash(&offer) && c.addr == addr)
}

// -- Gates --

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ingested {
    /// Stored. `answer_due`: we hold no choice for the new address yet.
    Stored { answer_due: bool },
    /// We already hold this or a newer one. `reanswer`: our current choice for it (F1).
    Held { reanswer: Option<NodeChoiceStmt> },
    /// A choice for a node this identity never offered: alert, nothing stored (F10).
    Foreign,
    Refused(&'static str),
}

/// Gate 1 (design V2 B9): an offer, from the owner's device or forwarded by our own.
/// Also takes our OWN offers our siblings forward, so each of our devices knows what we
/// offered whom. Used by the app and the push fetch alike.
pub(crate) fn ingest_offer(store: &MessageStore, local_master: &str, sender: &str, s: &NodeOfferStmt, carried_at_ms: i64) -> Ingested {
    if !offer_well_formed(s) {
        return Ingested::Refused("malformed or unsigned");
    }
    if s.at > super::frame_auth::stamp_ceiling(carried_at_ms) {
        return Ingested::Refused("stamped past its frame");
    }
    if s.owner == local_master {
        return ingest_own_offer(store, local_master, sender, s);
    }
    if s.friend != local_master {
        return Ingested::Refused("addressed to someone else");
    }
    if !accepted_friend(store, &s.owner) {
        return Ingested::Refused("not an accepted, unblocked friend");
    }
    if super::social::older_than_removal(store, &s.owner, s.at) {
        return Ingested::Refused("from an earlier friendship");
    }
    if !transport_ok(store, local_master, sender, &s.owner, &s.by) {
        return Ingested::Refused("signer not counted for the owner");
    }
    let held = store.node_in_get(&s.owner);
    if let Some(h) = &held
        && let Some(held_stmt) = h.offer()
    {
        let same = held_stmt == *s;
        if same || !offer_replaces(store, &s.owner, &held_stmt, s.at) {
            let reanswer = same.then(|| current_choice(h)).flatten();
            return Ingested::Held { reanswer };
        }
    }
    let json = serde_json::to_string(s).unwrap_or_default();
    let addr = s.node.as_ref().and_then(|n| n.digest()).unwrap_or_default();
    if store.node_in_put_offer(&s.owner, &json, s.at, &s.by, &addr).is_err() {
        return Ingested::Refused("store");
    }
    // A withdraw ends consent: the same address offered again is asked again (N9).
    if addr.is_empty() && store.node_in_put_choice(&s.owner, "", s.at, &s.by).is_err() {
        return Ingested::Refused("store");
    }
    // A choice a sibling made before this offer reached us may already name it.
    let hash = offer_hash(s);
    let answer_due = !addr.is_empty() && held.and_then(|h| h.choice()).is_none_or(|c| c.offer != hash);
    // A fill that met another key at the old address may try the new one (S6).
    super::blob_fill::note_node_changed(&s.owner);
    Ingested::Stored { answer_due }
}

/// Gate 1b: an offer we made, forwarded by one of our own devices.
fn ingest_own_offer(store: &MessageStore, local_master: &str, sender: &str, s: &NodeOfferStmt) -> Ingested {
    if !from_own_device(sender, local_master) || !counted_for(store, local_master, &s.by) {
        return Ingested::Refused("our offer, not from our counted devices");
    }
    // Rows of a friendship that ended are forgotten (WITHDRAW_KEEP_MS), so this, not a
    // held withdraw, keeps a late copy of an older offer from coming back.
    if !friend_row_accepted(store, &s.friend) || super::social::older_than_removal(store, &s.friend, s.at) {
        return Ingested::Refused("our offer to someone who is not a current friend");
    }
    let held = store.node_out_get(&s.friend);
    if let Some(h) = &held
        && let Some(held_stmt) = h.offer()
        && (held_stmt == *s || !offer_replaces(store, local_master, &held_stmt, s.at))
    {
        return Ingested::Held { reanswer: None };
    }
    let addr = s.node.as_ref().and_then(|n| n.digest()).unwrap_or_default();
    let json = serde_json::to_string(s).unwrap_or_default();
    match store.node_out_put_offer(&s.friend, &json, s.at, &s.by, &addr) {
        Ok(()) => Ingested::Stored { answer_due: false },
        Err(_) => Ingested::Refused("store"),
    }
}

/// Gates 2 and 3: a choice. Owner side (we offered, the friend answers; app and push
/// fetch) or friend side (our own device answered, forwarded to us).
pub(crate) fn ingest_choice(store: &MessageStore, local_master: &str, sender: &str, s: &NodeChoiceStmt, carried_at_ms: i64) -> Ingested {
    if !choice_well_formed(s) {
        return Ingested::Refused("malformed or unsigned");
    }
    if s.at > super::frame_auth::stamp_ceiling(carried_at_ms) {
        return Ingested::Refused("stamped past its frame");
    }
    if s.owner == local_master {
        return ingest_choice_as_owner(store, local_master, sender, s);
    }
    if s.friend != local_master {
        return Ingested::Refused("neither ours nor about our node");
    }
    // Our own device answered an offer made to us.
    if !from_own_device(sender, local_master) || !counted_for(store, local_master, &s.by) {
        return Ingested::Refused("our choice, not from our counted devices");
    }
    if !accepted_friend(store, &s.owner) || super::social::older_than_removal(store, &s.owner, s.at) {
        return Ingested::Refused("not a current friend");
    }
    // Only an answer to the offer we hold now (or, before any offer reached us, to
    // whichever one it names): a sibling's answer to a withdrawn offer answers nothing.
    let row = store.node_in_get(&s.owner);
    let held_offer = row.as_ref().and_then(|r| r.offer());
    if let Some(o) = &held_offer
        && (s.offer != offer_hash(o) || o.node.as_ref().and_then(|n| n.digest()).as_deref() != Some(s.addr.as_str()))
    {
        return Ingested::Refused("an answer to another offer than the one held");
    }
    if let Some(held) = row.as_ref().and_then(|r| r.choice())
        && (held_offer.is_none() || held.offer == s.offer)
        && (held == *s || !replaces(store, local_master, &held.by, held.at, s.at))
    {
        return Ingested::Held { reanswer: None };
    }
    match store.node_in_put_choice(&s.owner, &serde_json::to_string(s).unwrap_or_default(), s.at, &s.by) {
        Ok(()) => Ingested::Stored { answer_due: false },
        Err(_) => Ingested::Refused("store"),
    }
}

fn ingest_choice_as_owner(store: &MessageStore, local_master: &str, sender: &str, s: &NodeChoiceStmt) -> Ingested {
    if !accepted_friend(store, &s.friend) {
        return Ingested::Refused("not an accepted, unblocked friend");
    }
    if super::social::older_than_removal(store, &s.friend, s.at) {
        return Ingested::Refused("from an earlier friendship");
    }
    if !transport_ok(store, local_master, sender, &s.friend, &s.by) {
        return Ingested::Refused("signer not counted for the friend");
    }
    let row = store.node_out_get(&s.friend);
    let current = row.as_ref().map(|r| r.addr.clone()).unwrap_or_default();
    if current.is_empty() || current != s.addr {
        if store.node_out_history_has(&s.friend, &s.addr) || own_node_history_has(store, &s.addr) {
            return Ingested::Refused("an answer to an earlier offer");
        }
        return Ingested::Foreign;
    }
    // The address is current, but the answer must name the offer statement we hold: one
    // to the same address offered before a withdraw answers nothing now.
    let held_offer = row.as_ref().and_then(|r| r.offer());
    if held_offer.as_ref().is_none_or(|o| offer_hash(o) != s.offer) {
        return Ingested::Refused("an answer to an earlier offer");
    }
    if let Some(r) = &row
        && let Some(held) = r.choice()
        && held.offer == s.offer
        && (held == *s || !replaces(store, &s.friend, &held.by, held.at, s.at))
    {
        return Ingested::Held { reanswer: None };
    }
    match store.node_out_put_choice(&s.friend, &serde_json::to_string(s).unwrap_or_default()) {
        Ok(()) => Ingested::Stored { answer_due: false },
        Err(_) => Ingested::Refused("store"),
    }
}

fn own_node_history_has(store: &MessageStore, addr: &str) -> bool {
    store.node_own_list(KIND_NODE).iter().filter_map(|(_, _, json)| serde_json::from_str::<OwnStmt>(json).ok()).any(|s| {
        matches!(&s.body, OwnBody::Node { endpoint, key, removed: false }
            if hex_key(key).is_some_and(|k| addr_digest(&k, endpoint) == addr))
    })
}

/// Gate 4, one own setting: from our own device, signed by a device we count.
pub(crate) fn ingest_own(store: &MessageStore, local_master: &str, sender: &str, s: &OwnStmt, carried_at_ms: i64) -> Ingested {
    if !from_own_device(sender, local_master) {
        return Ingested::Refused("not from our own device");
    }
    if s.master != local_master || !own_well_formed(s) {
        return Ingested::Refused("malformed or unsigned");
    }
    if s.at > super::frame_auth::stamp_ceiling(carried_at_ms) {
        return Ingested::Refused("stamped past its frame");
    }
    if !counted_for(store, local_master, &s.by) {
        return Ingested::Refused("signer not counted");
    }
    let kind = s.body.kind();
    let json = serde_json::to_string(s).unwrap_or_default();
    if store.node_own_list(kind).iter().any(|(_, _, j)| *j == json) {
        return Ingested::Held { reanswer: None };
    }
    match store.node_own_add(kind, &s.by, s.at, &json) {
        Ok(true) => {
            super::storage_nodes::nodes_moved();
            super::blob_place::note_node_changed();
        }
        // Its signer's newer setting of this kind is held: an old replay takes nothing.
        Ok(false) => return Ingested::Held { reanswer: None },
        Err(_) => return Ingested::Refused("store"),
    }
    trim_own(store, local_master, kind);
    if !store.node_own_list(kind).iter().any(|(_, _, j)| *j == json) {
        return Ingested::Held { reanswer: None };
    }
    if let OwnBody::Node { endpoint, key, removed: false } = &s.body {
        let _ = store.node_seen_note(endpoint, key, &s.by, s.at, super::types::now_ms());
    }
    if matches!(s.body, OwnBody::Node { .. }) {
        super::blob_fill::note_node_changed(local_master);
    }
    Ingested::Stored { answer_due: false }
}

/// Past [`OWN_KEPT_PER_KIND`] signers, settings of signers we no longer count go first,
/// then the oldest: a sibling removed after a flood of settings cannot have pushed out
/// the setting a counted device made.
fn trim_own(store: &MessageStore, local_master: &str, kind: &str) {
    let rows = store.node_own_list(kind);
    let Some(over) = rows.len().checked_sub(OWN_KEPT_PER_KIND).filter(|n| *n > 0) else { return };
    let mut order: Vec<(bool, i64, String)> =
        rows.into_iter().map(|(by, at, _)| (counted_for(store, local_master, &by), at, by)).collect();
    order.sort();
    for (_, _, by) in order.into_iter().take(over) {
        let _ = store.node_own_drop(kind, &by);
    }
}

/// The value of one own setting: the newest statement whose signer we still count, so
/// a removed device's settings fall back to the newest one a counted device made (F4).
pub(crate) fn own_effective(store: &MessageStore, local_master: &str, kind: &str) -> Option<OwnStmt> {
    let mut all: Vec<OwnStmt> = store
        .node_own_list(kind)
        .iter()
        .filter_map(|(_, _, j)| serde_json::from_str::<OwnStmt>(j).ok())
        .filter(|s| s.master == local_master && s.body.kind() == kind)
        .collect();
    all.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.sig.cmp(&a.sig)));
    all.into_iter().find(|s| counted_for(store, local_master, &s.by))
}

/// Our node as the identity currently has it.
pub(crate) fn own_node(store: &MessageStore, local_master: &str) -> Option<NodeAddr> {
    match own_effective(store, local_master, KIND_NODE)?.body {
        OwnBody::Node { endpoint, key, removed: false } => Some(NodeAddr { key, endpoint }),
        _ => None,
    }
}

/// `ask` (default), `always` or `never`.
pub(crate) fn offer_default(store: &MessageStore, local_master: &str) -> String {
    match own_effective(store, local_master, KIND_DEFAULT).map(|s| s.body) {
        Some(OwnBody::Default { value }) => value,
        _ => "ask".into(),
    }
}

/// Our grants: the mode and the lists of both choices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GrantLists {
    pub mode: String,
    pub picks: Vec<String>,
    pub left_out: Vec<String>,
}

impl GrantLists {
    /// A statement that predates `left_out` held one list, the one its mode used.
    pub(crate) fn of(mode: String, picks: Vec<String>, left_out: Option<Vec<String>>) -> GrantLists {
        match left_out {
            Some(left_out) => GrantLists { mode, picks, left_out },
            None if mode == "all" => GrantLists { mode, picks: Vec::new(), left_out: picks },
            None if mode == "picked" => GrantLists { mode, picks, left_out: Vec::new() },
            None => GrantLists { mode, ..Default::default() },
        }
    }
}

/// A grants setting as the person made it: both lists, sorted, each mode's kept.
pub(crate) fn grants_body(mode: String, mut picks: Vec<String>, mut left_out: Vec<String>) -> OwnBody {
    for l in [&mut picks, &mut left_out] {
        l.sort();
        l.dedup();
    }
    OwnBody::Grants { mode, picks, left_out: Some(left_out) }
}

/// Our grants; `none` with empty lists until set.
pub(crate) fn grants(store: &MessageStore, local_master: &str) -> GrantLists {
    match own_effective(store, local_master, KIND_GRANTS).map(|s| s.body) {
        Some(OwnBody::Grants { mode, picks, left_out }) => GrantLists::of(mode, picks, left_out),
        _ => GrantLists { mode: "none".into(), ..Default::default() },
    }
}

/// The friends our node is offered to now: accepted, unblocked, granted (under `all`,
/// everyone but the left out; under `picked`, only the picked).
pub(crate) fn grantees(store: &MessageStore, local_master: &str) -> BTreeSet<String> {
    let GrantLists { mode, picks, left_out } = grants(store, local_master);
    let picks: BTreeSet<String> = picks.into_iter().collect();
    let left_out: BTreeSet<String> = left_out.into_iter().collect();
    store
        .load_friends(Some("accepted"))
        .unwrap_or_default()
        .into_iter()
        .map(|row| row.0)
        .filter(|f| f != local_master && !super::blocklist::is_blocked(f))
        .filter(|f| match mode.as_str() {
            "all" => !left_out.contains(f),
            "picked" => picks.contains(f),
            _ => false,
        })
        .collect()
}

/// The node a friend's file may be fetched from: only the offer of the FILE's author,
/// whose signer still counts, whose exact address our identity accepted, with no decline
/// made on this device, from an accepted, unblocked friend (B5, N5). The fetch ladder
/// (track S6) asks this before any node fetch.
#[allow(dead_code)]
pub(crate) fn usable(store: &MessageStore, local_master: &str, file_author: &str, hinted_node_id: &str) -> Option<NodeAddr> {
    if !accepted_friend(store, file_author) {
        return None;
    }
    let row = store.node_in_get(file_author)?;
    if row.local_decline_at > 0 {
        return None;
    }
    let offer = row.offer()?;
    let node = offer.node.clone()?;
    if node.node_id().as_deref() != Some(hinted_node_id) || !counted_for(store, file_author, &offer.by) {
        return None;
    }
    let choice = current_choice(&row)?;
    (choice.accept && counted_for(store, local_master, &choice.by)).then_some(node)
}

/// The devices of `identity` a statement naming a node endpoint may reach: those our
/// held roster's `authority()` counts now, so a device that only waited seven days, or
/// one a removal we hold took out, never learns the address.
pub(crate) fn endpoint_audience(store: &MessageStore, identity: &str, devices: impl IntoIterator<Item = String>) -> Vec<String> {
    let Some(authority) = super::roster_book::load(store, identity).map(|r| r.authority()) else { return Vec::new() };
    devices.into_iter().filter(|d| authority.counts(d)).collect()
}

/// Drop the rows of offers to identities that are no longer accepted friends, once our
/// withdraw to them is older than [`WITHDRAW_KEEP_MS`] (B4 re-sends a withdraw that
/// long). Gate 1b refuses our own offers to a non-friend, so nothing needs the row after.
pub(crate) fn forget_withdrawn(store: &MessageStore, now_ms: i64) {
    for row in store.node_out_list() {
        if friend_row_accepted(store, &row.friend) {
            continue;
        }
        let Some(offer) = row.offer() else { continue };
        if offer.node.is_none() && now_ms.saturating_sub(offer.at) > WITHDRAW_KEEP_MS {
            let _ = store.node_out_delete(&row.friend);
        }
    }
}

/// Offers we hold and have not answered, from accepted friends whose signer still
/// counts (an uncounted signer's offer is never used, so nobody is asked about it):
/// the dialog's queue and what a default of always or never answers.
pub(crate) fn unanswered(store: &MessageStore) -> Vec<NodeOfferStmt> {
    store
        .node_in_list()
        .into_iter()
        .filter_map(|row| {
            let offer = row.offer().filter(|o| o.node.is_some())?;
            let open = current_choice(&row).is_none()
                && accepted_friend(store, &offer.owner)
                && counted_for(store, &offer.owner, &offer.by);
            open.then_some(offer)
        })
        .collect()
}

// -- Health (RAM only) --

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeHealthNote {
    /// Hex [`addr_digest`] of the address the sender tried: a node moved to another
    /// address starts with no verdict.
    #[serde(default)]
    pub addr: String,
    /// `owner` (the node holds our files) or `friend` (I reach it).
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub ok: bool,
    /// How long ago the sender found it: one kept for a device that was away is told late,
    /// and an age needs no agreement between clocks.
    #[serde(default)]
    pub age_ms: u64,
}

/// What friends last told us, by (friend, side). One answer per link, not per device:
/// when two devices of a friend disagree, what was found last stands.
type HealthBook = std::sync::Mutex<HashMap<(String, String), HeardHealth>>;

#[derive(Default)]
struct HeardHealth {
    addr: String,
    ok: bool,
    /// When it was found, by our clock.
    found_ms: i64,
    /// Notices are paid for up to here; it runs ahead of now by the burst at most.
    paid_until_ms: i64,
    /// When the notice put off is due; it will read the answer held then.
    owed_at: Option<i64>,
}

impl HeardHealth {
    /// Milliseconds until the screen hears of the change just taken, or `None` when a
    /// notice already on its way covers it. Never over [`HEALTH_NOTICE_MS`].
    fn notice(&mut self, now_ms: i64) -> Option<u64> {
        // A due time already past means its timer died with a stopped node; one further
        // off than any wait, that the clock was set back.
        if self.owed_at.is_some_and(|due| (1..=HEALTH_NOTICE_MS).contains(&due.saturating_sub(now_ms))) {
            return None;
        }
        let burst = HEALTH_NOTICE_BURST * HEALTH_NOTICE_MS;
        self.paid_until_ms = self.paid_until_ms.clamp(now_ms, now_ms.saturating_add(burst)).saturating_add(HEALTH_NOTICE_MS);
        let wait = self.paid_until_ms.saturating_sub(now_ms).saturating_sub(burst).max(0);
        self.owed_at = (wait > 0).then(|| now_ms.saturating_add(wait));
        Some(wait as u64)
    }
}

/// A link whose answer moved; its views re-read it in `wait_ms`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HealthNews {
    pub friend: String,
    pub wait_ms: u64,
}

fn health_book() -> &'static HealthBook {
    static BOOK: std::sync::OnceLock<HealthBook> = std::sync::OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Gate 5: a health note, from a counted device of a friend we share an offer with
/// (either way) naming that very address. A newer answer that differs from the one held
/// always lands: its sender counts it as heard and stays silent for hours, so only the
/// notices are paced, never the answers. A repeat, or an older find, moves nothing.
pub(crate) fn take_health(store: &MessageStore, local_master: &str, sender: &str, note: &NodeHealthNote, now_ms: i64) -> Option<HealthNews> {
    let master = super::resolver::resolve(sender);
    if master == local_master || !accepted_friend(store, &master) || !counted_for(store, &master, sender) {
        return None;
    }
    if !matches!(note.side.as_str(), "owner" | "friend") {
        return None;
    }
    let names = |o: Option<NodeOfferStmt>| o.and_then(|o| o.node).and_then(|n| n.digest()).as_deref() == Some(note.addr.as_str());
    let shared = (note.side == "owner" && names(store.node_in_get(&master).and_then(|r| r.offer())))
        || (note.side == "friend" && names(store.node_out_get(&master).and_then(|r| r.offer())));
    if !shared {
        return None;
    }
    let key = (master.clone(), note.side.clone());
    let mut book = health_book().lock().ok()?;
    if book.len() >= HEALTH_LINKS && !book.contains_key(&key) {
        book.retain(|(friend, _), _| accepted_friend(store, friend));
    }
    let held = book.entry(key).or_default();
    // The sender's word, but it only points back from now: it can pin no answer ahead of a
    // later find.
    let found_ms = now_ms.saturating_sub(i64::try_from(note.age_ms).unwrap_or(i64::MAX));
    let same_addr = held.addr == note.addr;
    // A held find past now means the clock was set back: it outranks nothing.
    if same_addr && held.found_ms > found_ms && held.found_ms <= now_ms {
        return None;
    }
    held.found_ms = found_ms;
    if same_addr && held.ok == note.ok {
        return None;
    }
    held.addr.clone_from(&note.addr);
    held.ok = note.ok;
    held.notice(now_ms).map(|wait_ms| HealthNews { friend: master, wait_ms })
}

/// The notice [`take_health`] put off leaves now: a later change asks for its own.
pub(crate) fn health_notice_left(friend: &str, side: &str) {
    if let Ok(mut book) = health_book().lock()
        && let Some(held) = book.get_mut(&(friend.to_string(), side.to_string()))
    {
        held.owed_at = None;
    }
}

/// The links whose put-off notice went with a stopped node of this process: the next one
/// announces them at its start.
pub(crate) fn take_owed_notices() -> Vec<String> {
    let Ok(mut book) = health_book().lock() else { return Vec::new() };
    book.iter_mut().filter_map(|((friend, _), held)| held.owed_at.take().map(|_| friend.clone())).collect()
}

/// What `peer` last told us about the link over `node`, the one offered now; an answer
/// about an earlier node or address says nothing of this one.
pub(crate) fn link_health(peer: &str, side: &str, node: Option<&NodeAddr>) -> Option<bool> {
    let addr = node?.digest()?;
    health_book().lock().ok()?.get(&(peer.to_string(), side.to_string())).filter(|h| h.addr == addr).map(|h| h.ok)
}

/// [`link_health`], but a "no" found before `worked_ms` says nothing any more: the node has
/// worked for this device since. Never a "yes" of its own, which stays the other side's word.
pub(crate) fn link_health_since(peer: &str, side: &str, node: Option<&NodeAddr>, worked_ms: i64) -> Option<bool> {
    let found_ms = health_book().lock().ok()?.get(&(peer.to_string(), side.to_string())).map(|h| h.found_ms)?;
    link_health(peer, side, node).filter(|ok| *ok || found_ms >= worked_ms)
}

#[cfg(test)]
pub(crate) fn heard_health(peer: &str, side: &str) -> Option<bool> {
    health_book().lock().ok()?.get(&(peer.to_string(), side.to_string())).map(|h| h.ok)
}

#[cfg(test)]
pub(crate) fn owe_notice_for_test(friend: &str) {
    let held = HeardHealth { owed_at: Some(1), ..Default::default() };
    health_book().lock().unwrap_or_else(|p| p.into_inner()).insert((friend.to_string(), "friend".into()), held);
}

#[cfg(test)]
pub(crate) fn forget_heard_for_test() {
    health_book().lock().unwrap_or_else(|p| p.into_inner()).clear();
}

// -- The sibling book --

/// Own settings and held statements for our own devices; paged, each frame judged alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeBook {
    #[serde(default)]
    pub own: Vec<OwnStmt>,
    #[serde(default)]
    pub offers: Vec<NodeOfferStmt>,
    #[serde(default)]
    pub choices: Vec<NodeChoiceStmt>,
}

/// Everything our siblings should hold, in frames of at most [`MAX_BOOK_BYTES`].
pub(crate) fn book_pages(store: &MessageStore) -> Vec<NodeBook> {
    let mut items: Vec<(u8, String)> = Vec::new();
    for kind in [KIND_NODE, KIND_GRANTS, KIND_DEFAULT] {
        items.extend(store.node_own_list(kind).into_iter().map(|(_, _, j)| (0, j)));
    }
    for row in store.node_in_list() {
        items.extend(row.offer_json().map(|j| (1, j)));
        items.extend(row.choice_json().map(|j| (2, j)));
    }
    for row in store.node_out_list() {
        items.extend(row.offer_json().map(|j| (1, j)));
        items.extend(row.choice_json().map(|j| (2, j)));
    }
    let mut pages = Vec::new();
    let mut page = NodeBook::default();
    let mut size = 64usize;
    for (kind, json) in items {
        if size + json.len() + 8 > MAX_BOOK_BYTES && size > 64 {
            pages.push(std::mem::take(&mut page));
            size = 64;
        }
        size += json.len() + 8;
        match kind {
            0 => page.own.extend(serde_json::from_str(&json).ok()),
            1 => page.offers.extend(serde_json::from_str(&json).ok()),
            _ => page.choices.extend(serde_json::from_str(&json).ok()),
        }
    }
    if size > 64 {
        pages.push(page);
    }
    pages
}

/// Gate 4: one NodeBook frame from our own device; every statement through its own gate.
/// Returns whether anything landed.
pub(crate) fn ingest_book(store: &MessageStore, local_master: &str, sender: &str, book: &NodeBook, carried_at_ms: i64) -> bool {
    if !from_own_device(sender, local_master) {
        return false;
    }
    if serde_json::to_vec(book).map_or(true, |b| b.len() > MAX_BOOK_BYTES) {
        return false;
    }
    let mut landed = false;
    for s in &book.own {
        landed |= matches!(ingest_own(store, local_master, sender, s, carried_at_ms), Ingested::Stored { .. });
    }
    for s in &book.offers {
        landed |= matches!(ingest_offer(store, local_master, sender, s, carried_at_ms), Ingested::Stored { .. });
    }
    for s in &book.choices {
        landed |= matches!(ingest_choice(store, local_master, sender, s, carried_at_ms), Ingested::Stored { .. });
    }
    landed
}

// -- Stamps and throttles --

/// The stamp of a statement about `other` (F5): past the held friendship removal and
/// past what we hold, never the raw wall clock.
pub(crate) fn next_stamp(other: &str, held_at: i64, db_path: &str, db_passphrase: &str) -> i64 {
    let now = super::frame_auth::change_stamp_ms();
    super::social::readd_stamp(other, db_path, db_passphrase)
        .max(held_at.saturating_add(1).min(super::frame_auth::stamp_ceiling(now)))
}

/// Whether `key` (an action toward one device) may run again; once per day.
pub(crate) fn throttle_daily(key: &str, now_ms: i64) -> bool {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<HashMap<String, i64>>> = std::sync::OnceLock::new();
    let Ok(mut seen) = SEEN.get_or_init(Default::default).lock() else { return false };
    if seen.get(key).is_some_and(|t| now_ms.saturating_sub(*t) < DAY_MS) {
        return false;
    }
    if seen.len() > 8192 {
        seen.retain(|_, t| now_ms.saturating_sub(*t) < DAY_MS);
    }
    seen.insert(key.to_string(), now_ms);
    true
}

/// What the owner should send now so every granted friend holds our current node and
/// nobody else holds a live offer: (friend, node or None for a withdraw). Also re-signs
/// offers whose signer we no longer count (B4), and withdraws while B4 still re-sends
/// them: a friend holds an uncounted signer's withdraw against older offers only.
pub(crate) fn offers_due(store: &MessageStore, local_master: &str) -> Vec<(String, Option<NodeAddr>, i64)> {
    let now = super::types::now_ms();
    let node = own_node(store, local_master).filter(|n| {
        super::node_addr::endpoint_canonical(&n.endpoint, true).as_deref() == Ok(n.endpoint.as_str())
    });
    let want = grantees(store, local_master);
    let mut due = Vec::new();
    let mut seen = BTreeSet::new();
    for row in store.node_out_list() {
        seen.insert(row.friend.clone());
        let Some(held) = row.offer() else { continue };
        let target = if want.contains(&row.friend) { node.clone() } else { None };
        let live = held.node.is_some() || now.saturating_sub(held.at) <= WITHDRAW_KEEP_MS;
        let stale_signer = live && !counted_for(store, local_master, &held.by);
        if held.node != target || stale_signer {
            due.push((row.friend.clone(), target, held.at));
        }
    }
    if let Some(n) = node {
        for f in want.into_iter().filter(|f| !seen.contains(f)) {
            due.push((f, Some(n.clone()), 0));
        }
    }
    due
}

/// Record an offer we signed (out row + history).
pub(crate) fn record_sent_offer(store: &MessageStore, s: &NodeOfferStmt) {
    let addr = s.node.as_ref().and_then(|n| n.digest()).unwrap_or_default();
    let _ = store.node_out_put_offer(&s.friend, &serde_json::to_string(s).unwrap_or_default(), s.at, &s.by, &addr);
    if !addr.is_empty() {
        let _ = store.node_out_history_add(&s.friend, &addr, s.at);
    }
}

/// Record a choice we signed about `owner`'s offer; a decline made here also blocks
/// any sibling's accept on this device until the person accepts here (F8).
pub(crate) fn record_own_choice(store: &MessageStore, s: &NodeChoiceStmt) {
    let _ = store.node_in_put_choice(&s.owner, &serde_json::to_string(s).unwrap_or_default(), s.at, &s.by);
    let _ = store.node_in_set_local_decline(&s.owner, if s.accept { 0 } else { s.at.max(1) });
}

fn foreign_key(friend: &str) -> String {
    format!("node_foreign_offer:{friend}")
}

/// F10: `friend` answered an offer of a node our identity never offered it. That is the
/// friend's word only, so it is recorded at most once per friend a day (app and push
/// fetch alike); returns whether this one is news to show. S8 turns it into the visible
/// alert, whose copy says the friend reported it, never that a device of ours did it.
pub(crate) fn record_foreign_node_offer(store: &MessageStore, friend: &str, now_ms: i64) -> bool {
    let key = foreign_key(friend);
    let last = store.load_setting(&key).ok().flatten().and_then(|v| v.parse::<i64>().ok());
    if last.is_some_and(|t| now_ms.saturating_sub(t) < DAY_MS && t <= now_ms) {
        return false;
    }
    store.save_setting(&key, &now_ms.to_string()).is_ok()
}

fn foreign_seen_key(friend: &str) -> String {
    format!("node_foreign_offer_seen:{friend}")
}

fn setting_ms(store: &MessageStore, key: &str) -> Option<i64> {
    store.load_setting(key).ok().flatten().and_then(|v| v.parse::<i64>().ok())
}

/// The F10 alert about `friend` is up: recorded, and not dismissed on this device since.
pub(crate) fn foreign_offer_alert(store: &MessageStore, friend: &str) -> bool {
    let Some(at) = setting_ms(store, &foreign_key(friend)) else { return false };
    setting_ms(store, &foreign_seen_key(friend)).is_none_or(|seen| at > seen)
}

/// The person dismissed the alert about `friend`: a later report raises it again.
pub(crate) fn dismiss_foreign_offer_alert(store: &MessageStore, friend: &str) {
    if let Some(at) = setting_ms(store, &foreign_key(friend)) {
        let _ = store.save_setting(&foreign_seen_key(friend), &at.to_string());
    }
}

const DIRTY_KEY: &str = "node_offer_dirty";
/// Owners a dirty note holds at most; more only waits for the next reconcile tick.
const DIRTY_MAX: usize = 256;

/// The push fetch kept an offer the app must act on (an answer under our default, or
/// our current answer again for the owner): noted for the app's next start.
pub(crate) fn note_offer_dirty(store: &MessageStore, owner: &str) {
    let mut owners = dirty_owners(store);
    if owners.iter().any(|o| o == owner) || owners.len() >= DIRTY_MAX || key_of(owner).is_none() {
        return;
    }
    owners.push(owner.to_string());
    let _ = store.save_setting(DIRTY_KEY, &owners.join(","));
}

pub(crate) fn dirty_owners(store: &MessageStore) -> Vec<String> {
    let held = store.load_setting(DIRTY_KEY).ok().flatten().unwrap_or_default();
    held.split(',').filter(|o| !o.is_empty()).map(str::to_string).collect()
}

/// The owners the push fetch noted, forgotten as they are read.
pub(crate) fn take_offer_dirty(store: &MessageStore) -> Vec<String> {
    let owners = dirty_owners(store);
    if !owners.is_empty() {
        let _ = store.save_setting(DIRTY_KEY, "");
    }
    owners
}

#[cfg(test)]
#[path = "node_offer_tests.rs"]
pub(crate) mod tests;
