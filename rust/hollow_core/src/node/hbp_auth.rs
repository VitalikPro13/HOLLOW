//! HBP write authority, shared by the app and hollow-blobd (S3 DESIGN_V2 A4-A11):
//! canonical bytes for passes, requests and status, SCOPE, lineage, and the
//! roster authority a personal node judges every write by. Pure: no tokio, no
//! store, no hollow_log!, so blobd can `#[path]`-include it.
//!
//! A pass or request signature proves WHO wrote; whether that device MAY write is
//! the held roster's `authority()`, asked at every request.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crypto::safety_number::pubkey_from_peer_id;
use crate::identity::native_identity::NativeKeypair;
use crate::identity::roster::{Authority, Roster, consent_payload, phrase_admit_payload, recovery_payload, vouch_payload};

pub(crate) const CLOCK_WINDOW_S: i64 = 300;
/// A pass lives 30 days; past 31 (a day of skew) it is refused.
pub(crate) const MAX_PASS_LIFE_S: i64 = 31 * 86_400;
pub(crate) const MAX_PASS_WIRE: usize = 1024;
pub(crate) const CLASS_OWNER: &str = "owner";
pub(crate) const NONCE_LEN: usize = 16;
/// Recovery statements naming one device judged per push (the roster's ties + 1).
const MAX_RECOVERY_CHECKS: usize = 5;

const PASS_DOMAIN: &[u8] = b"hollow-hbp-pass1";
const REQ_DOMAIN: &[u8] = b"hollow-hbp-req1";
const SCOPE_DOMAIN: &[u8] = b"hollow-hbp-scope1";
const STATUS_DOMAIN: &[u8] = b"hollow-hbp-status1";
const NODE_ID_DOMAIN: &[u8] = b"hollow-node-id1";
const SETUP_DOMAIN: &[u8] = b"hollow-hbp-setup1";
const CLAIM_DOMAIN: &[u8] = b"hollow-hbp-claim1";

/// u32_be(len) || bytes.
fn lp(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

/// SCOPE(master) = "personal:" || hex(SHA-256("hollow-hbp-scope1" || lp(master))).
pub(crate) fn personal_scope(master: &str) -> String {
    let mut m = SCOPE_DOMAIN.to_vec();
    lp(&mut m, master.as_bytes());
    format!("personal:{}", hex::encode(Sha256::digest(&m)))
}

/// node_id = hex(SHA-256("hollow-node-id1" || node_key))[..32].
pub(crate) fn node_id(node_key: &[u8; 32]) -> String {
    let mut h = Sha256::new();
    h.update(NODE_ID_DOMAIN);
    h.update(node_key);
    hex::encode(h.finalize())[..32].to_string()
}

/// What the app shows at claim and `hollow-blobd setup-token` prints: the node id
/// in eight groups of four, e.g. `1a2b-3c4d-...`.
pub(crate) fn node_fingerprint(node_key: &[u8; 32]) -> String {
    let id = node_id(node_key);
    id.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("-")
}

fn lower_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut out = [0u8; N];
    hex::decode_to_slice(s, &mut out).ok()?;
    Some(out)
}

fn scope_shape(s: &str) -> bool {
    let h = s.strip_prefix("personal:").or_else(|| s.strip_prefix("server:"));
    h.is_some_and(|h| lower_hex::<32>(h).is_some())
}

fn verify(key: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|vk| vk.verify_strict(msg, &Signature::from_bytes(sig)).is_ok())
}

// ------------------------------------------------------------------ the setup token

/// The key a setup token stands for: seed = SHA-256("hollow-hbp-setup1" || token). The
/// node keeps only its public half, so neither the wire nor the node's disk carries
/// anything that claims the node.
pub(crate) fn setup_signer(token: &[u8; 32]) -> NativeKeypair {
    let mut h = Sha256::new();
    h.update(SETUP_DOMAIN);
    h.update(token);
    let seed = zeroize::Zeroizing::new(<[u8; 32]>::from(h.finalize()));
    NativeKeypair::from_secret_bytes(&seed)
}

/// claim_bytes = "hollow-hbp-claim1" || lp(node_key) || lp(device) || lp(master): the
/// token holder names this node and the device whose signed request (nonce, body hash
/// over the roster) carries the proof, so a copy is worth nothing to anyone else.
pub(crate) fn claim_bytes(node_key: &[u8; 32], device: &str, master: &str) -> Vec<u8> {
    let mut m = CLAIM_DOMAIN.to_vec();
    lp(&mut m, node_key);
    lp(&mut m, device.as_bytes());
    lp(&mut m, master.as_bytes());
    m
}

/// What a claim carries instead of the token.
pub(crate) fn claim_proof(token: &[u8; 32], node_key: &[u8; 32], device: &str, master: &str) -> [u8; 64] {
    setup_signer(token).sign(&claim_bytes(node_key, device, master))
}

// ------------------------------------------------------------------ passes

/// A parsed pass. Wire: base64url-nopad of the JSON object
/// `{"v":1,"scope","node","iss","sub","class","iat","exp","n","sig"}`, at most 1 KiB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pass {
    pub scope: String,
    pub node: [u8; 32],
    pub iss: String,
    pub sub: String,
    pub class: String,
    pub iat: i64,
    pub exp: i64,
    pub n: [u8; NONCE_LEN],
    pub sig: [u8; 64],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PassWire {
    v: u32,
    scope: String,
    node: String,
    iss: String,
    sub: String,
    class: String,
    iat: i64,
    exp: i64,
    n: String,
    sig: String,
}

/// pass_bytes = "hollow-hbp-pass1" || lp(scope) || lp(node_key) || lp(iss) || lp(sub)
///              || lp(class) || u64_be(iat) || u64_be(exp) || lp(n).
pub(crate) fn pass_bytes(p: &Pass) -> Vec<u8> {
    let mut m = PASS_DOMAIN.to_vec();
    lp(&mut m, p.scope.as_bytes());
    lp(&mut m, &p.node);
    lp(&mut m, p.iss.as_bytes());
    lp(&mut m, p.sub.as_bytes());
    lp(&mut m, p.class.as_bytes());
    m.extend_from_slice(&(p.iat as u64).to_be_bytes());
    m.extend_from_slice(&(p.exp as u64).to_be_bytes());
    lp(&mut m, &p.n);
    m
}

pub(crate) fn pass_hash(p: &Pass) -> [u8; 32] {
    Sha256::digest(pass_bytes(p)).into()
}

fn class_known(c: &str) -> bool {
    matches!(c, CLASS_OWNER | "member" | "admin" | "handoff")
}

/// Strict v1 parse; canonical bytes are rebuilt from the parsed fields, never taken from the wire.
pub(crate) fn parse_pass(wire: &str) -> Result<Pass, Refusal> {
    if wire.len() > MAX_PASS_WIRE {
        return Err(Refusal::Malformed);
    }
    let raw = URL_SAFE_NO_PAD.decode(wire).map_err(|_| Refusal::Malformed)?;
    let w: PassWire = serde_json::from_slice(&raw).map_err(|_| Refusal::Malformed)?;
    if w.v != 1
        || !scope_shape(&w.scope)
        || pubkey_from_peer_id(&w.iss).is_none()
        || pubkey_from_peer_id(&w.sub).is_none()
        || !class_known(&w.class)
    {
        return Err(Refusal::Malformed);
    }
    Ok(Pass {
        node: lower_hex::<32>(&w.node).ok_or(Refusal::Malformed)?,
        n: lower_hex::<NONCE_LEN>(&w.n).ok_or(Refusal::Malformed)?,
        sig: lower_hex::<64>(&w.sig).ok_or(Refusal::Malformed)?,
        scope: w.scope,
        iss: w.iss,
        sub: w.sub,
        class: w.class,
        iat: w.iat,
        exp: w.exp,
    })
}

