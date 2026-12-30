//! The client half of our personal storage node (design V2 A2-A4, A12): the node's own
//! clock as a challenge-signed /status tells it, a pass per node minted in RAM, and the
//! roster pusher, so the node judges every write by the roster our devices count now.
//! The HTTP client is track S4's, behind [`NodeTransport`].

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::hbp_auth;
use super::hbp_client::say;
use super::node_offer::{self, NodeAddr};
use super::types::NetworkEvent;
use crate::identity::native_identity::NativeKeypair;
use crate::identity::roster::{Roster, MAX_ROSTER_BYTES};
use crate::storage::MessageStore;

/// A fresh status's clock offset stands this long; then the next request reads it again.
const CLOCK_FRESH_MS: i64 = 10 * 60 * 1000;
/// Passes are minted for 30 days and minted again under 7 days left (A4).
const PASS_LIFE_S: i64 = 30 * 86_400;
const PASS_RENEW_S: i64 = 7 * 86_400;
/// At most one roster pull per node this often (N8).
const PULL_EVERY_MS: i64 = 10 * 60 * 1000;
/// Pushes that failed are tried again after this, doubling up to 30 min (A3).
const RETRY_FIRST_MS: i64 = 30 * 1000;
const RETRY_MAX_MS: i64 = 30 * 60 * 1000;
/// Largest /status body read.
const MAX_STATUS_BYTES: usize = 64 * 1024;
/// Pushes to an old node (one we no longer use) per day, so one that never answers is
/// not asked every half hour for a month.
pub(crate) const OLD_NODE_TRIES_PER_DAY: i64 = 3;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

// -- Transport --

/// One request to a node. Headers are only ours; the transport adds nothing that is signed.
/// Debug names only the method: the endpoint, path and pass headers never reach a log.
#[derive(Clone)]
#[allow(dead_code)] // read by S4's client
pub(crate) struct NodeRequest {
    pub endpoint: String,
    pub method: &'static str,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Our own node: S4's address judge is skipped for it, never for a friend's (B2).
    pub own: bool,
}

impl std::fmt::Debug for NodeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NodeRequest({} ..)", self.method)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NodeReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl NodeReply {
    /// A header present exactly once, by case-insensitive name.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let mut it = self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name));
        let first = it.next()?;
        it.next().is_none().then_some(first.1.as_str())
    }
}

pub(crate) type NodeFuture<'a> = Pin<Box<dyn Future<Output = Result<NodeReply, String>> + Send + 'a>>;

/// What talks HTTP to a node. S4's contract (B2, F7): redirects off, every resolved
/// address judged and the connection pinned to it, for every friend-sourced node; an
/// error names no endpoint, key or blob id (it reaches `hollow_log!`).
pub(crate) trait NodeTransport: Send + Sync {
    fn send(&self, req: NodeRequest) -> NodeFuture<'_>;
}

fn transport_slot() -> &'static RwLock<Option<Arc<dyn NodeTransport>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn NodeTransport>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Plug the HTTP client in (S4); until then the pusher has nothing to talk through.
#[allow(dead_code)] // S4 sets it at node start
pub(crate) fn set_transport(t: Option<Arc<dyn NodeTransport>>) {
    if let Ok(mut slot) = transport_slot().write() {
        *slot = t;
    }
}

fn transport() -> Option<Arc<dyn NodeTransport>> {
    transport_slot().read().ok()?.clone()
}

fn local_ms() -> i64 {
    super::types::now_ms()
}

fn target_key(node: &NodeAddr) -> String {
    format!("{}|{}", node.endpoint, node.key)
}

// -- The node's clock (A4) --

#[derive(Clone, Copy, Debug)]
struct Clock {
    offset_s: i64,
    at_ms: i64,
}

/// Node clocks held at once: every node this device reads from or writes to (friends'
/// too), so a friend re-offering new addresses cannot grow it without end.
const CLOCK_CAP: usize = 256;

fn clocks() -> &'static Mutex<HashMap<String, Clock>> {
    static CLOCKS: OnceLock<Mutex<HashMap<String, Clock>>> = OnceLock::new();
    CLOCKS.get_or_init(Default::default)
}

/// Books `c` for `k`. A full book drops its stale clocks first (they are read again
/// anyway), then the one read longest ago.
fn clock_insert(book: &mut HashMap<String, Clock>, k: String, c: Clock, now: i64) {
    if book.len() >= CLOCK_CAP && !book.contains_key(&k) {
        book.retain(|_, c| now.saturating_sub(c.at_ms) < CLOCK_FRESH_MS && now >= c.at_ms);
        if book.len() >= CLOCK_CAP
            && let Some(oldest) = book.iter().min_by_key(|(_, c)| c.at_ms).map(|(k, _)| k.clone())
        {
            book.remove(&oldest);
        }
    }
    book.insert(k, c);
}

/// A /status the node signed for our own challenge.
#[derive(Clone, Debug)]
#[allow(dead_code)] // the status S8 shows
pub(crate) struct FreshStatus {
    pub body: serde_json::Value,
    pub node_now_s: i64,
}

fn decimal(s: &str) -> Option<i64> {
    if s.is_empty() || s.len() > 18 || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.parse().ok()
}

fn lower_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N || s.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    hex::decode(s).ok()?.try_into().ok()
}

/// Why a /status did not count as fresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StatusFault {
    /// Not a 200, or a body over [`MAX_STATUS_BYTES`].
    NotOk(u16),
    /// No `Hbp-Time` or `Hbp-Sig` in their one shape.
    Unsigned,
    /// Not signed by the key we hold over our challenge.
    NotOurs,
    /// Signed over our challenge by ANOTHER key, which the body names: the endpoint now
    /// speaks for a node we never trusted (Q12). Refused like any bad status, and surfaced.
    KeyChanged,
    /// Signed, but the body is not JSON.
    Unreadable,
}

impl std::fmt::Display for StatusFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StatusFault::NotOk(500..) => say::BEHIND,
            StatusFault::NotOk(_) | StatusFault::Unsigned | StatusFault::Unreadable => say::NOT_A_BOX,
            StatusFault::NotOurs => say::UNPROVEN,
            StatusFault::KeyChanged => say::NEW_KEY,
        })
    }
}

/// The request for a /status signed over `challenge`.
pub(crate) fn status_request(node: &NodeAddr, challenge: &[u8; 16], own: bool) -> NodeRequest {
    NodeRequest {
        endpoint: node.endpoint.clone(),
        method: "GET",
        path: "/status".into(),
        query: format!("c={}", hex::encode(challenge)),
        headers: Vec::new(),
        body: Vec::new(),
        own,
    }
}

/// Judges a /status answer to [`status_request`] sent at `sent` and answered at
/// `received` (local ms). Counted fresh only when the node echoes OUR challenge under the
/// key we hold, so a replayed status never is (F6); its time sets the offset every later
/// request stamps by, whatever this device's clock says.
pub(crate) fn judge_status(
    node: &NodeAddr,
    challenge: &[u8; 16],
    sent: i64,
    received: i64,
    reply: &NodeReply,
) -> Result<FreshStatus, StatusFault> {
    let key = node.key_bytes().ok_or(StatusFault::NotOurs)?;
    if reply.status != 200 || reply.body.len() > MAX_STATUS_BYTES {
        return Err(StatusFault::NotOk(reply.status));
    }
    let node_now_s = reply.header("hbp-time").and_then(decimal).ok_or(StatusFault::Unsigned)?;
    let sig = reply.header("hbp-sig").and_then(lower_hex::<64>).ok_or(StatusFault::Unsigned)?;
    if !hbp_auth::status_fresh(&key, challenge, node_now_s, &reply.body, &sig) {
        let named = serde_json::from_slice::<serde_json::Value>(&reply.body)
            .ok()
            .and_then(|v| v.get("node").and_then(|k| k.as_str()).and_then(lower_hex::<32>));
        return Err(match named {
            Some(other) if other != key && hbp_auth::status_fresh(&other, challenge, node_now_s, &reply.body, &sig) => {
                StatusFault::KeyChanged
            }
            _ => StatusFault::NotOurs,
        });
    }
    let body = serde_json::from_slice(&reply.body).map_err(|_| StatusFault::Unreadable)?;
    let midpoint_s = sent.saturating_add(received.saturating_sub(sent) / 2) / 1000;
    let clock = Clock { offset_s: node_now_s.saturating_sub(midpoint_s), at_ms: received };
    if let Ok(mut c) = clocks().lock() {
        clock_insert(&mut c, target_key(node), clock, received);
    }
    Ok(FreshStatus { body, node_now_s })
}