pub(crate) fn encode_pass(p: &Pass) -> String {
    let w = PassWire {
        v: 1,
        scope: p.scope.clone(),
        node: hex::encode(p.node),
        iss: p.iss.clone(),
        sub: p.sub.clone(),
        class: p.class.clone(),
        iat: p.iat,
        exp: p.exp,
        n: hex::encode(p.n),
        sig: hex::encode(p.sig),
    };
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&w).unwrap_or_default())
}

/// A personal pass: the device issues it for itself (issuer == subject, class owner).
pub(crate) fn mint_personal_pass(
    device: &NativeKeypair,
    node_key: &[u8; 32],
    scope: &str,
    iat: i64,
    exp: i64,
    n: [u8; NONCE_LEN],
) -> Pass {
    let id = device.peer_id();
    let mut p = Pass {
        scope: scope.to_string(),
        node: *node_key,
        iss: id.clone(),
        sub: id,
        class: CLASS_OWNER.to_string(),
        iat,
        exp,
        n,
        sig: [0; 64],
    };
    p.sig = device.sign(&pass_bytes(&p));
    p
}

// ------------------------------------------------------------------ requests

/// One write request as the node received it. `body_binding` is the client's
/// `Hbp-Body` claim (SHA-256 of a JSON body), `body_hash` what the node computed
/// over the body it read; blob and part bodies bind neither (the index binds them).
pub(crate) struct HbpRequest<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub content_length: u64,
    pub body_binding: Option<[u8; 32]>,
    pub body_hash: Option<[u8; 32]>,
    pub hbp_time: i64,
    pub nonce: [u8; NONCE_LEN],
    pub pass: &'a str,
    pub sig: [u8; 64],
}

/// req_bytes = "hollow-hbp-req1" || lp(node_key) || lp(METHOD) || lp(path) || lp(query)
///             || u64_be(content_length) || lp(body_binding or empty) || u64_be(hbp_time)
///             || lp(nonce) || lp(SHA-256(pass_bytes)).
#[allow(clippy::too_many_arguments)]
pub(crate) fn req_bytes(
    node_key: &[u8; 32],
    method: &str,
    path: &str,
    query: &str,
    content_length: u64,
    body_binding: Option<&[u8; 32]>,
    hbp_time: i64,
    nonce: &[u8; NONCE_LEN],
    pass_hash: &[u8; 32],
) -> Vec<u8> {
    let mut m = REQ_DOMAIN.to_vec();
    lp(&mut m, node_key);
    lp(&mut m, method.as_bytes());
    lp(&mut m, path.as_bytes());
    lp(&mut m, query.as_bytes());
    m.extend_from_slice(&content_length.to_be_bytes());
    lp(&mut m, body_binding.map_or(&[][..], |b| &b[..]));
    m.extend_from_slice(&(hbp_time as u64).to_be_bytes());
    lp(&mut m, nonce);
    lp(&mut m, pass_hash);
    m
}

// ------------------------------------------------------------------ status

/// status_bytes = "hollow-hbp-status1" || lp(node_key) || lp(c) || u64_be(node_now_s) || lp(body).
pub(crate) fn status_bytes(node_key: &[u8; 32], challenge: &[u8], node_now_s: i64, body: &[u8]) -> Vec<u8> {
    let mut m = STATUS_DOMAIN.to_vec();
    lp(&mut m, node_key);
    lp(&mut m, challenge);
    m.extend_from_slice(&(node_now_s as u64).to_be_bytes());
    lp(&mut m, body);
    m
}

pub(crate) fn sign_status(node: &SigningKey, challenge: &[u8], node_now_s: i64, body: &[u8]) -> [u8; 64] {
    node.sign(&status_bytes(&node.verifying_key().to_bytes(), challenge, node_now_s, body)).to_bytes()
}

/// A status is FRESH only for the challenge the client itself sent, under the key it holds.
pub(crate) fn status_fresh(node_key: &[u8; 32], my_challenge: &[u8], node_now_s: i64, body: &[u8], sig: &[u8; 64]) -> bool {
    verify(node_key, &status_bytes(node_key, my_challenge, node_now_s, body), sig)
}

// ------------------------------------------------------------------ the trait

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Malformed,
    WrongNode,
    WrongScope,
    NotYetValid,
    Expired,
    Overlong,
    /// The held roster does not count the subject (or the node holds none yet).
    NotCounted,
    BadPassSignature,
    BadRequestSignature,
    BodyMismatch,
    Unclaimed,
    AlreadyClaimed,
    BadToken,
    BadRoster,
    /// A merge would change the pinned recovery key.
    RecoveryKey,
    /// A roster push from a device none of paths (a), (b), (c) admits.
    PushRefused,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BudgetKey {
    Device(String),
    Lineage(String),
    Scope(String),
}

/// Who wrote a request and which budgets it draws from (each write charges all).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Writer {
    pub device: String,
    pub class: String,
    pub budgets: Vec<BudgetKey>,
}

pub(crate) enum AdminOp {
    /// `proof` = [`claim_proof`] by the token's setup key.
    Claim { proof: [u8; 64], roster: Roster },
    Push { roster: Roster },
}

/// An admin op that passed every check; [`WriteAuthority::apply`] makes the change.
/// The node checks the nonce between the two (A2, A3 step 8 before the change).
pub(crate) struct Admitted {
    /// The device that signed the request.
    pub device: String,
    change: Change,
}

enum Change {
    Claim { scope: String, roster: Roster },
    Push { roster: Roster },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AdminOutcome {
    pub digest: String,
}

pub(crate) trait WriteAuthority: Send + Sync {
    /// A6 steps 3-7: pass shape, node and scope, iat/exp, counted subject, pass
    /// signature, request signature, body binding.
    fn judge(&self, req: &HbpRequest<'_>, node_now_s: i64) -> Result<Writer, Refusal>;
    /// Claim and roster pushes, every check and nothing changed (A2 steps 3-7 and the
    /// body checks; A3 steps 3-7 and acceptance).
    fn admit(&self, op: AdminOp, req: &HbpRequest<'_>, node_now_s: i64) -> Result<Admitted, Refusal>;
    /// The change an admitted op makes; Err changes nothing.
    fn apply(&mut self, admitted: Admitted, node_now_s: i64) -> Result<AdminOutcome, Refusal>;
    /// Claim and roster pushes: the only remote changes to the authority. Err changes nothing.
    fn admin(&mut self, op: AdminOp, req: &HbpRequest<'_>, node_now_s: i64) -> Result<AdminOutcome, Refusal> {
        let a = self.admit(op, req, node_now_s)?;
        self.apply(a, node_now_s)
    }
    /// The held roster's digest (`Hbp-Roster`), once claimed.
    fn digest(&self) -> Option<String>;
    /// The scope writes are judged for, once claimed.
    fn scope(&self) -> Option<String>;
    /// The held roster, for `GET /admin/roster`.
    fn roster(&self) -> Option<&Roster>;
    /// State to persist after every admin op; handed back to the constructor at start.
    fn export(&self) -> Vec<u8>;
}

// ------------------------------------------------------------------ the roster authority

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Owner {
    master: String,
    r_pub: String,
    scope: String,
    claimed_at: i64,
    roster: Roster,
}

#[derive(Default, Serialize, Deserialize)]
struct Persisted {
    #[serde(default)]
    owner: Option<Owner>,
    /// The setup token's public key (hex), while unclaimed.
    #[serde(default)]
    setup_key: Option<String>,
}

/// A personal node's authority: the owner's roster, learned only from claim and from
/// pushes the held roster admits.
pub(crate) struct RosterAuthority {
    node_key: [u8; 32],
    owner: Option<Owner>,
    setup_key: Option<[u8; 32]>,
    authority: Authority,
    lineage: BTreeMap<String, String>,
}

/// The first non-root device on `device`'s vouch path (a root, or a device a root
/// vouched directly, is its own lineage), so puppets a thief vouches share its budget.
pub(crate) fn lineage_of(roster: &Roster, device: &str) -> Option<String> {
    let subset = roster.placing_subset(device)?;
    let vouched: BTreeSet<&str> = subset.vouches.iter().map(|v| v.device.as_str()).collect();
    Some(
        subset
            .vouches
            .iter()
            .find(|v| !vouched.contains(v.by.as_str()))
            .map_or_else(|| device.to_string(), |v| v.device.clone()),
    )
}

fn ms(s: i64) -> i64 {
    s.saturating_mul(1000)
}

impl RosterAuthority {
    pub(crate) fn new(node_key: [u8; 32], persisted: Option<&[u8]>) -> RosterAuthority {
        let p: Persisted = persisted.and_then(|b| serde_json::from_slice(b).ok()).unwrap_or_default();
        let mut a = RosterAuthority {
            node_key,
            owner: p.owner.map(|mut o| {
                o.roster = o.roster.reverified();
                o
            }),
            setup_key: p.setup_key.as_deref().and_then(lower_hex::<32>),
            authority: Authority::default(),
            lineage: BTreeMap::new(),
        };
        a.recompute();
        a
    }

    /// Sets the one-time claim token (only its setup key's public half is kept). False
    /// once claimed.
    pub(crate) fn set_setup_token(&mut self, token: &[u8; 32]) -> bool {
        if self.owner.is_some() {
            return false;
        }
        self.setup_key = Some(setup_signer(token).public_key_bytes());
        true
    }

    /// The operator's `release-owner`: forget the owner; a new claim needs a new token.
    pub(crate) fn release_owner(&mut self) {
        self.owner = None;
        self.setup_key = None;
        self.recompute();
    }

    pub(crate) fn claimed(&self) -> bool {
        self.owner.is_some()
    }

    fn recompute(&mut self) {
        match &self.owner {
            None => {
                self.authority = Authority::default();
                self.lineage.clear();
            }
            Some(o) => {
                self.authority = o.roster.authority();
                self.lineage = self
                    .authority
                    .counted
                    .iter()
                    .filter_map(|d| lineage_of(&o.roster, d).map(|l| (d.clone(), l)))
                    .collect();
            }
        }
    }

    /// Steps 3 (shape, node, iat/exp) and 5-7 for a pass in `scope`, without the
    /// counted check, which claim and push make their own way.
    fn signed(&self, req: &HbpRequest<'_>, now: i64, scope: &str, counted_first: Option<&Authority>) -> Result<Pass, Refusal> {
        let pass = parse_pass(req.pass)?;
        if pass.node != self.node_key {
            return Err(Refusal::WrongNode);
        }
        if pass.scope != scope {
            return Err(Refusal::WrongScope);
        }
        // Personal scope: a device's pass is its own, class owner.
        if pass.iss != pass.sub || pass.class != CLASS_OWNER {
            return Err(Refusal::Malformed);
        }
        if pass.exp <= pass.iat {
            return Err(Refusal::Malformed);
        }
        if pass.iat > now.saturating_add(CLOCK_WINDOW_S) {
            return Err(Refusal::NotYetValid);
        }
        if pass.exp <= now {
            return Err(Refusal::Expired);
        }
        // A pass stamped before 1970 or whose life does not fit an i64 is never valid.
        if pass.iat < 0 || pass.exp.checked_sub(pass.iat).is_none_or(|life| life > MAX_PASS_LIFE_S) {
            return Err(Refusal::Overlong);
        }
        if let Some(auth) = counted_first
            && !auth.counts(&pass.sub)
        {
            return Err(Refusal::NotCounted);
        }
        let iss = pubkey_from_peer_id(&pass.iss).ok_or(Refusal::Malformed)?;
        if !verify(&iss, &pass_bytes(&pass), &pass.sig) {
            return Err(Refusal::BadPassSignature);
        }
        let sub = pubkey_from_peer_id(&pass.sub).ok_or(Refusal::Malformed)?;
        let msg = req_bytes(
            &self.node_key,
            req.method,
            req.path,
            req.query,
            req.content_length,
            req.body_binding.as_ref(),
            req.hbp_time,
            &req.nonce,
            &pass_hash(&pass),
        );
        if !verify(&sub, &msg, &req.sig) {
            return Err(Refusal::BadRequestSignature);
        }
        if req.body_binding != req.body_hash {
            return Err(Refusal::BodyMismatch);
        }
        Ok(pass)
    }

    /// Push acceptance from subject `d` (A3): (a) counted by the held roster; (b) the
    /// body carries d's consent and a vouch for d by a counted device; (c) the body
    /// carries a recovery keeping d or a phrase admission of d under the PINNED key.
    fn push_admits(&self, owner: &Owner, body: &Roster, d: &str, now: i64) -> bool {
        if self.authority.counts(d) {
            return true;
        }
        let m = owner.master.as_str();
        let base = owner.roster.base();
        // (b): exactly two verifies, each statement alone, before any merge. A device the
        // held roster removed buys no merge by showing its old vouch (N1); only (c) brings it back.
        let removed = self.authority.removed.contains_key(d);
        let consent = body.consents.iter().find(|c| c.device == d);
        let vouch = body.vouches.iter().find(|v| v.device == d && v.by != d && v.base == base && self.authority.counts(&v.by));
        if let (false, Some(c), Some(v)) = (removed, consent, vouch)
            && verify_b64(d, consent_payload(m, d).as_bytes(), &c.sig)
            && verify_b64(&v.by, vouch_payload(m, &v.base, d).as_bytes(), &v.sig)
        {
            return true;
        }
        // (c): the phrase, under the PINNED recovery key, keeping or admitting d.
        let Some(r_key) = B64.decode(&owner.r_pub).ok().and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok()) else {
            return false;
        };
        let Some(m_key) = pubkey_from_peer_id(m) else { return false };
        let fresh = |at: i64| at <= ms(now).saturating_add(MAX_PHRASE_SKEW_MS);
        let both = |payload: &str, sig_r: &str, sig_m: &str| {
            verify_b64_key(&r_key, payload.as_bytes(), sig_r) && verify_b64_key(&m_key, payload.as_bytes(), sig_m)
        };
        let by_recovery = body
            .recoveries
            .iter()
            .filter(|r| fresh(r.at_ms) && r.keep.iter().any(|k| k == d))
            .take(MAX_RECOVERY_CHECKS)
            .any(|r| {
                let mut keep = r.keep.clone();
                keep.sort();
                keep.dedup();
                keep == r.keep && both(&recovery_payload(m, &owner.r_pub, r.at_ms, &keep, r.no_wait), &r.sig_r, &r.sig_m)
            });
        by_recovery
            || body.phrase_admits.iter().filter(|p| p.device == d && fresh(p.at_ms)).take(1).any(|p| {
                both(&phrase_admit_payload(m, &owner.r_pub, p.at_ms, d), &p.sig_r, &p.sig_m)
            })
    }
}

/// How far past the node's clock a phrase statement may be dated (the roster's own skew).
const MAX_PHRASE_SKEW_MS: i64 = 10 * 60 * 1000;

fn verify_b64_key(key: &[u8; 32], msg: &[u8], sig_b64: &str) -> bool {
    let Ok(sig) = B64.decode(sig_b64) else { return false };
    let Ok(sig) = <[u8; 64]>::try_from(sig.as_slice()) else { return false };
    verify(key, msg, &sig)
}

fn verify_b64(id: &str, msg: &[u8], sig_b64: &str) -> bool {
    pubkey_from_peer_id(id).is_some_and(|k| verify_b64_key(&k, msg, sig_b64))
}

impl WriteAuthority for RosterAuthority {
    fn judge(&self, req: &HbpRequest<'_>, now: i64) -> Result<Writer, Refusal> {
        let owner = self.owner.as_ref().ok_or(Refusal::Unclaimed)?;
        let pass = self.signed(req, now, &owner.scope, Some(&self.authority))?;
        let lineage = self.lineage.get(&pass.sub).cloned().unwrap_or_else(|| pass.sub.clone());
        Ok(Writer {
            budgets: vec![
                BudgetKey::Device(pass.sub.clone()),
                BudgetKey::Lineage(lineage),
                BudgetKey::Scope(owner.scope.clone()),
            ],
            device: pass.sub,
            class: pass.class,
        })
    }