/// A fresh random status challenge.
pub(crate) fn status_challenge() -> Result<[u8; 16], String> {
    let mut challenge = [0u8; 16];
    getrandom::fill(&mut challenge).map_err(|e| format!("RNG failed: {e}"))?;
    Ok(challenge)
}

/// GET /status with a fresh challenge, judged by [`judge_status`].
pub(crate) async fn fresh_status(t: &dyn NodeTransport, node: &NodeAddr, own: bool) -> Result<FreshStatus, String> {
    if node.key_bytes().is_none() {
        return Err("The storage box's key is not valid".into());
    }
    let challenge = status_challenge()?;
    let sent = local_ms();
    let reply = t.send(status_request(node, &challenge, own)).await?;
    judge_status(node, &challenge, sent, local_ms(), &reply).map_err(|f| f.to_string())
}

/// The node's time now, from a fresh status's offset; `None` once it is stale.
pub(crate) fn node_now_s(node: &NodeAddr) -> Option<i64> {
    let now = local_ms();
    let c = *clocks().lock().ok()?.get(&target_key(node))?;
    (now.saturating_sub(c.at_ms) < CLOCK_FRESH_MS && now >= c.at_ms).then(|| (now / 1000).saturating_add(c.offset_s))
}

pub(crate) fn forget_clock(node: &NodeAddr) {
    if let Ok(mut c) = clocks().lock() {
        c.remove(&target_key(node));
    }
}

async fn node_time(t: &dyn NodeTransport, node: &NodeAddr, own: bool) -> Result<i64, String> {
    if let Some(now) = node_now_s(node) {
        return Ok(now);
    }
    fresh_status(t, node, own).await?;
    node_now_s(node).ok_or_else(|| "The storage box's clock is unknown".into())
}

// -- Passes (A4, A5): self-issued, RAM only --

fn passes() -> &'static Mutex<HashMap<(String, String), hbp_auth::Pass>> {
    static PASSES: OnceLock<Mutex<HashMap<(String, String), hbp_auth::Pass>>> = OnceLock::new();
    PASSES.get_or_init(Default::default)
}

/// This device's pass for `node_key` in `scope`, in node time; minted again under a week left.
fn pass_for(device: &NativeKeypair, scope: &str, node_key: &[u8; 32], node_now: i64) -> Result<String, String> {
    let k = (device.peer_id(), format!("{}|{}", hex::encode(node_key), scope));
    let mut held = passes().lock().map_err(|_| "pass lock")?;
    if let Some(p) = held.get(&k)
        && p.iat <= node_now
        && p.exp.saturating_sub(node_now) >= PASS_RENEW_S
    {
        return Ok(hbp_auth::encode_pass(p));
    }
    let mut n = [0u8; hbp_auth::NONCE_LEN];
    getrandom::fill(&mut n).map_err(|e| format!("RNG failed: {e}"))?;
    let p = hbp_auth::mint_personal_pass(device, node_key, scope, node_now, node_now.saturating_add(PASS_LIFE_S), n);
    let wire = hbp_auth::encode_pass(&p);
    held.insert(k, p);
    Ok(wire)
}

/// The `Hbp-*` headers of one request. The ONLY place request bytes are signed: their
/// layout is `hbp_auth`'s, so S2's next copy of it changes this call alone.
#[allow(clippy::too_many_arguments)]
fn signed_headers(
    device: &NativeKeypair,
    node_key: &[u8; 32],
    pass_wire: &str,
    method: &str,
    path: &str,
    query: &str,
    content_length: u64,
    body_binding: Option<[u8; 32]>,
    hbp_time: i64,
) -> Result<Vec<(String, String)>, String> {
    let pass = hbp_auth::parse_pass(pass_wire).map_err(|_| "pass")?;
    let mut nonce = [0u8; hbp_auth::NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("RNG failed: {e}"))?;
    let msg = hbp_auth::req_bytes(
        node_key,
        method,
        path,
        query,
        content_length,
        body_binding.as_ref(),
        hbp_time,
        &nonce,
        &hbp_auth::pass_hash(&pass),
    );
    let mut h = vec![
        ("Hbp-Pass".to_string(), pass_wire.to_string()),
        ("Hbp-Sig".to_string(), hex::encode(device.sign(&msg))),
        ("Hbp-Time".to_string(), hbp_time.to_string()),
        ("Hbp-Nonce".to_string(), hex::encode(nonce)),
    ];
    if let Some(b) = body_binding {
        h.push(("Hbp-Body".to_string(), hex::encode(b)));
    }
    Ok(h)
}