    fn admit(&self, op: AdminOp, req: &HbpRequest<'_>, now: i64) -> Result<Admitted, Refusal> {
        match op {
            AdminOp::Claim { proof, roster } => {
                let scope = personal_scope(&roster.master);
                let pass = self.signed(req, now, &scope, None)?;
                if self.owner.is_some() {
                    return Err(Refusal::AlreadyClaimed);
                }
                let held = self.setup_key.ok_or(Refusal::BadToken)?;
                if !verify(&held, &claim_bytes(&self.node_key, &pass.sub, &roster.master), &proof) {
                    return Err(Refusal::BadToken);
                }
                let verified = roster.verified(ms(now));
                // A claim needs a phrase-rooted roster that counts the claimer: the
                // master key alone (pending, legacy) never takes a node.
                if verified.master.is_empty() || verified.r_pub.is_empty() || verified.recoveries.is_empty() {
                    return Err(Refusal::BadRoster);
                }
                if !verified.authority().counts(&pass.sub) {
                    return Err(Refusal::NotCounted);
                }
                Ok(Admitted { device: pass.sub, change: Change::Claim { scope, roster: verified } })
            }
            AdminOp::Push { roster } => {
                let owner = self.owner.as_ref().ok_or(Refusal::Unclaimed)?;
                let pass = self.signed(req, now, &owner.scope, None)?;
                if !self.push_admits(owner, &roster, &pass.sub, now) {
                    return Err(Refusal::PushRefused);
                }
                if roster.master != owner.master {
                    return Err(Refusal::BadRoster);
                }
                Ok(Admitted { device: pass.sub, change: Change::Push { roster: roster.verified(ms(now)) } })
            }
        }
    }

    fn apply(&mut self, admitted: Admitted, now: i64) -> Result<AdminOutcome, Refusal> {
        match admitted.change {
            Change::Claim { scope, roster } => {
                if self.owner.is_some() {
                    return Err(Refusal::AlreadyClaimed);
                }
                self.owner = Some(Owner {
                    master: roster.master.clone(),
                    r_pub: roster.r_pub.clone(),
                    scope,
                    claimed_at: now,
                    roster,
                });
                self.setup_key = None;
            }
            Change::Push { roster } => {
                let owner = self.owner.clone().ok_or(Refusal::Unclaimed)?;
                let merged = owner.roster.merged(&roster);
                if merged.r_pub != owner.r_pub {
                    return Err(Refusal::RecoveryKey);
                }
                self.owner = Some(Owner { roster: merged, ..owner });
            }
        }
        self.recompute();
        Ok(AdminOutcome { digest: self.digest().unwrap_or_default() })
    }

    fn digest(&self) -> Option<String> {
        self.owner.as_ref().map(|o| o.roster.digest())
    }

    fn scope(&self) -> Option<String> {
        self.owner.as_ref().map(|o| o.scope.clone())
    }

    fn roster(&self) -> Option<&Roster> {
        self.owner.as_ref().map(|o| &o.roster)
    }

    fn export(&self) -> Vec<u8> {
        serde_json::to_vec(&Persisted { owner: self.owner.clone(), setup_key: self.setup_key.map(hex::encode) })
            .unwrap_or_default()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::identity::roster::{sign_consent, sign_pending, sign_phrase_admit, sign_recovery, sign_removal, sign_vouch};

    pub(crate) const NOW: i64 = 1_800_000_000;
    pub(crate) const NODE: [u8; 32] = [7; 32];

    pub(crate) fn kp(n: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[n; 32])
    }

    /// An identity: master 1, recovery 2, first device 3 (genesis), more devices vouched.
    pub(crate) struct Id {
        pub master: NativeKeypair,
        pub recovery: NativeKeypair,
        pub roster: Roster,
    }

    pub(crate) fn identity() -> Id {
        let (master, recovery) = (kp(1), kp(2));
        let roster = Roster::genesis(&master, &recovery, &kp(3), ms(NOW - 1000));
        Id { master, recovery, roster }
    }

    impl Id {
        pub(crate) fn m(&self) -> String {
            self.master.peer_id()
        }
        /// `by` vouches `dev` into the current base (with dev's consent).
        pub(crate) fn vouch(&mut self, by: &NativeKeypair, dev: &NativeKeypair) {
            let base = self.roster.base();
            let m = self.m();
            self.roster.add_consent(sign_consent(dev, &m));
            self.roster.add_vouch(sign_vouch(by, &m, &base, &dev.peer_id()));
        }
        pub(crate) fn remove(&mut self, by: &NativeKeypair, dev: &NativeKeypair) {
            let base = self.roster.base();
            let m = self.m();
            self.roster.add_removal(sign_removal(by, &m, &base, &dev.peer_id(), &[]));
        }
    }

    pub(crate) fn pass_for(dev: &NativeKeypair, scope: &str, iat: i64, exp: i64) -> String {
        encode_pass(&mint_personal_pass(dev, &NODE, scope, iat, exp, [9; NONCE_LEN]))
    }