/// The `Hbp-*` headers of one blob write (S4) to `node` in `scope`, stamped in node
/// time, read again from a fresh status once stale. Blob and part bodies are bound by
/// their length and the node's own chunk checks, never an `Hbp-Body`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_headers(
    t: &dyn NodeTransport,
    device: &NativeKeypair,
    scope: &str,
    node: &NodeAddr,
    own: bool,
    method: &str,
    path: &str,
    query: &str,
    content_length: u64,
) -> Result<Vec<(String, String)>, String> {
    let key = node.key_bytes().ok_or("The storage box's key is not valid")?;
    let now = node_time(t, node, own).await?;
    let pass = pass_for(device, scope, &key, now)?;
    signed_headers(device, &key, &pass, method, path, query, content_length, None, now)
}

/// One signed admin request to our node in `scope`, stamped in node time. A refusal for
/// the time reads the clock again and tries once more (A4); so does a change that raced
/// the node's operator (503 "retry"), under a new nonce.
async fn admin_request(
    t: &dyn NodeTransport,
    device: &NativeKeypair,
    scope: &str,
    node: &NodeAddr,
    method: &'static str,
    path: &str,
    body: Vec<u8>,
) -> Result<NodeReply, String> {
    let key = node.key_bytes().ok_or("The storage box's key is not valid")?;
    let binding = (method == "POST").then(|| <[u8; 32]>::from(Sha256::digest(&body)));
    for attempt in 0..2 {
        let now = node_time(t, node, true).await?;
        let pass = pass_for(device, scope, &key, now)?;
        let headers = signed_headers(device, &key, &pass, method, path, "", body.len() as u64, binding, now)?;
        let reply = t
            .send(NodeRequest {
                endpoint: node.endpoint.clone(),
                method,
                path: path.to_string(),
                query: String::new(),
                headers,
                body: body.clone(),
                own: true,
            })
            .await?;
        let says = |word: &[u8]| reply.body.windows(word.len()).any(|w| w == word);
        if attempt == 0 && reply.status == 401 && says(b"time") {
            forget_clock(node);
            continue;
        }
        if attempt == 0 && reply.status == 503 && says(b"retry") {
            continue;
        }
        return Ok(reply);
    }
    Err(say::REFUSED.into())
}

pub(crate) fn refused(reply: &NodeReply) -> String {
    let (status, code) = (reply.status, super::hbp_client::error_code(&reply.body));
    hollow_log!("[HOLLOW-NODE] A storage node refused a request: {status} {code}");
    match status {
        403 if code == "bad_token" => say::TOKEN,
        409 => say::TAKEN,
        // An hour's wait for an address that was refused 32 times; the day's limits by the day;
        // anything else, a proxy's own word too, frees up in seconds.
        429 if code == "too_many_refused" => say::BUSY,
        429 if matches!(code.as_str(), "daily_writes" | "daily_bytes") => say::TODAY,
        429 => say::SOON,
        500.. => say::TROUBLE,
        _ => say::REFUSED,
    }
    .into()
}

// -- Claim, push, pull (A2, A3) --

/// The key a node names in its unsigned `/status`: nothing is trusted yet. The caller
/// proves it with [`fresh_status`] and the person compares its fingerprint (Q12).
pub(crate) async fn named_key(t: &dyn NodeTransport, endpoint: &str) -> Result<NodeAddr, String> {
    if super::node_addr::endpoint_canonical(endpoint, false).as_deref() != Ok(endpoint) {
        return Err(say::ADDRESS.into());
    }
    let reply = t
        .send(NodeRequest {
            endpoint: endpoint.to_string(),
            method: "GET",
            path: "/status".into(),
            query: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
            own: true,
        })
        .await?;
    if reply.status != 200 || reply.body.len() > MAX_STATUS_BYTES {
        return Err(StatusFault::NotOk(reply.status).to_string());
    }
    let shown: serde_json::Value = serde_json::from_slice(&reply.body).map_err(|_| say::NOT_A_BOX)?;
    let key = shown.get("node").and_then(|v| v.as_str()).and_then(lower_hex::<32>).ok_or(say::NOT_A_BOX)?;
    Ok(NodeAddr { key: hex::encode(key), endpoint: endpoint.to_string() })
}

/// Claim `node` with its setup token, under exactly the key the person compared: a status
/// that key signs over our challenge first, then the claim, which carries only a proof
/// of the token bound to this node key and this device (F4).
pub(crate) async fn claim_key(t: &dyn NodeTransport, device: &NativeKeypair, node: &NodeAddr, token_hex: &str, roster: &Roster) -> Result<(), String> {
    let mut token = zeroize::Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(token_hex, &mut token[..]).map_err(|_| "That setup token isn't valid")?;
    let key = node.key_bytes().ok_or("The storage box's key is not valid")?;
    fresh_status(t, node, true).await?;
    let proof = hbp_auth::claim_proof(&token, &key, &device.peer_id(), &roster.master);
    let body = serde_json::to_vec(&serde_json::json!({ "proof": hex::encode(proof), "roster": roster })).map_err(|e| e.to_string())?;
    let reply = admin_request(t, device, &hbp_auth::personal_scope(&roster.master), node, "POST", "/admin/claim", body).await?;
    if reply.status != 200 {
        return Err(refused(&reply));
    }
    Ok(())
}

/// Claim a fresh node, trusting the key it names (tests; the app claims only a compared
/// key, `node_connect`).
#[cfg(test)]
pub(crate) async fn claim(
    t: &dyn NodeTransport,
    device: &NativeKeypair,
    endpoint: &str,
    token_hex: &str,
    roster: &Roster,
) -> Result<NodeAddr, String> {
    let node = named_key(t, endpoint).await?;
    claim_key(t, device, &node, token_hex, roster).await?;
    Ok(node)
}

/// What a claimed node answers this device's read of its roster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Serves {
    /// It serves our own roster to this device: our identity's node.
    Us,
    /// It says our identity holds it and its roster does not count this device.
    NotThisDevice,
    /// Another identity's, or no reason we act on.
    NotUs,
}

/// Whether `node` already serves `master`'s roster to this device's pass: the node judged
/// the request by the roster it holds, so a yes means it is our identity's node. The pass
/// names our identity only as its scope's hash, which another identity's node refuses first.
pub(crate) async fn serves_us(t: &dyn NodeTransport, device: &NativeKeypair, master: &str, node: &NodeAddr) -> Result<Serves, String> {
    let reply = admin_request(t, device, &hbp_auth::personal_scope(master), node, "GET", "/admin/roster", Vec::new()).await?;
    let not_counted = || serde_json::from_slice::<serde_json::Value>(&reply.body).is_ok_and(|v| v["error"] == "not_counted");
    match reply.status {
        200 if reply.body.len() <= MAX_ROSTER_BYTES => {
            let ours = serde_json::from_slice::<Roster>(&reply.body).is_ok_and(|r| r.master == master);
            Ok(if ours { Serves::Us } else { Serves::NotUs })
        }
        403 if not_counted() => Ok(Serves::NotThisDevice),
        401 | 403 => Ok(Serves::NotUs),
        _ => Err(refused(&reply)),
    }
}

/// Show a claimed node of ours the statements that make this device counted, and no others,
/// for `node_connect::connect` alone: `false` when the node refuses them, or when the roster
/// we hold does not count this device (nothing is sent then).
pub(crate) async fn show_device(t: &dyn NodeTransport, device: &NativeKeypair, node: &NodeAddr, roster: &Roster) -> Result<bool, String> {
    let Some(shown) = roster.placing_subset(&device.peer_id()) else { return Ok(false) };
    let reply = post_roster(t, device, node, &shown).await?;
    match reply.status {
        200 => Ok(true),
        401 | 403 => Ok(false),
        _ => Err(refused(&reply)),
    }
}