    pub(crate) struct Req {
        pub method: &'static str,
        pub path: String,
        pub query: String,
        pub cl: u64,
        pub binding: Option<[u8; 32]>,
        pub time: i64,
        pub nonce: [u8; NONCE_LEN],
        pub pass: String,
        pub sig: [u8; 64],
    }

    impl Req {
        pub(crate) fn as_hbp(&self, body_hash: Option<[u8; 32]>) -> HbpRequest<'_> {
            HbpRequest {
                method: self.method,
                path: &self.path,
                query: &self.query,
                content_length: self.cl,
                body_binding: self.binding,
                body_hash,
                hbp_time: self.time,
                nonce: self.nonce,
                pass: &self.pass,
                sig: self.sig,
            }
        }
    }

    pub(crate) fn signed_req(dev: &NativeKeypair, pass: String, method: &'static str, path: &str, cl: u64, binding: Option<[u8; 32]>) -> Req {
        let p = parse_pass(&pass).unwrap();
        let sig = dev.sign(&req_bytes(&NODE, method, path, "", cl, binding.as_ref(), NOW, &[4; NONCE_LEN], &pass_hash(&p)));
        Req { method, path: path.into(), query: String::new(), cl, binding, time: NOW, nonce: [4; NONCE_LEN], pass, sig }
    }

    /// A claim proof for this test node, as the app makes it.
    pub(crate) fn proof_for(token: &[u8; 32], dev: &NativeKeypair, master: &str) -> [u8; 64] {
        claim_proof(token, &NODE, &dev.peer_id(), master)
    }

    fn claimed(id: &Id) -> RosterAuthority {
        let mut a = RosterAuthority::new(NODE, None);
        assert!(a.set_setup_token(&[5; 32]));
        let scope = personal_scope(&id.m());
        let body = serde_json::to_vec(&serde_json::json!({"x": 1})).unwrap();
        let h: [u8; 32] = Sha256::digest(&body).into();
        let r = signed_req(&kp(3), pass_for(&kp(3), &scope, NOW, NOW + 86_400), "POST", "/admin/claim", body.len() as u64, Some(h));
        a.admin(AdminOp::Claim { proof: proof_for(&[5; 32], &kp(3), &id.m()), roster: id.roster.clone() }, &r.as_hbp(Some(h)), NOW).unwrap();
        a
    }

    fn write(a: &RosterAuthority, dev: &NativeKeypair, scope: &str) -> Result<Writer, Refusal> {
        let r = signed_req(dev, pass_for(dev, scope, NOW - 10, NOW + 86_400), "PUT", "/b/x", 10, None);
        a.judge(&r.as_hbp(None), NOW)
    }

    #[test]
    fn s3_kat_byte_layouts() {
        let p = Pass {
            scope: "personal:".to_string() + &"a".repeat(64),
            node: [1; 32],
            iss: kp(3).peer_id(),
            sub: kp(3).peer_id(),
            class: "owner".into(),
            iat: 1,
            exp: 2,
            n: [3; 16],
            sig: [0; 64],
        };
        let b = pass_bytes(&p);
        assert!(b.starts_with(b"hollow-hbp-pass1\x00\x00\x00\x49personal:"));
        assert_eq!(&b[b.len() - 36..b.len() - 16], &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 16][..]);
        assert_eq!(&b[b.len() - 16..], &[3; 16][..]);
        let r = req_bytes(&[1; 32], "PUT", "/b/x", "", 5, None, 9, &[2; 16], &[3; 32]);
        let mut want = b"hollow-hbp-req1".to_vec();
        for part in [&[1u8; 32][..], b"PUT", b"/b/x", b""] {
            want.extend_from_slice(&(part.len() as u32).to_be_bytes());
            want.extend_from_slice(part);
        }
        want.extend_from_slice(&5u64.to_be_bytes());
        want.extend_from_slice(&0u32.to_be_bytes());
        want.extend_from_slice(&9u64.to_be_bytes());
        want.extend_from_slice(&16u32.to_be_bytes());
        want.extend_from_slice(&[2; 16]);
        want.extend_from_slice(&32u32.to_be_bytes());
        want.extend_from_slice(&[3; 32]);
        assert_eq!(r, want);
        let s = status_bytes(&[1; 32], b"cc", 7, b"{}");
        assert!(s.starts_with(b"hollow-hbp-status1\x00\x00\x00\x20"));
        assert!(s.ends_with(b"\x00\x00\x00\x02cc\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x00\x02{}"));
        assert!(personal_scope("M").starts_with("personal:") && personal_scope("M").len() == 9 + 64);
        assert_eq!(node_fingerprint(&[1; 32]).len(), 39);
        assert_eq!(node_fingerprint(&[1; 32]).replace('-', ""), node_id(&[1; 32]));
        // Round trip through the wire form.
        let mut q = p.clone();
        q.sig = [5; 64];
        assert_eq!(parse_pass(&encode_pass(&q)).unwrap(), q);
    }

    #[test]
    fn s3_a_device_the_roster_counts_writes() {
        let id = identity();
        let a = claimed(&id);
        let w = write(&a, &kp(3), &personal_scope(&id.m())).unwrap();
        assert_eq!(w.device, kp(3).peer_id());
        assert_eq!(
            w.budgets,
            vec![
                BudgetKey::Device(kp(3).peer_id()),
                BudgetKey::Lineage(kp(3).peer_id()),
                BudgetKey::Scope(personal_scope(&id.m()))
            ]
        );
        assert_eq!(write(&a, &kp(40), &personal_scope(&id.m())), Err(Refusal::NotCounted));
    }

    #[test]
    fn s3_a_master_key_alone_writes_nothing_to_the_node() {
        let mut id = identity();
        let a = claimed(&id);
        assert_eq!(write(&a, &id.master, &personal_scope(&id.m())), Err(Refusal::NotCounted));
        // A pending join the master key signs never counts, however old.
        let m = id.m();
        let base = id.roster.base();
        id.roster.add_consent(sign_consent(&kp(41), &m));
        id.roster.add_pending(sign_pending(&id.master, &base, &kp(41).peer_id()));
        let mut a2 = RosterAuthority::new(NODE, None);
        a2.set_setup_token(&[5; 32]);
        let scope = personal_scope(&m);
        let r = signed_req(&kp(3), pass_for(&kp(3), &scope, NOW, NOW + 10), "POST", "/admin/claim", 0, None);
        a2.admin(AdminOp::Claim { proof: proof_for(&[5; 32], &kp(3), &m), roster: id.roster.clone() }, &r.as_hbp(None), NOW).unwrap();
        assert_eq!(write(&a2, &kp(41), &scope), Err(Refusal::NotCounted));
    }

    #[test]
    fn s3_lineage_is_the_first_non_root_on_the_vouch_path() {
        let mut id = identity();
        id.vouch(&kp(3), &kp(10));
        id.vouch(&kp(10), &kp(11));
        id.vouch(&kp(11), &kp(12));
        let a = claimed(&id);
        let scope = personal_scope(&id.m());
        let lineage = |d: u8| match &write(&a, &kp(d), &scope).unwrap().budgets[1] {
            BudgetKey::Lineage(l) => l.clone(),
            _ => unreachable!(),
        };
        assert_eq!(lineage(3), kp(3).peer_id(), "the root is its own lineage");
        assert_eq!(lineage(10), kp(10).peer_id(), "vouched by the root: its own");
        assert_eq!(lineage(11), kp(10).peer_id(), "puppets share their voucher's");
        assert_eq!(lineage(12), kp(10).peer_id());
    }