async fn post_roster(t: &dyn NodeTransport, device: &NativeKeypair, node: &NodeAddr, roster: &Roster) -> Result<NodeReply, String> {
    let body = serde_json::to_vec(roster).map_err(|e| e.to_string())?;
    if body.len() > MAX_ROSTER_BYTES {
        return Err(say::DEVICES.into());
    }
    admin_request(t, device, &hbp_auth::personal_scope(&roster.master), node, "POST", "/admin/roster", body).await
}

/// Push our roster to one node; the node's digest after its merge.
pub(crate) async fn push_roster(t: &dyn NodeTransport, device: &NativeKeypair, node: &NodeAddr, roster: &Roster) -> Result<String, String> {
    let reply = post_roster(t, device, node, roster).await?;
    if reply.status != 200 {
        return Err(refused(&reply));
    }
    let v: serde_json::Value = serde_json::from_slice(&reply.body).map_err(|_| "The storage box's answer can't be read")?;
    v.get("digest").and_then(|d| d.as_str()).map(str::to_string).ok_or_else(|| "The storage box sent no digest".into())
}

/// The roster our node holds, at most once per node per [`PULL_EVERY_MS`] (N8).
pub(crate) async fn pull_roster(t: &dyn NodeTransport, device: &NativeKeypair, master: &str, node: &NodeAddr) -> Result<Option<Roster>, String> {
    static PULLED: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    let now = local_ms();
    {
        let mut pulled = PULLED.get_or_init(Default::default).lock().map_err(|_| "pull lock")?;
        let k = format!("{}|{}", device.peer_id(), target_key(node));
        if pulled.get(&k).is_some_and(|at| now.saturating_sub(*at) < PULL_EVERY_MS) {
            return Ok(None);
        }
        pulled.insert(k, now);
    }
    let reply = admin_request(t, device, &hbp_auth::personal_scope(master), node, "GET", "/admin/roster", Vec::new()).await?;
    if reply.status != 200 {
        return Err(refused(&reply));
    }
    if reply.body.len() > MAX_ROSTER_BYTES {
        return Err("The storage box's roster is over the size we read".into());
    }
    serde_json::from_slice(&reply.body).map(Some).map_err(|_| "The storage box's roster can't be read".into())
}

/// A roster our node served, merged as an own-roster carry with no transport sender
/// (N8): nobody's news is attributed to it and it starts no first sight, so its
/// pending joins are left out (they wait on what our own devices showed us).
pub(crate) async fn ingest_node_served(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_master: &str,
    local_device: &str,
    served: Roster,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    if served.master != local_master {
        return false;
    }
    let served = Roster { pendings: Vec::new(), ..served };
    super::roster_book::ingest(event_tx, ws_cmd_tx, local_master, local_device, "", Some(served), db_path, db_passphrase)
        .await
        .changed
}

// -- The pusher (A3) --

/// One node a push is due to: our current node when it lacks our roster, or a node we
/// used within 30 days that lacks one of our removals (F4), while a device that named it
/// still counts and its tries for the day are not spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PushTarget {
    pub node: NodeAddr,
    pub current: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PushPlan {
    pub roster: Roster,
    pub digest: String,
    /// Sorted, comma-joined devices our roster's authority removed.
    pub removed: String,
    pub targets: Vec<PushTarget>,
}

fn removed_set(s: &str) -> BTreeSet<&str> {
    s.split(',').filter(|d| !d.is_empty()).collect()
}

/// What this device should push now. Only a device our roster counts pushes (any
/// other is refused by the node anyway); every counted device runs this, so a removal
/// reaches the node from whichever survives. An old node only a since-removed device
/// named is no target: F4 is for the real node, and the removed device's own box would
/// learn our roster and our devices' addresses for a month.
pub(crate) fn push_plan(store: &MessageStore, local_master: &str, local_device: &str, now_ms: i64) -> Option<PushPlan> {
    if !node_offer::counted_for(store, local_master, local_device) {
        return None;
    }
    let roster = super::roster_book::load(store, local_master)?;
    let authority = roster.authority();
    let digest = roster.digest();
    let removed = authority.removed.keys().cloned().collect::<Vec<_>>().join(",");
    let current = node_offer::own_effective(store, local_master, node_offer::KIND_NODE).and_then(|s| match s.body {
        node_offer::OwnBody::Node { endpoint, key, removed: false } => Some((NodeAddr { key, endpoint }, s.by)),
        _ => None,
    });
    if let Some((node, by)) = &current {
        let _ = store.node_seen_note(&node.endpoint, &node.key, by, now_ms, now_ms);
    }
    let held = removed_set(&removed);
    let targets = store
        .node_seen_list(now_ms)
        .into_iter()
        .filter_map(|row| {
            let node = NodeAddr { key: row.key.clone(), endpoint: row.endpoint.clone() };
            let is_current = current.as_ref().is_some_and(|(c, _)| *c == node);
            let due = if is_current {
                row.pushed_digest != digest
            } else {
                !held.is_subset(&removed_set(&row.pushed_removed))
                    && row.signers.iter().any(|by| node_offer::counted_for(store, local_master, by))
                    && old_node_tries_left(&row, now_ms)
            };
            (due && node.key_bytes().is_some()).then_some(PushTarget { node, current: is_current })
        })
        .collect();
    Some(PushPlan { roster, digest, removed, targets })
}

fn old_node_tries_left(row: &crate::storage::messages::node_store::SeenNode, now_ms: i64) -> bool {
    let window_over = now_ms.saturating_sub(row.tries_from) >= DAY_MS || now_ms < row.tries_from;
    window_over || row.tries < OLD_NODE_TRIES_PER_DAY
}

/// Per (device, node): the roster revision last tried, when to try again, the wait.
type Retries = Mutex<HashMap<String, (u64, i64, i64)>>;

fn retries() -> &'static Retries {
    static RETRIES: OnceLock<Retries> = OnceLock::new();
    RETRIES.get_or_init(Default::default)
}

/// Whether to try `k` now: at once when our roster moved since the last try, else
/// after the backoff.
fn may_try(k: &str, revision: u64, now: i64) -> bool {
    retries().lock().is_ok_and(|r| r.get(k).is_none_or(|(rev, next, _)| *rev != revision || now >= *next))
}

fn tried(k: &str, revision: u64, now: i64, ok: bool) {
    if let Ok(mut r) = retries().lock() {
        if ok {
            r.remove(k);
            return;
        }
        let wait = r.get(k).map_or(RETRY_FIRST_MS, |(_, _, w)| w.saturating_mul(2).min(RETRY_MAX_MS));
        r.insert(k.to_string(), (revision, now.saturating_add(wait), wait));
    }
}

/// A node told us (`Hbp-Roster`) that it holds another roster than ours: push to it on
/// the next tick, whatever the backoff (S4 calls this from every authenticated answer).
#[allow(dead_code)] // S4
pub(crate) fn note_node_digest(local_device: &str, node: &NodeAddr, node_digest: &str, ours: &str) {
    if node_digest != ours
        && let Ok(mut r) = retries().lock()
    {
        r.remove(&format!("{local_device}|{}", target_key(node)));
    }
}