    #[test]
    fn s3_a_pass_for_another_node_or_scope_is_refused() {
        let id = identity();
        let a = claimed(&id);
        let other_scope = personal_scope("someone else");
        assert_eq!(write(&a, &kp(3), &other_scope), Err(Refusal::WrongScope));
        let p = encode_pass(&mint_personal_pass(&kp(3), &[8; 32], &personal_scope(&id.m()), NOW, NOW + 10, [1; 16]));
        let r = signed_req(&kp(3), p, "PUT", "/b/x", 1, None);
        assert_eq!(a.judge(&r.as_hbp(None), NOW), Err(Refusal::WrongNode));
    }

    #[test]
    fn s3_an_expired_future_or_overlong_pass_is_refused() {
        let id = identity();
        let a = claimed(&id);
        let s = personal_scope(&id.m());
        let judge = |iat: i64, exp: i64| {
            let r = signed_req(&kp(3), pass_for(&kp(3), &s, iat, exp), "PUT", "/b/x", 1, None);
            a.judge(&r.as_hbp(None), NOW)
        };
        assert_eq!(judge(NOW - 100, NOW), Err(Refusal::Expired));
        assert_eq!(judge(NOW + 301, NOW + 1000), Err(Refusal::NotYetValid));
        assert!(judge(NOW + 300, NOW + 1000).is_ok());
        assert_eq!(judge(NOW, NOW + MAX_PASS_LIFE_S + 1), Err(Refusal::Overlong));
        assert!(judge(NOW, NOW + MAX_PASS_LIFE_S).is_ok());
        assert_eq!(judge(NOW + 10, NOW + 10), Err(Refusal::Malformed));
    }

    #[test]
    fn s3_a_pass_whose_life_overflows_or_starts_before_1970_is_refused() {
        let id = identity();
        let a = claimed(&id);
        let s = personal_scope(&id.m());
        let judge = |iat: i64, exp: i64| {
            let r = signed_req(&kp(3), pass_for(&kp(3), &s, iat, exp), "PUT", "/b/x", 1, None);
            a.judge(&r.as_hbp(None), NOW)
        };
        // exp - iat does not fit an i64: refused, never a panic or a wrapped (negative) life.
        assert_eq!(judge(-1, i64::MAX), Err(Refusal::Overlong));
        assert_eq!(judge(i64::MIN, NOW + 10), Err(Refusal::Overlong));
        // A negative iat is refused even when the life would fit (a node clock near 1970).
        assert_eq!(judge(-5, NOW + 10), Err(Refusal::Overlong));
        let r = signed_req(&kp(3), pass_for(&kp(3), &s, -5, 200), "PUT", "/b/x", 1, None);
        assert_eq!(a.judge(&r.as_hbp(None), 100), Err(Refusal::Overlong));
    }