/// One pass of the pusher: every due node, our current one pulled from too when its
/// merge holds more than ours. Returns how many pushes the nodes confirmed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_pusher(
    t: &dyn NodeTransport,
    device: &NativeKeypair,
    local_master: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    db_path: &str,
    db_passphrase: &str,
) -> usize {
    let local_device = device.peer_id();
    let now = local_ms();
    let revision = super::roster_book::revision(local_master);
    let moved = NODES_MOVED.load(Ordering::SeqCst);
    let Some(plan) = MessageStore::lease(db_path, db_passphrase).ok().and_then(|s| {
        let plan = push_plan(&s, local_master, &local_device, now);
        // No node of ours and none used: nothing becomes due until a node setting lands
        // or the roster moves (`idle`).
        if plan.is_none() || s.node_seen_list(now).is_empty() {
            note_idle(&local_device, revision, moved, now);
        }
        plan
    }) else {
        return 0;
    };
    let mut confirmed = 0;
    for target in plan.targets {
        let k = format!("{local_device}|{}", target_key(&target.node));
        if !may_try(&k, revision, now) {
            continue;
        }
        if !target.current
            && let Ok(store) = MessageStore::lease(db_path, db_passphrase)
        {
            let _ = store.node_seen_tried(&target.node.endpoint, &target.node.key, now, DAY_MS);
        }
        match push_roster(t, device, &target.node, &plan.roster).await {
            Ok(node_digest) => {
                tried(&k, revision, now, true);
                confirmed += 1;
                if let Some(id) = target.node.node_id() {
                    super::blob_place::note_roster_pushed(&id);
                }
                if let Ok(store) = MessageStore::lease(db_path, db_passphrase) {
                    let _ = store.node_seen_pushed(&target.node.endpoint, &target.node.key, &plan.digest, &plan.removed);
                }
                // The node's merge holds statements we lack (a sibling's removal we missed).
                if target.current
                    && node_digest != plan.digest
                    && let Ok(Some(served)) = pull_roster(t, device, local_master, &target.node).await
                {
                    ingest_node_served(event_tx, ws_cmd_tx, local_master, &local_device, served, db_path, db_passphrase).await;
                }
            }
            Err(why) => {
                tried(&k, revision, now, false);
                hollow_log!("[HOLLOW-NODE] A roster push to a storage node failed: {why}");
            }
        }
    }
    confirmed
}

/// Bumped whenever one of our own node settings lands (`node_offer::ingest_own`): the
/// only way a pusher with no node gets one.
static NODES_MOVED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn nodes_moved() {
    NODES_MOVED.fetch_add(1, Ordering::SeqCst);
}

/// An idle pusher still reads the store this often, whatever moved.
const IDLE_RECHECK_MS: i64 = 10 * 60 * 1000;

/// Per local device: the (roster revision, node setting count, when) its last pass found
/// nothing to do at. Local devices only, so it stays a handful.
type IdleBook = Mutex<HashMap<String, (u64, u64, i64)>>;

fn idle_at() -> &'static IdleBook {
    static IDLE: OnceLock<IdleBook> = OnceLock::new();
    IDLE.get_or_init(Default::default)
}

fn note_idle(local_device: &str, revision: u64, moved: u64, now: i64) {
    if let Ok(mut i) = idle_at().lock() {
        i.insert(local_device.to_string(), (revision, moved, now));
    }
}

/// Whether the pusher may skip its store lease: its last pass, under ten minutes ago,
/// found no node, and neither our roster nor our node settings moved since.
fn idle(local_device: &str, revision: u64, now: i64) -> bool {
    let moved = NODES_MOVED.load(Ordering::SeqCst);
    idle_at().lock().is_ok_and(|i| {
        i.get(local_device).is_some_and(|(r, m, at)| *r == revision && *m == moved && (0..IDLE_RECHECK_MS).contains(&now.saturating_sub(*at)))
    })
}

fn running() -> &'static Mutex<HashSet<String>> {
    static RUNNING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    RUNNING.get_or_init(Default::default)
}

/// The event loop's timer: start one pusher pass in the background unless one of this
/// device's runs, so the loop never waits on a node. Nothing runs without a transport.
pub(crate) fn tick(
    device: &NativeKeypair,
    local_master: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    db_path: &str,
    db_passphrase: &str,
) {
    // Our own files to our node (S7): the first tick starts this device's placer.
    super::blob_place::tick(device, local_master, event_tx, db_path, db_passphrase);
    let Some(t) = transport() else { return };
    let me = device.peer_id();
    if idle(&me, super::roster_book::revision(local_master), local_ms()) {
        return;
    }
    if !running().lock().is_ok_and(|mut r| r.insert(me.clone())) {
        return;
    }
    let (device, master, event_tx, ws_cmd_tx) = (device.clone(), local_master.to_string(), event_tx.clone(), ws_cmd_tx.clone());
    let (db_path, db_passphrase) = (db_path.to_string(), db_passphrase.to_string());
    tokio::spawn(async move {
        run_pusher(&*t, &device, &master, &event_tx, &ws_cmd_tx, &db_path, &db_passphrase).await;
        if let Ok(mut r) = running().lock() {
            r.remove(&me);
        }
    });
}

#[cfg(test)]
#[path = "storage_nodes_tests.rs"]
pub(crate) mod tests;