    #[test]
    fn s3_a_personal_pass_issued_for_another_device_is_refused() {
        let id = identity();
        let a = claimed(&id);
        let s = personal_scope(&id.m());
        // Issued by 3 for 40: not a personal pass, whoever signs the request.
        let mut p = mint_personal_pass(&kp(3), &NODE, &s, NOW, NOW + 10, [1; 16]);
        p.sub = kp(40).peer_id();
        p.sig = kp(3).sign(&pass_bytes(&p));
        let r = signed_req(&kp(40), encode_pass(&p), "PUT", "/b/x", 1, None);
        assert_eq!(a.judge(&r.as_hbp(None), NOW), Err(Refusal::Malformed));
        let mut p = mint_personal_pass(&kp(3), &NODE, &s, NOW, NOW + 10, [1; 16]);
        p.class = "admin".into();
        p.sig = kp(3).sign(&pass_bytes(&p));
        let r = signed_req(&kp(3), encode_pass(&p), "PUT", "/b/x", 1, None);
        assert_eq!(a.judge(&r.as_hbp(None), NOW), Err(Refusal::Malformed));
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn s3_each_signed_request_field_is_bound() {
        let id = identity();
        let a = claimed(&id);
        let s = personal_scope(&id.m());
        let base = || signed_req(&kp(3), pass_for(&kp(3), &s, NOW, NOW + 100), "PUT", "/b/x", 10, None);
        assert!(a.judge(&base().as_hbp(None), NOW).is_ok());
        let changes: Vec<Box<dyn Fn(&mut Req)>> = vec![
            Box::new(|r| r.method = "DELETE"),
            Box::new(|r| r.path = "/b/y".into()),
            Box::new(|r| r.query = "a=1".into()),
            Box::new(|r| r.cl = 11),
            Box::new(|r| r.binding = Some([1; 32])),
            Box::new(|r| r.time += 1),
            Box::new(|r| r.nonce[0] ^= 1),
            Box::new(|r| r.sig[0] ^= 1),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut r = base();
            change(&mut r);
            let hash = r.binding;
            assert_eq!(a.judge(&r.as_hbp(hash), NOW), Err(Refusal::BadRequestSignature), "field {i}");
        }
        // The request is bound to the exact pass: another valid pass of the same device fails.
        let mut r = base();
        r.pass = encode_pass(&mint_personal_pass(&kp(3), &NODE, &s, NOW, NOW + 100, [8; 16]));
        assert_eq!(a.judge(&r.as_hbp(None), NOW), Err(Refusal::BadRequestSignature));
        // A pass whose signature does not verify.
        let mut p = parse_pass(&base().pass).unwrap();
        p.exp += 1;
        let r = signed_req(&kp(3), encode_pass(&p), "PUT", "/b/x", 10, None);
        assert_eq!(a.judge(&r.as_hbp(None), NOW), Err(Refusal::BadPassSignature));
        // A bound body that does not hash to the binding.
        let r = signed_req(&kp(3), pass_for(&kp(3), &s, NOW, NOW + 100), "POST", "/admin/roster", 2, Some([1; 32]));
        assert_eq!(a.judge(&r.as_hbp(Some([2; 32])), NOW), Err(Refusal::BodyMismatch));
        assert_eq!(a.judge(&r.as_hbp(None), NOW), Err(Refusal::BodyMismatch));
    }

    fn push(a: &mut RosterAuthority, dev: &NativeKeypair, scope: &str, roster: &Roster) -> Result<AdminOutcome, Refusal> {
        let r = signed_req(dev, pass_for(dev, scope, NOW, NOW + 100), "POST", "/admin/roster", 0, None);
        a.admin(AdminOp::Push { roster: roster.clone() }, &r.as_hbp(None), NOW)
    }

    #[test]
    fn s3_a_removed_device_is_refused_once_its_removal_is_pushed() {
        let mut id = identity();
        let mut a = claimed(&id);
        id.vouch(&kp(3), &kp(10));
        let s = personal_scope(&id.m());
        // 10 is unknown to the node until pushed; it pushes itself with its vouch (path b).
        assert_eq!(write(&a, &kp(10), &s), Err(Refusal::NotCounted));
        push(&mut a, &kp(10), &s, &id.roster).unwrap();
        assert!(write(&a, &kp(10), &s).is_ok());
        id.remove(&kp(3), &kp(10));
        push(&mut a, &kp(3), &s, &id.roster).unwrap();
        assert_eq!(write(&a, &kp(10), &s), Err(Refusal::NotCounted));
        // N1: its own pushes are refused too, and an older roster never brings it back.
        let older = {
            let mut o = identity();
            o.vouch(&kp(3), &kp(10));
            o.roster
        };
        assert_eq!(push(&mut a, &kp(10), &s, &older), Err(Refusal::PushRefused));
        push(&mut a, &kp(3), &s, &older).unwrap();
        assert_eq!(write(&a, &kp(10), &s), Err(Refusal::NotCounted), "an older roster never brings a removed device back");
    }

    #[test]
    fn s3_a_strangers_roster_push_is_refused_before_merge() {
        let id = identity();
        let mut a = claimed(&id);
        let s = personal_scope(&id.m());
        let before = a.digest();
        let mut evil = id.roster.clone();
        evil.add_consent(sign_consent(&kp(50), &id.m()));
        evil.add_vouch(sign_vouch(&kp(51), &id.m(), &id.roster.base(), &kp(50).peer_id()));
        assert_eq!(push(&mut a, &kp(50), &s, &evil), Err(Refusal::PushRefused));
        assert_eq!(a.digest(), before);
        // Another identity's roster: refused whoever pushes.
        assert_eq!(push(&mut a, &kp(3), &s, &identity_of(60).roster), Err(Refusal::BadRoster));
    }

    fn identity_of(n: u8) -> Id {
        let (master, recovery) = (kp(n), kp(n + 1));
        let roster = Roster::genesis(&master, &recovery, &kp(n + 2), ms(NOW - 1000));
        Id { master, recovery, roster }
    }

    #[test]
    fn s3_the_phrase_takes_the_node_back_from_a_thief() {
        let mut id = identity();
        id.vouch(&kp(3), &kp(10)); // 10 = thief
        let mut a = claimed(&id);
        let s = personal_scope(&id.m());
        push(&mut a, &kp(10), &s, &id.roster).unwrap();
        // The thief removes the honest device.
        id.remove(&kp(10), &kp(3));
        push(&mut a, &kp(10), &s, &id.roster).unwrap();
        // The phrase, typed on a new device 20, starts a base keeping only it (path c).
        let m = id.m();
        let mut fresh = id.roster.clone();
        fresh.add_consent(sign_consent(&kp(20), &m));
        fresh.recoveries.push(sign_recovery(&id.master, &id.recovery, ms(NOW), &[kp(20).peer_id()], false));
        push(&mut a, &kp(20), &s, &fresh).unwrap();
        assert!(write(&a, &kp(20), &s).is_ok());
        assert_eq!(write(&a, &kp(10), &s), Err(Refusal::NotCounted));
        // A phrase admission works the same way.
        let mut admit = fresh.clone();
        admit.add_consent(sign_consent(&kp(21), &m));
        admit.phrase_admits.push(sign_phrase_admit(&id.master, &id.recovery, ms(NOW) + 1, &kp(21).peer_id()));
        push(&mut a, &kp(21), &s, &admit).unwrap();
        assert!(write(&a, &kp(21), &s).is_ok());
    }

    #[test]
    fn s3_a_recovery_under_another_key_is_refused() {
        let id = identity();
        let mut a = claimed(&id);
        let s = personal_scope(&id.m());
        let other_r = kp(99);
        let mut evil = id.roster.clone();
        evil.r_pub = crate::identity::roster::r_pub_of(&other_r);
        evil.add_consent(sign_consent(&kp(20), &id.m()));
        evil.recoveries = vec![sign_recovery(&id.master, &other_r, ms(NOW), &[kp(20).peer_id()], false)];
        assert_eq!(push(&mut a, &kp(20), &s, &evil), Err(Refusal::PushRefused));
        // Even from a counted device, a merge never takes another recovery key.
        push(&mut a, &kp(3), &s, &evil).unwrap();
        assert_eq!(write(&a, &kp(20), &s), Err(Refusal::NotCounted));
    }

    #[test]
    fn s3_claim_rules() {
        let id = identity();
        let s = personal_scope(&id.m());
        let claim = |a: &mut RosterAuthority, dev: &NativeKeypair, token: [u8; 32], roster: &Roster| {
            let r = signed_req(dev, pass_for(dev, &s, NOW, NOW + 100), "POST", "/admin/claim", 0, None);
            a.admin(AdminOp::Claim { proof: proof_for(&token, dev, &roster.master), roster: roster.clone() }, &r.as_hbp(None), NOW)
        };
        let mut a = RosterAuthority::new(NODE, None);
        assert_eq!(claim(&mut a, &kp(3), [5; 32], &id.roster), Err(Refusal::BadToken), "no token minted");
        a.set_setup_token(&[5; 32]);
        assert_eq!(claim(&mut a, &kp(3), [6; 32], &id.roster), Err(Refusal::BadToken));
        assert_eq!(claim(&mut a, &kp(40), [5; 32], &id.roster), Err(Refusal::NotCounted));
        assert_eq!(claim(&mut a, &id.master, [5; 32], &id.roster), Err(Refusal::NotCounted));
        // A legacy roster (no phrase) cannot claim.
        let legacy = Roster::legacy_for_test(&id.master, &[&kp(3)]);
        assert_eq!(claim(&mut a, &kp(3), [5; 32], &legacy), Err(Refusal::BadRoster));
        assert!(!a.claimed(), "a failed claim changes nothing");
        claim(&mut a, &kp(3), [5; 32], &id.roster).unwrap();
        assert!(a.claimed());
        assert_eq!(claim(&mut a, &kp(3), [5; 32], &id.roster), Err(Refusal::AlreadyClaimed));
        // Persisted and restored.
        let b = RosterAuthority::new(NODE, Some(&a.export()));
        assert!(write(&b, &kp(3), &s).is_ok());
        assert_eq!(b.digest(), a.digest());
        let mut c = RosterAuthority::new(NODE, Some(&a.export()));
        c.release_owner();
        assert_eq!(write(&c, &kp(3), &s), Err(Refusal::Unclaimed));
        assert!(c.set_setup_token(&[1; 32]), "released: a new token may be minted");
    }

    /// F4 (S8 review): the token never travels and the node never holds it. A claim
    /// carries a proof by the token's setup key over (node, claiming device, master),
    /// so a proof seen in transit claims nothing for another device, node or identity.
    #[test]
    fn s8_a_claim_proves_the_token_without_sending_it() {
        let mut id = identity();
        id.vouch(&kp(3), &kp(10));
        let s = personal_scope(&id.m());
        let token = [5u8; 32];
        let attempt = |a: &mut RosterAuthority, dev: &NativeKeypair, proof: [u8; 64]| {
            let r = signed_req(dev, pass_for(dev, &s, NOW, NOW + 100), "POST", "/admin/claim", 0, None);
            a.admin(AdminOp::Claim { proof, roster: id.roster.clone() }, &r.as_hbp(None), NOW)
        };
        let mut a = RosterAuthority::new(NODE, None);
        a.set_setup_token(&token);
        let saved = String::from_utf8(a.export()).unwrap();
        assert!(!saved.contains(&hex::encode(token)), "the node keeps no copy of the token");
        assert!(!saved.contains(&hex::encode(Sha256::digest(token))), "nor anything that claims with it");
        // A proof made for kp(3), replayed by another counted device of the same identity.
        let seen = proof_for(&token, &kp(3), &id.m());
        assert_eq!(attempt(&mut a, &kp(10), seen), Err(Refusal::BadToken));
        // A proof for another node, another identity, or the raw token bytes.
        let elsewhere = claim_proof(&token, &[8; 32], &kp(3).peer_id(), &id.m());
        assert_eq!(attempt(&mut a, &kp(3), elsewhere), Err(Refusal::BadToken));
        assert_eq!(attempt(&mut a, &kp(3), proof_for(&token, &kp(3), &kp(77).peer_id())), Err(Refusal::BadToken));
        let mut raw = [0u8; 64];
        raw[..32].copy_from_slice(&token);
        assert_eq!(attempt(&mut a, &kp(3), raw), Err(Refusal::BadToken));
        assert!(!a.claimed());
        attempt(&mut a, &kp(3), seen).unwrap();
        assert!(a.claimed());
    }

    #[test]
    fn s8_claim_bytes_layout() {
        let m = claim_bytes(&[1; 32], "D", "M");
        let mut want = b"hollow-hbp-claim1".to_vec();
        for part in [&[1u8; 32][..], b"D", b"M"] {
            want.extend_from_slice(&(part.len() as u32).to_be_bytes());
            want.extend_from_slice(part);
        }
        assert_eq!(m, want);
        // The setup key is SHA-256("hollow-hbp-setup1" || token) as an Ed25519 seed.
        let mut h = Sha256::new();
        h.update(b"hollow-hbp-setup1");
        h.update([5u8; 32]);
        let seed: [u8; 32] = h.finalize().into();
        assert_eq!(setup_signer(&[5; 32]).public_key_bytes(), NativeKeypair::from_secret_bytes(&seed).public_key_bytes());
    }

    #[test]
    fn s3_mutual_removal_keeps_the_device_closer_to_the_phrase() {
        let mut id = identity();
        id.vouch(&kp(3), &kp(10));
        id.remove(&kp(3), &kp(10));
        id.remove(&kp(10), &kp(3));
        let a = claimed(&id);
        let s = personal_scope(&id.m());
        assert!(write(&a, &kp(3), &s).is_ok());
        assert_eq!(write(&a, &kp(10), &s), Err(Refusal::NotCounted));
    }

    #[test]
    fn s3_a_replayed_status_is_not_fresh() {
        let node = SigningKey::from_bytes(&[7; 32]);
        let key = node.verifying_key().to_bytes();
        let sig = sign_status(&node, b"mine", NOW, b"{}");
        assert!(status_fresh(&key, b"mine", NOW, b"{}", &sig));
        assert!(!status_fresh(&key, b"theirs", NOW, b"{}", &sig), "another client's challenge");
        assert!(!status_fresh(&key, b"mine", NOW + 1, b"{}", &sig), "the time is signed");
        assert!(!status_fresh(&key, b"mine", NOW, b"{ }", &sig));
        assert!(!status_fresh(&[8; 32], b"mine", NOW, b"{}", &sig));
    }

    #[test]
    fn junk_passes_never_parse() {
        for j in ["", "e30", "!!!!", &"A".repeat(2000)] {
            assert_eq!(parse_pass(j), Err(Refusal::Malformed));
        }
        let mut p = mint_personal_pass(&kp(3), &NODE, &personal_scope("x"), 1, 2, [0; 16]);
        p.iss = "not-a-peer-id".into();
        assert_eq!(parse_pass(&encode_pass(&p)), Err(Refusal::Malformed));
    }

    #[test]
    fn rev_claim_a_pre_s8_token_hash_row_refuses_every_claim() {
        let id = identity();
        let s = personal_scope(&id.m());
        let token = [5u8; 32];
        let legacy = serde_json::to_vec(&serde_json::json!({"owner": null, "token_hash": hex::encode(Sha256::digest(token))})).unwrap();
        let mut a = RosterAuthority::new(NODE, Some(&legacy));
        let r = signed_req(&kp(3), pass_for(&kp(3), &s, NOW, NOW + 100), "POST", "/admin/claim", 0, None);
        assert_eq!(a.admin(AdminOp::Claim { proof: proof_for(&token, &kp(3), &id.m()), roster: id.roster.clone() }, &r.as_hbp(None), NOW), Err(Refusal::BadToken));
        let mut forged = [0u8; 64];
        forged[..32].copy_from_slice(&Sha256::digest(token));
        assert_eq!(a.admin(AdminOp::Claim { proof: forged, roster: id.roster.clone() }, &r.as_hbp(None), NOW), Err(Refusal::BadToken));
        assert!(!a.claimed());
        // A malformed or uppercase stored key fails closed.
        let up = serde_json::to_vec(&serde_json::json!({"setup_key": hex::encode(setup_signer(&token).public_key_bytes()).to_uppercase()})).unwrap();
        let mut b = RosterAuthority::new(NODE, Some(&up));
        assert_eq!(b.admin(AdminOp::Claim { proof: proof_for(&token, &kp(3), &id.m()), roster: id.roster.clone() }, &r.as_hbp(None), NOW), Err(Refusal::BadToken));
    }

    #[test]
    fn rev_claim_a_new_mint_voids_the_old_token_and_a_claim_spends_it() {
        let id = identity();
        let s = personal_scope(&id.m());
        let claim = |a: &mut RosterAuthority, token: [u8; 32]| {
            let r = signed_req(&kp(3), pass_for(&kp(3), &s, NOW, NOW + 100), "POST", "/admin/claim", 0, None);
            a.admin(AdminOp::Claim { proof: proof_for(&token, &kp(3), &id.m()), roster: id.roster.clone() }, &r.as_hbp(None), NOW)
        };
        let mut a = RosterAuthority::new(NODE, None);
        a.set_setup_token(&[1; 32]);
        a.set_setup_token(&[2; 32]);
        assert_eq!(claim(&mut a, [1; 32]), Err(Refusal::BadToken));
        claim(&mut a, [2; 32]).unwrap();
        let saved = String::from_utf8(a.export()).unwrap();
        assert!(saved.contains("\"setup_key\":null"), "{saved}");
        let mut b = RosterAuthority::new(NODE, Some(saved.as_bytes()));
        b.release_owner();
        assert_eq!(claim(&mut b, [2; 32]), Err(Refusal::BadToken), "release voids the spent token");
        // The node key or the device key signing claim_bytes is no proof.
        let mut c = RosterAuthority::new(NODE, None);
        c.set_setup_token(&[3; 32]);
        let r = signed_req(&kp(3), pass_for(&kp(3), &s, NOW, NOW + 100), "POST", "/admin/claim", 0, None);
        let by_dev = kp(3).sign(&claim_bytes(&NODE, &kp(3).peer_id(), &id.m()));
        assert_eq!(c.admin(AdminOp::Claim { proof: by_dev, roster: id.roster.clone() }, &r.as_hbp(None), NOW), Err(Refusal::BadToken));
    }
}
