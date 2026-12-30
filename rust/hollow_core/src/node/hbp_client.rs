//! The HBP client (STORAGE_NODES_PLAN.md section 5, track S4): HTTPS to a storage node
//! (hollow-blobd). Reads verify every chunk against the blob's index before a byte reaches
//! the caller, and fall over to the next source at the first wrong one; writes carry this
//! device's pass (`storage_nodes::write_headers`). A friend's node is reached only at
//! public addresses, resolved once and pinned; redirects are never followed; every answer
//! is bounded in time and size. Errors name no endpoint, key or blob id: they reach
//! `hollow_log!` (source scan `logs_name_no_blob_id_pass_or_endpoint`).

// S5 (send side), S6 (fetch ladder) and S7 (placement) are the callers; until they land
// only the pusher and the tests reach most of this (on Windows the real-node tests, which
// reach the rest, do not build).
#![cfg_attr(any(not(test), not(unix)), allow(dead_code))]

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use sha2::{Digest, Sha256};

use super::blob::{self, BlobError, BlobId, BlobIndex, BlobKey, BlobOpener, Fault, Geometry, NoncePrefix, Span, CHUNK_CIPHER, CHUNK_PLAIN};
use super::hbp_auth;
use super::node_addr;
use super::node_offer::NodeAddr;
use super::storage_nodes::{self, FreshStatus, NodeFuture, NodeReply, NodeRequest, NodeTransport, StatusFault};
use crate::identity::native_identity::NativeKeypair;
use crate::identity::roster::MAX_ROSTER_BYTES;

/// The node's single-PUT ceiling (hollow-blobd `SINGLE_PUT_MAX`); a node may say less.
pub(crate) const SINGLE_PUT_MAX: u64 = 95 * 1024 * 1024;
/// The largest part this client buffers; the node's parts are 16 whole chunks.
const MAX_PART: u64 = 64 * CHUNK_CIPHER;
/// An error or JSON answer is read up to this.
const MAX_SMALL_BODY: usize = 16 * 1024;
/// A /status body is read up to this (the node's is about 1 KiB).
const MAX_STATUS_BODY: usize = 64 * 1024;
/// An admin answer through [`NodeTransport`] (a served roster at most).
const MAX_ADMIN_BODY: usize = MAX_ROSTER_BYTES + 64 * 1024;
/// A node name's judged addresses are used this long before it is looked up again.
const PIN_TTL: Duration = Duration::from_secs(10 * 60);
/// Addresses kept from one lookup.
const MAX_ADDRS: usize = 16;
/// Sources one read tries.
pub(crate) const MAX_SOURCES: usize = 8;
/// Upload bodies are read from their source in pieces of this.
const PIECE: u64 = 1024 * 1024;
/// Nodes remembered in the RAM books (health, changed keys); only nodes we target.
const BOOK_CAP: usize = 256;
/// Why a friend's node was refused when its name resolves into a home network (private,
/// CGNAT, link-local, loopback): the friend's card and the owner's link say so honestly.
pub(crate) const HOME: &str = "home";

/// Time limits; [`Timeouts::default`] in production.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timeouts {
    /// Name lookup, then TCP and TLS.
    pub connect: Duration,
    /// Status, HEAD, index, admin and every other small answer, from start to last byte;
    /// also how long a range read waits for its answer's head.
    pub small: Duration,
    /// A body read that moves nothing this long is stalled.
    pub idle: Duration,
    /// Bulk transfers end within `bulk_base` plus their length at `bulk_floor_bps`, the
    /// rate floor the node itself keeps for bodies; each chunk of a read must verify
    /// within `idle` plus its length at that floor after the one before.
    pub bulk_base: Duration,
    pub bulk_floor_bps: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            connect: Duration::from_secs(10),
            small: Duration::from_secs(20),
            idle: Duration::from_secs(30),
            bulk_base: Duration::from_secs(60),
            bulk_floor_bps: 64 * 1024,
        }
    }
}

impl Timeouts {
    fn bulk(&self, bytes: u64) -> Duration {
        self.bulk_base.saturating_add(Duration::from_secs(bytes / self.bulk_floor_bps.max(1)))
    }

    /// How long one chunk of `bytes` may take to arrive.
    fn chunk(&self, bytes: u64) -> Duration {
        self.idle.saturating_add(Duration::from_millis(bytes.saturating_mul(1000) / self.bulk_floor_bps.max(1)))
    }
}

// ── errors ──────────────────────────────────────────────────────────────────

/// Why a node request failed, in the kinds a caller acts on. Display names no endpoint,
/// key or blob id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HbpError {
    /// Not an address this client may contact (a friend's node on a private network, an
    /// endpoint not in canonical form), or the node answered with a redirect. Nothing
    /// further is sent there.
    Refused(&'static str),
    /// Name lookup, connect, TLS or a timeout: the node did not answer.
    Unreachable(&'static str),
    /// The node does not hold the blob (never had it, evicted, deleted): an honest "gone".
    Gone,
    /// The node served bytes that are not the blob's ([`Fault::Source`]): try another source.
    WrongBytes(BlobError),
    /// The blob reference itself is wrong ([`Fault::Ref`]): every source fails alike, so
    /// the caller strips it; no fall-over, no mark against the node.
    BadRef(BlobError),
    /// A /status not signed by the key we hold over our own challenge.
    BadStatus,
    /// The endpoint now answers for another node key than the one we trusted (Q12):
    /// refused for everything until the person trusts the new key.
    KeyChanged,
    /// The node refused a write: its HTTP status and error code.
    Denied { status: u16, code: String },
    /// An answer outside the protocol (oversize, a missing or doubled header, bad JSON).
    BadAnswer(&'static str),
    /// Our own side: the caller's sink or source, the RNG, signing.
    Local(String),
}

/// What a person reads when their box can't be reached or refuses, in the connect dialog and
/// in Settings: what happened and what to do. The technical word goes to the log
/// ([`HbpError::kind`]). `storage_box_words_test` reads every line here.
pub(crate) mod say {
    pub(crate) const SILENT: &str = "The storage box didn't answer. Check that it's running and that the address is right.";
    pub(crate) const SLOW: &str = "The storage box didn't answer in time. Check that it's running and that its port is open.";
    pub(crate) const NO_NAME: &str = "Hollow couldn't look up the box's address. Check the spelling and your internet connection.";
    pub(crate) const ADDRESS: &str = "That isn't a storage box address. Check it for typos.";
    pub(crate) const ELSEWHERE: &str = "That address points somewhere else. Enter the one the storage box itself answers at.";
    pub(crate) const HOME: &str = "This storage box is on a home network, so Hollow can't connect to it from here.";
    pub(crate) const NOT_A_BOX: &str = "Something answered at that address, but it isn't a storage box. Check the address and the port.";
    pub(crate) const BEHIND: &str = "The address works, but the storage box behind it doesn't answer. Check that it's running.";
    pub(crate) const UNPROVEN: &str = "The box at this address couldn't prove which box it is. Check the address, then try again.";
    pub(crate) const NEW_KEY: &str = "The box at this address has a different key now. Compare its fingerprint again.";
    pub(crate) const TOKEN: &str = "The box didn't accept that setup token. Copy it again as hollow-blobd printed it.";
    pub(crate) const TAKEN: &str = "Someone connected this storage box in the meantime. Enter its address again to check.";
    pub(crate) const BUSY: &str = "The storage box had too many tries and takes no more for now. Try again in an hour.";
    pub(crate) const SOON: &str = "The storage box was asked too often. Try again in a minute.";
    pub(crate) const TODAY: &str = "The storage box has reached its limit for today. Try again tomorrow.";
    pub(crate) const TROUBLE: &str = "The storage box has a problem of its own. Restart it, then try again.";
    pub(crate) const REFUSED: &str = "The storage box refused the request. Update Hollow and the box, then try again.";
    pub(crate) const DEVICES: &str = "The storage box can't take a device list this long. Remove devices you no longer use.";
    pub(crate) const NOT_YET: &str = "Hollow isn't ready to connect a storage box yet. Try again in a moment.";
    pub(crate) const NONE_SET: &str = "No storage box is connected.";
}

impl std::fmt::Display for HbpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HbpError::Refused("address") => f.write_str(say::ADDRESS),
            HbpError::Refused("redirect") => f.write_str(say::ELSEWHERE),
            HbpError::Refused(HOME) => f.write_str(say::HOME),
            HbpError::Refused(_) => f.write_str("Hollow didn't contact the storage box"),
            HbpError::Unreachable("timeout") => f.write_str(say::SLOW),
            HbpError::Unreachable("name") => f.write_str(say::NO_NAME),
            HbpError::Unreachable(_) => f.write_str(say::SILENT),
            HbpError::Gone => f.write_str("The storage box does not hold this file"),
            HbpError::WrongBytes(e) => write!(f, "The storage box served wrong bytes ({e:?})"),
            HbpError::BadRef(e) => write!(f, "The file's storage reference is wrong ({e:?})"),
            HbpError::BadStatus => f.write_str(say::UNPROVEN),
            HbpError::KeyChanged => f.write_str(say::NEW_KEY),
            HbpError::Denied { .. } => f.write_str(say::REFUSED),
            HbpError::BadAnswer(_) => f.write_str(say::NOT_A_BOX),
            HbpError::Local(why) => write!(f, "The storage transfer failed here ({why})"),
        }
    }
}

impl HbpError {
    /// The kind alone, for a log line: never an endpoint, key or error text.
    pub(crate) fn kind(&self) -> String {
        match self {
            HbpError::Refused(why) => format!("refused ({why})"),
            HbpError::Unreachable(why) => format!("unreachable ({why})"),
            HbpError::Gone => "gone".into(),
            HbpError::WrongBytes(_) => "wrong bytes".into(),
            HbpError::BadRef(_) => "bad ref".into(),
            HbpError::BadStatus => "bad status".into(),
            HbpError::KeyChanged => "key changed".into(),
            HbpError::Denied { status, .. } => format!("denied {status}"),
            HbpError::BadAnswer(why) => format!("bad answer ({why})"),
            HbpError::Local(_) => "local".into(),
        }
    }

    /// Whether a read should go on to the next source.
    pub(crate) fn next_source(&self) -> bool {
        !matches!(self, HbpError::BadRef(_) | HbpError::Local(_))
    }

    /// The node no longer takes this device's writes: its roster removed the device, or
    /// the node was released. Mint nothing new for it; the pusher carries the roster.
    pub(crate) fn revoked(&self) -> bool {
        matches!(self, HbpError::Denied { status: 403, code } if matches!(code.as_str(), "not_counted" | "unclaimed" | "wrong_scope"))
    }

    fn from_blob(e: BlobError) -> HbpError {
        match e.fault() {
            Fault::Source => HbpError::WrongBytes(e),
            Fault::Ref => HbpError::BadRef(e),
            Fault::Local => HbpError::Local(format!("{e:?}")),
        }
    }
}

/// Why a node read as not answering, for the log (S9 ISSUE A had no trace of it).
fn status_failed(e: &HbpError) {
    let why = e.kind();
    hollow_log!("[HOLLOW-NODE] A storage node status failed: {why}");
}

/// The words a person reads for a failed request; its kind goes to the log.
fn request_failed(e: HbpError) -> String {
    let why = e.kind();
    hollow_log!("[HOLLOW-NODE] A storage node request failed: {why}");
    e.to_string()
}

fn transport_err(e: reqwest::Error) -> HbpError {
    // reqwest's own Display names the URL: only the kind leaves here, and storage files
    // never bind a reqwest error to a name a log line may format.
    if e.is_timeout() {
        HbpError::Unreachable("timeout")
    } else if e.is_redirect() {
        HbpError::Refused("redirect")
    } else if e.is_connect() {
        HbpError::Unreachable("connect")
    } else {
        HbpError::Unreachable("transport")
    }
}

/// The node's error code from a JSON error body, in its own alphabet or `?`.
pub(crate) fn error_code(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|c| c.as_str()).map(str::to_string))
        .filter(|c| !c.is_empty() && c.len() <= 32 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .unwrap_or_else(|| "?".into())
}

// ── targets, writers, sources ───────────────────────────────────────────────

/// A node and whose it is: a friend's node is reached at public addresses only (Q7); our
/// own may live on the home network. Debug names no endpoint or key.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NodeTarget {
    pub addr: NodeAddr,
    pub own: bool,
}

impl std::fmt::Debug for NodeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NodeTarget(.., own: {})", self.own)
    }
}

impl NodeTarget {
    fn book_key(&self) -> String {
        format!("{}|{}", self.addr.endpoint, self.addr.key)
    }
}

/// Who writes: this device, its identity (the pass scope), and the roster digest it holds,
/// so a node that answers with another (`Hbp-Roster`) gets our roster pushed at once.
pub(crate) struct Writer {
    pub device: NativeKeypair,
    pub master: String,
    pub roster_digest: Option<String>,
}

/// A blob's ciphertext, read by offset (an upload, a part, a resend after a refusal).
pub(crate) trait CipherSource: Send + Sync {
    fn len(&self) -> u64;
    /// Fills `buf` from `offset`; a short source is an error.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), String>;
}

impl CipherSource for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
        let at = usize::try_from(offset).map_err(|_| "offset")?;
        let piece = self.get(at..at.saturating_add(buf.len())).filter(|p| p.len() == buf.len()).ok_or("short source")?;
        buf.copy_from_slice(piece);
        Ok(())
    }
}

/// What a reader needs of a blob reference (S5 builds it from a bound `BlobRef`).
pub(crate) struct BlobMaterial {
    pub id: BlobId,
    pub key: BlobKey,
    pub prefix: NoncePrefix,
    /// The true plaintext size the post committed to.
    pub size: u64,
}

/// A stored upload: new on this node, or one it already held (this device joined it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stored {
    New,
    Held,
}

/// What [`HbpClient::upload`] placed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Uploaded {
    pub id: BlobId,
    pub stored: Stored,
    pub idx_len: usize,
}

/// A multipart upload in flight, as the node opened it; the caller may keep it to resume.
/// Debug names no upload id.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Multipart {
    pub upload: String,
    pub part_size: u64,
    pub parts: u64,
}

impl std::fmt::Debug for Multipart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Multipart(.., part_size: {}, parts: {})", self.part_size, self.parts)
    }
}

type ObsFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What an upload tells its owner and asks of it (S7's placer; [`NoObserver`] elsewhere).
pub(crate) trait UploadObserver: Send + Sync {
    /// A multipart upload was opened: awaited before its first part, so the resume point
    /// is saved first. An error aborts the upload on the node.
    fn started<'a>(&'a self, _mp: &'a Multipart) -> ObsFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// Part `n` (`bytes` long) was verified by the node.
    fn part_done(&self, _n: u64, _bytes: u64) {}
    /// Body bytes handed to the network so far in this request.
    fn sent(&self, _bytes: u64) {}
    /// Asked before every piece of a body and before every internal retry (C4).
    fn cancelled(&self) -> bool {
        false
    }
    /// Awaited before `n` body bytes go out (the call throttle).
    fn pace(&self, _n: u64) -> ObsFuture<'_, ()> {
        Box::pin(async {})
    }
    /// Awaited before a body's request opens (a part, or a single PUT's every try).
    fn before_body(&self) -> ObsFuture<'_, ()> {
        Box::pin(async {})
    }
    /// Awaited after a body of `bytes` landed (a part, or a single PUT), before anything
    /// else is sent.
    fn between_bodies(&self, _bytes: u64) -> ObsFuture<'_, ()> {
        Box::pin(async {})
    }
    /// Bytes a body is read and paced in.
    fn piece_size(&self) -> u64 {
        PIECE
    }
}

/// Nothing watches: every write before S7, and the tests.
pub(crate) struct NoObserver;

impl UploadObserver for NoObserver {}

const CANCELLED: &str = "cancelled";

/// What a read that found no good source tried.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReadFailure {
    /// One verdict per source tried, in order.
    pub tried: Vec<HbpError>,
    /// Plaintext bytes handed to the sink before the failure, every one verified.
    pub delivered: u64,
}

impl ReadFailure {
    /// Every source tried said it holds nothing.
    pub(crate) fn gone_everywhere(&self) -> bool {
        !self.tried.is_empty() && self.tried.iter().all(|e| *e == HbpError::Gone)
    }

    /// The reference is wrong whatever the source: strip it (plan 4.2 phase 1 rules).
    pub(crate) fn bad_ref(&self) -> bool {
        self.tried.iter().any(|e| matches!(e, HbpError::BadRef(_)))
    }
}

// ── health (RAM; what S8 shows) ─────────────────────────────────────────────

/// What this client last saw of a node, as plain data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NodeHealth {
    /// A /status the held key signed over our own challenge.
    pub answers: bool,
    /// The node said it takes writes.
    pub accepting: bool,
    /// Every probed blob is there at its length; `None` when nothing was probed.
    pub holds: Option<bool>,
    /// A signed status or a verified chunk came from it.
    pub reachable: bool,
    /// The endpoint answers for another key than the one we trusted.
    pub key_changed: bool,
    /// It answered our last /status with a refusal; no answer, or a proxy's word that the
    /// node behind it is down (5xx), is none.
    pub refused: bool,
    /// The /status asks in a row it left without an answer ([`silent`]).
    pub unanswered: u32,
    /// Local ms of the last time it did what was asked of it ([`note_worked`]); 0 = never.
    pub worked_ms: i64,
    /// Local ms of the last change.
    pub at_ms: i64,
}

fn book_insert<V>(book: &mut HashMap<String, (V, i64)>, k: String, v: V, at: i64) {
    if book.len() >= BOOK_CAP
        && !book.contains_key(&k)
        && let Some(oldest) = book.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone())
    {
        book.remove(&oldest);
    }
    book.insert(k, (v, at));
}

fn health_book() -> &'static Mutex<HashMap<String, (NodeHealth, i64)>> {
    static BOOK: OnceLock<Mutex<HashMap<String, (NodeHealth, i64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

fn note_health(target: &NodeTarget, f: impl FnOnce(&mut NodeHealth)) {
    let now = super::types::now_ms();
    if let Ok(mut book) = health_book().lock() {
        let mut h = book.get(&target.book_key()).map(|(h, _)| h.clone()).unwrap_or_default();
        f(&mut h);
        h.at_ms = now;
        book_insert(&mut book, target.book_key(), h, now);
    }
}

/// What this client last saw of `target`.
pub(crate) fn health(target: &NodeTarget) -> Option<NodeHealth> {
    health_book().lock().ok()?.get(&target.book_key()).map(|(h, _)| h.clone())
}

/// The asks in a row without an answer that make a node silent. One alone may be a slow
/// answer, a connection it closed while idle, or this device changing networks.
pub(crate) const SILENT_ASKS: u32 = 2;

/// Whether `target` is silent: its last [`SILENT_ASKS`] status asks got no answer, however
/// young the last status is, and nothing it did for us came after them.
pub(crate) fn silent(target: &NodeTarget) -> bool {
    health(target).is_some_and(|h| h.unanswered >= SILENT_ASKS)
}

/// A /status ask `target` did not answer.
pub(crate) fn note_unanswered(target: &NodeTarget) {
    note_health(target, |h| {
        h.answers = false;
        h.reachable = false;
        h.refused = false;
        h.unanswered = h.unanswered.saturating_add(1);
    });
}

/// `target` answered a /status ask with a refusal.
fn note_refused(target: &NodeTarget) {
    note_health(target, |h| {
        h.answers = false;
        h.refused = true;
        h.unanswered = 0;
    });
}

/// `target` did what was asked of it: signed a status, took a write, served a right byte.
/// Whatever an earlier ask made of it is over.
pub(crate) fn note_worked(target: &NodeTarget) {
    note_health(target, |h| {
        if h.key_changed {
            return;
        }
        h.answers = true;
        h.reachable = true;
        h.refused = false;
        h.unanswered = 0;
        h.worked_ms = super::types::now_ms();
    });
}

/// Whether `target` answered and refused us, or answers for another key: asking again changes
/// nothing by itself. A node that did not answer at all is not that.
pub(crate) fn turned_away(target: &NodeTarget) -> bool {
    key_changed(target) || health(target).is_some_and(|h| h.refused)
}

fn home_book() -> &'static Mutex<HashMap<String, (bool, i64)>> {
    static BOOK: OnceLock<Mutex<HashMap<String, (bool, i64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Whether this device's last lookup of `endpoint`'s name found an address no friend may
/// dial (`None` before one). Split-horizon DNS can answer differently elsewhere, so this
/// only warns: our own node is still dialled there, a friend's never.
pub(crate) fn resolves_home(endpoint: &str) -> Option<bool> {
    home_book().lock().ok()?.get(endpoint).map(|(home, _)| *home)
}

/// Friends cannot reach our own node at `addr`: a home network literal, or a name this
/// device last resolved to such an address (Settings warns, nothing blocks).
pub(crate) fn own_home_network(addr: &NodeAddr) -> bool {
    !super::blob_send::endpoint_public(addr) || resolves_home(&addr.endpoint) == Some(true)
}

fn status_book() -> &'static Mutex<HashMap<String, (serde_json::Value, i64)>> {
    static BOOK: OnceLock<Mutex<HashMap<String, (serde_json::Value, i64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// The body of the newest status `target`'s key signed for us, if it came within `max_age_ms`
/// (local clock): what S7's route reads of quota, limits and budgets.
pub(crate) fn fresh_status_body(target: &NodeTarget, max_age_ms: i64) -> Option<serde_json::Value> {
    let now = super::types::now_ms();
    let book = status_book().lock().ok()?;
    let (body, at) = book.get(&target.book_key())?;
    (now >= *at && now - at < max_age_ms && !key_changed(target)).then(|| body.clone())
}

#[cfg(test)]
pub(crate) fn note_status_for_test(target: &NodeTarget, body: serde_json::Value, at_ms: i64) {
    if let Ok(mut b) = status_book().lock() {
        book_insert(&mut b, target.book_key(), body, at_ms);
    }
}

fn changed_keys() -> &'static Mutex<HashMap<String, ((), i64)>> {
    static BOOK: OnceLock<Mutex<HashMap<String, ((), i64)>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Whether `target`'s endpoint was seen answering for another key than the one it names.
pub(crate) fn key_changed(target: &NodeTarget) -> bool {
    changed_keys().lock().is_ok_and(|b| b.contains_key(&target.book_key()))
}

/// The person compared `target`'s key again and re-trusted it (Settings connect): the
/// mark goes for exactly this (endpoint, key); any other key there stays refused. Its old
/// reading goes too, so Settings reads "Checking" until a status lands, never a "not
/// answering" stamped now with nothing seen (S9 ISSUE A).
pub(crate) fn forget_key_changed(target: &NodeTarget) {
    if let Ok(mut b) = changed_keys().lock() {
        b.remove(&target.book_key());
    }
    if let Ok(mut b) = health_book().lock() {
        b.remove(&target.book_key());
    }
}

#[cfg(test)]
pub(crate) fn mark_key_changed_for_test(target: &NodeTarget) {
    mark_key_changed(target);
}

fn mark_key_changed(target: &NodeTarget) {
    if let Ok(mut b) = changed_keys().lock() {
        book_insert(&mut b, target.book_key(), (), super::types::now_ms());
    }
    note_health(target, |h| {
        h.key_changed = true;
        h.answers = false;
    });
}

// ── name lookup and pinning ─────────────────────────────────────────────────

pub(crate) type LookupFuture<'a> = Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send + 'a>>;

/// Where a node name resolves; the system resolver in production.
pub(crate) trait Lookup: Send + Sync {
    fn lookup<'a>(&'a self, host: &'a str) -> LookupFuture<'a>;
}

#[cfg_attr(test, allow(dead_code))] // tests resolve through their own map
struct SystemLookup;

impl Lookup for SystemLookup {
    fn lookup<'a>(&'a self, host: &'a str) -> LookupFuture<'a> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, 0)).await?.map(|a| a.ip()).collect()) })
    }
}

/// The resolver reqwest gets: it refuses every name, so a connection reaches only the
/// judged addresses pinned for the endpoint's own host.
struct NoLookup;

impl reqwest::dns::Resolve for NoLookup {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("names resolve only through the judged pin".into()) })
    }
}

/// The addresses a node's name may be reached at: for a friend's node, ALL of them
/// public or none (a name that also points into the friend's own network is refused
/// whole, as link previews do), so a rebinding answer gains nothing.
fn judge_addrs(ips: Vec<IpAddr>, friend: bool) -> Result<Vec<IpAddr>, HbpError> {
    if ips.is_empty() {
        return Err(HbpError::Unreachable("name"));
    }
    // Every answer is judged before any is dropped, so a private one past the cap counts.
    if friend && ips.iter().any(|ip| !node_addr::public_ip(*ip)) {
        return Err(HbpError::Refused(HOME));
    }
    let mut kept: Vec<IpAddr> = Vec::new();
    for ip in ips {
        if kept.len() < MAX_ADDRS && !kept.contains(&ip) {
            kept.push(ip);
        }
    }
    Ok(kept)
}

struct Pinned {
    client: reqwest::Client,
    at: Instant,
}

struct Inner {
    lookup: Arc<dyn Lookup>,
    timeouts: Timeouts,
    pins: Mutex<HashMap<(String, bool), Pinned>>,
    test: TestHooks,
}

/// Empty outside tests.
#[derive(Default)]
pub(crate) struct TestHooks {
    /// A root certificate the test node's TLS chains to.
    #[cfg(test)]
    pub root_pem: Vec<u8>,
    /// Judged address -> the loopback address a test node listens on (applied AFTER the
    /// judge, so what is judged is what production would dial).
    #[cfg(test)]
    pub remap: HashMap<IpAddr, IpAddr>,
}

impl TestHooks {
    fn dial(&self, ip: IpAddr) -> IpAddr {
        #[cfg(test)]
        if let Some(to) = self.remap.get(&ip) {
            return *to;
        }
        ip
    }

    fn roots(&self, b: reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder, HbpError> {
        #[cfg(test)]
        if !self.root_pem.is_empty() {
            let root = reqwest::Certificate::from_pem(&self.root_pem).map_err(|_| HbpError::Local("test root".into()))?;
            return Ok(b.add_root_certificate(root));
        }
        Ok(b)
    }
}

/// The HBP client. Cheap to clone; one per process ([`shared`]).
#[derive(Clone)]
pub(crate) struct HbpClient {
    inner: Arc<Inner>,
}

/// The process's client.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn shared() -> HbpClient {
    static CLIENT: OnceLock<HbpClient> = OnceLock::new();
    CLIENT.get_or_init(HbpClient::new).clone()
}

/// Plugs the client into the roster pusher (`storage_nodes`), once, at node start (never
/// under `cfg(test)`: harness nodes reach no node).
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn install() {
    storage_nodes::set_transport(Some(Arc::new(shared())));
}

/// One request as sent: path and query exactly as signed.
struct Req<'a> {
    method: reqwest::Method,
    path: &'a str,
    query: &'a str,
    headers: Vec<(String, String)>,
    body: Option<(reqwest::Body, u64)>,
    /// The whole exchange, last body byte included.
    timeout: Duration,
    /// Until the answer's head; a write's head comes only after its whole body went.
    head: Duration,
}

impl HbpClient {
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn new() -> HbpClient {
        HbpClient::build(Arc::new(SystemLookup), Timeouts::default(), TestHooks::default())
    }

    fn build(lookup: Arc<dyn Lookup>, timeouts: Timeouts, test: TestHooks) -> HbpClient {
        HbpClient { inner: Arc::new(Inner { lookup, timeouts, pins: Mutex::new(HashMap::new()), test }) }
    }

    #[cfg(test)]
    pub(crate) fn for_test(lookup: Arc<dyn Lookup>, timeouts: Timeouts, test: TestHooks) -> HbpClient {
        HbpClient::build(lookup, timeouts, test)
    }

    /// The person compared `target`'s key and connected (Settings): its changed mark
    /// goes and a status it signs for us gives Settings a real reading at once.
    pub(crate) async fn trust_again(&self, target: &NodeTarget) {
        forget_key_changed(target);
        let _ = self.status(target).await;
    }

    /// Drops every pinned lookup, so the next request looks names up again.
    #[cfg(test)]
    pub(crate) fn forget_pins(&self) {
        if let Ok(mut p) = self.inner.pins.lock() {
            p.clear();
        }
    }

    fn timeouts(&self) -> Timeouts {
        self.inner.timeouts
    }

    /// The pinned client for `endpoint`: the endpoint judged in canonical form (a friend's
    /// public only), its name looked up once per [`PIN_TTL`] and every address judged
    /// before any connection; redirects off, no proxy (a proxy would resolve the name
    /// itself, past the judge), HTTPS only.
    async fn client_for(&self, endpoint: &str, own: bool) -> Result<reqwest::Client, HbpError> {
        let friend = !own;
        if node_addr::endpoint_canonical(endpoint, friend).as_deref() != Ok(endpoint) {
            return Err(HbpError::Refused("address"));
        }
        let key = (endpoint.to_string(), own);
        if let Ok(pins) = self.inner.pins.lock()
            && let Some(p) = pins.get(&key)
            && p.at.elapsed() < PIN_TTL
        {
            return Ok(p.client.clone());
        }
        let url = reqwest::Url::parse(endpoint).map_err(|_| HbpError::Refused("address"))?;
        let t = self.timeouts();
        let mut builder = reqwest::Client::builder()
            .user_agent("hollow-hbp/1")
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .http1_only()
            // No client-wide read timeout: its timer runs from the request's start, so it
            // would cut every upload slower than `idle`. Body reads time out per read.
            .connect_timeout(t.connect)
            .pool_idle_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(4)
            .dns_resolver(Arc::new(NoLookup));
        if let Some(host) = url.domain() {
            let ips = tokio::time::timeout(t.connect, self.inner.lookup.lookup(host))
                .await
                .map_err(|_| HbpError::Unreachable("timeout"))?
                .map_err(|_| HbpError::Unreachable("name"))?;
            if !ips.is_empty()
                && let Ok(mut book) = home_book().lock()
            {
                let home = ips.iter().any(|ip| !node_addr::public_ip(*ip));
                book_insert(&mut book, endpoint.to_string(), home, super::types::now_ms());
            }
            let ips = judge_addrs(ips, friend)?;
            let addrs: Vec<SocketAddr> = ips.into_iter().map(|ip| SocketAddr::new(self.inner.test.dial(ip), 0)).collect();
            builder = builder.resolve_to_addrs(host, &addrs);
        }
        let client = self.inner.test.roots(builder)?.build().map_err(|_| HbpError::Local("client".into()))?;
        if let Ok(mut pins) = self.inner.pins.lock() {
            if pins.len() >= BOOK_CAP {
                pins.retain(|_, p| p.at.elapsed() < PIN_TTL);
            }
            if pins.len() >= BOOK_CAP {
                pins.clear();
            }
            pins.insert(key, Pinned { client: client.clone(), at: Instant::now() });
        }
        Ok(client)
    }

    /// Sends one request. A redirect is refused, never followed.
    async fn send(&self, endpoint: &str, own: bool, req: Req<'_>) -> Result<reqwest::Response, HbpError> {
        let client = self.client_for(endpoint, own).await?;
        let mut url = format!("{}{}", endpoint.trim_end_matches('/'), req.path);
        if !req.query.is_empty() {
            url.push('?');
            url.push_str(req.query);
        }
        let url = reqwest::Url::parse(&url).map_err(|_| HbpError::Local("url".into()))?;
        // The signed path and query are what the node reads; a parser that rewrote them
        // would make every signature fail, so refuse here instead.
        if url.path() != format!("{}{}", url_prefix(endpoint), req.path) || url.query().unwrap_or("") != req.query {
            return Err(HbpError::Local("path".into()));
        }
        let mut rb = client.request(req.method, url).timeout(req.timeout);
        for (k, v) in &req.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some((body, len)) = req.body {
            rb = rb.header(reqwest::header::CONTENT_LENGTH, len).body(body);
        }
        let resp = tokio::time::timeout(req.head.min(req.timeout), rb.send())
            .await
            .map_err(|_| HbpError::Unreachable("timeout"))?
            .map_err(transport_err)?;
        if resp.status().is_redirection() {
            return Err(HbpError::Refused("redirect"));
        }
        Ok(resp)
    }

    // ── status ──────────────────────────────────────────────────────────────

    /// GET /status over a fresh challenge, judged against the key `target` names: a
    /// status that key did not sign over our challenge is refused; one signed by another
    /// key the body names marks the node changed (surfaced in [`health`]) and refuses
    /// every later request to it.
    pub(crate) async fn status(&self, target: &NodeTarget) -> Result<FreshStatus, HbpError> {
        if key_changed(target) {
            return Err(HbpError::KeyChanged);
        }
        if target.addr.key_bytes().is_none() {
            return Err(HbpError::BadStatus);
        }
        let challenge = storage_nodes::status_challenge().map_err(|_| HbpError::Local("rng".into()))?;
        let req = storage_nodes::status_request(&target.addr, &challenge, target.own);
        let sent = super::types::now_ms();
        let reply = self
            .send(
                &target.addr.endpoint,
                target.own,
                Req { method: reqwest::Method::GET, path: &req.path, query: &req.query, headers: Vec::new(), body: None, timeout: self.timeouts().small, head: self.timeouts().small },
            )
            .await;
        let reply = match reply {
            Ok(r) => into_reply(r, MAX_STATUS_BODY, self.timeouts().idle).await,
            Err(e) => Err(e),
        };
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                note_unanswered(target);
                status_failed(&e);
                return Err(e);
            }
        };
        match storage_nodes::judge_status(&target.addr, &challenge, sent, super::types::now_ms(), &reply) {
            Ok(fresh) => {
                let accepting = fresh.body.get("accepting").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Ok(mut b) = status_book().lock() {
                    book_insert(&mut b, target.book_key(), fresh.body.clone(), super::types::now_ms());
                }
                note_worked(target);
                note_health(target, |h| h.accepting = accepting);
                Ok(fresh)
            }
            Err(StatusFault::KeyChanged) => {
                mark_key_changed(target);
                Err(HbpError::KeyChanged)
            }
            Err(StatusFault::NotOk(code)) => {
                if code < 500 {
                    note_refused(target);
                } else {
                    note_unanswered(target);
                }
                let e = HbpError::Denied { status: code, code: error_code(&reply.body) };
                status_failed(&e);
                Err(e)
            }
            Err(_) => {
                note_refused(target);
                status_failed(&HbpError::BadStatus);
                Err(HbpError::BadStatus)
            }
        }
    }

    /// A fresh status is held for `target` (one is read when none is): every request to a
    /// node first proves it is still the node we trusted.
    async fn ensure_fresh(&self, target: &NodeTarget) -> Result<(), HbpError> {
        if key_changed(target) {
            return Err(HbpError::KeyChanged);
        }
        if storage_nodes::node_now_s(&target.addr).is_some() {
            return Ok(());
        }
        self.status(target).await.map(|_| ())
    }

    // ── reads (open) ────────────────────────────────────────────────────────

    /// HEAD /b/<id>: the ciphertext length the node holds, or `None` for an honest 404 (or 410,
    /// a later node's word for a blob that was removed).
    pub(crate) async fn head(&self, target: &NodeTarget, id: &BlobId) -> Result<Option<u64>, HbpError> {
        self.ensure_fresh(target).await?;
        let path = format!("/b/{}", id.hex());
        let resp = self
            .send(
                &target.addr.endpoint,
                target.own,
                Req { method: reqwest::Method::HEAD, path: &path, query: "", headers: Vec::new(), body: None, timeout: self.timeouts().small, head: self.timeouts().small },
            )
            .await?;
        match resp.status().as_u16() {
            200 => single_header(&resp, "content-length").and_then(decimal).map(Some).ok_or(HbpError::BadAnswer("length")),
            404 | 410 => Ok(None),
            s => Err(HbpError::Denied { status: s, code: "?".into() }),
        }
    }

    /// The blob's index from `target`, checked (shape, id, size, key commitment) into an
    /// opener; read only up to the larger accepted geometry's index plus one byte.
    pub(crate) async fn open(&self, target: &NodeTarget, m: &BlobMaterial) -> Result<BlobOpener, HbpError> {
        let geos = Geometry::accepted(m.size).map_err(HbpError::from_blob)?;
        let max = geos.iter().map(Geometry::index_len).max().unwrap_or(0) + 1;
        self.ensure_fresh(target).await?;
        let path = format!("/b/{}.idx", m.id.hex());
        let resp = self
            .send(
                &target.addr.endpoint,
                target.own,
                Req { method: reqwest::Method::GET, path: &path, query: "", headers: Vec::new(), body: None, timeout: self.timeouts().small, head: self.timeouts().small },
            )
            .await?;
        match resp.status().as_u16() {
            200 => {}
            404 | 410 => return Err(HbpError::Gone),
            s => return Err(HbpError::Denied { status: s, code: "?".into() }),
        }
        let bytes = match read_bounded(resp, max, self.timeouts().idle).await {
            Ok(b) => b,
            Err(HbpError::BadAnswer(_)) => return Err(HbpError::WrongBytes(BlobError::BadIndexLen)),
            Err(e) => return Err(e),
        };
        let opener = BlobOpener::new(&m.id, &m.key, &m.prefix, m.size, bytes).map_err(HbpError::from_blob)?;
        // Before the first chunk: a card reads the node's state as its download starts.
        note_worked(target);
        Ok(opener)
    }

    /// Reads chunks `from..=span.last` of `span` from one source, each verified against
    /// the index before its plaintext (trimmed to the span) reaches `sink`. On failure:
    /// the chunk that failed (none of it was handed up) and why.
    #[allow(clippy::too_many_arguments)]
    async fn read_chunks(
        &self,
        target: &NodeTarget,
        opener: &BlobOpener,
        id: &BlobId,
        span: &Span,
        from: u32,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
        plain: &mut Sha256,
    ) -> Result<(), (u32, HbpError)> {
        let geo = opener.geometry();
        let t = self.timeouts();
        let cs = u64::from(from) * CHUNK_CIPHER;
        let ce = span.cipher_end;
        let want = ce - cs;
        self.ensure_fresh(target).await.map_err(|e| (from, e))?;
        let path = format!("/b/{}", id.hex());
        let whole = cs == 0 && ce == geo.cipher_len();
        let resp = self
            .send(
                &target.addr.endpoint,
                target.own,
                Req {
                    method: reqwest::Method::GET,
                    path: &path,
                    query: "",
                    headers: vec![("Range".into(), format!("bytes={}-{}", cs, ce - 1))],
                    body: None,
                    timeout: t.bulk(want),
                    head: t.small,
                },
            )
            .await
            .map_err(|e| (from, e))?;
        match resp.status().as_u16() {
            206 => {
                let range = single_header(&resp, "content-range").and_then(parse_content_range);
                if range != Some((cs, ce - 1, geo.cipher_len())) {
                    return Err((from, HbpError::WrongBytes(BlobError::BadCipherLen)));
                }
            }
            // A whole-blob answer stands for a range covering the whole blob only.
            200 if whole => {}
            404 | 410 => return Err((from, HbpError::Gone)),
            416 => return Err((from, HbpError::WrongBytes(BlobError::BadCipherLen))),
            200 => return Err((from, HbpError::BadAnswer("range ignored"))),
            s => return Err((from, HbpError::Denied { status: s, code: "?".into() })),
        }
        if let Some(len) = single_header(&resp, "content-length")
            && decimal(len) != Some(want)
        {
            return Err((from, HbpError::WrongBytes(BlobError::BadCipherLen)));
        }
        let mut resp = resp;
        let mut pending: Vec<u8> = Vec::new();
        for i in from..=span.last {
            let need = geo.chunk_cipher_len(i).ok_or((i, HbpError::Local("chunk".into())))? as usize;
            // A source that keeps a trickle going below the rate floor is left at this chunk.
            let deadline = Instant::now() + t.chunk(need as u64);
            while pending.len() < need {
                if !next_piece(&mut resp, &mut pending, t.idle, Some(deadline)).await.map_err(|e| (i, e))? {
                    return Err((i, HbpError::WrongBytes(BlobError::ShortInput)));
                }
            }
            let rest = pending.split_off(need);
            let pt = opener.open_chunk(i, &pending).map_err(|e| (i, HbpError::from_blob(e)))?;
            pending = rest;
            let keep = keep_of(span, i, &pt);
            if !keep.is_empty() {
                plain.update(keep);
                sink(keep).map_err(|e| (i, HbpError::Local(e)))?;
            }
            note_worked(target);
        }
        // Every chunk asked for verified; whatever else the connection carries is dropped
        // unread with it (a declared length past the range was refused above).
        Ok(())
    }

    /// Plaintext `start..end` of a blob, from the first of `sources` that serves it right:
    /// the index from the first source with a good one, then the chunks in order, each
    /// verified before `sink` sees it. A source that fails (gone, unreachable, a wrong
    /// byte) hands the read to the next one AT the chunk it failed on, so nothing is
    /// delivered twice and nothing unverified ever is. A wrong reference stops at once.
    /// Range bytes are provisional until a full read completes the file (plan 4.2).
    pub(crate) async fn read_range(
        &self,
        sources: &[NodeTarget],
        m: &BlobMaterial,
        start: u64,
        end: u64,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    ) -> Result<(), ReadFailure> {
        self.read(sources, m, Some((start, end)), sink).await.map(|_| ())
    }

    /// Plaintext `start..end` from one source with an index already verified by [`open`]
    /// (a fill reads many windows of one blob and fetches the index once). The same
    /// verification as `read_range`: no chunk reaches `sink` before it hashes to the index.
    ///
    /// [`open`]: HbpClient::open
    pub(crate) async fn read_span(
        &self,
        target: &NodeTarget,
        m: &BlobMaterial,
        opener: &BlobOpener,
        start: u64,
        end: u64,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    ) -> Result<(), ReadFailure> {
        let span = opener
            .geometry()
            .span(start, end)
            .map_err(|e| ReadFailure { tried: vec![HbpError::from_blob(e)], delivered: 0 })?;
        let mut plain = Sha256::new();
        self.read_chunks(target, opener, &m.id, &span, span.first, sink, &mut plain)
            .await
            .map_err(|(at, e)| ReadFailure { tried: vec![e], delivered: delivered_before(&span, at) })
    }

    /// The whole blob, as [`HbpClient::read_range`]; the plaintext SHA-256 for the file
    /// id's completion check.
    pub(crate) async fn read_all(
        &self,
        sources: &[NodeTarget],
        m: &BlobMaterial,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    ) -> Result<[u8; 32], ReadFailure> {
        self.read(sources, m, None, sink).await
    }

    async fn read(
        &self,
        sources: &[NodeTarget],
        m: &BlobMaterial,
        range: Option<(u64, u64)>,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    ) -> Result<[u8; 32], ReadFailure> {
        let mut fail = ReadFailure::default();
        let mut opener: Option<BlobOpener> = None;
        let mut span: Option<Span> = None;
        let mut next = 0u32;
        let mut plain = Sha256::new();
        for target in sources.iter().take(MAX_SOURCES) {
            if opener.is_none() {
                match self.open(target, m).await {
                    Ok(o) => {
                        let geo = o.geometry();
                        let s = match range {
                            Some((a, b)) => geo.span(a, b),
                            None => Ok(geo.full_span()),
                        };
                        match s {
                            Ok(s) => {
                                next = s.first;
                                span = Some(s);
                                opener = Some(o);
                            }
                            Err(e) => {
                                fail.tried.push(HbpError::from_blob(e));
                                return Err(fail);
                            }
                        }
                    }
                    Err(e) => {
                        let stop = !e.next_source();
                        fail.tried.push(e);
                        if stop {
                            return Err(fail);
                        }
                        continue;
                    }
                }
            }
            let (Some(o), Some(s)) = (opener.as_ref(), span.as_ref()) else { break };
            let before = next;
            match self.read_chunks(target, o, &m.id, s, next, sink, &mut plain).await {
                Ok(()) => return Ok(plain.finalize().into()),
                Err((at, e)) => {
                    next = at.max(before);
                    fail.delivered = delivered_before(s, next);
                    if matches!(e, HbpError::WrongBytes(_)) {
                        hollow_log!("[HOLLOW-NODE] A storage node served a chunk that does not verify; trying the next source");
                    }
                    let stop = !e.next_source();
                    fail.tried.push(e);
                    if stop {
                        return Err(fail);
                    }
                }
            }
        }
        Err(fail)
    }

    /// Status plus HEAD on up to three blobs it should hold: the verdict S8 shows.
    pub(crate) async fn probe_health(&self, target: &NodeTarget, expect: &[(BlobId, u64)]) -> NodeHealth {
        if self.status(target).await.is_ok() && !expect.is_empty() {
            let mut holds = Some(true);
            for (id, len) in expect.iter().take(3) {
                match self.head(target, id).await {
                    Ok(Some(l)) if l == *len => {}
                    // It went silent since its status: that says nothing of what it holds.
                    Err(HbpError::Unreachable(_)) | Err(HbpError::Denied { status: 500.., .. }) => {
                        note_unanswered(target);
                        holds = None;
                        break;
                    }
                    _ => holds = Some(false),
                }
            }
            if holds.is_some() {
                note_health(target, |h| h.holds = holds);
            }
        }
        health(target).unwrap_or(NodeHealth { key_changed: key_changed(target), ..Default::default() })
    }

    // ── writes (pass-signed) ────────────────────────────────────────────────

    /// One signed write. A refusal for the node's clock reads it again and sends once more
    /// (the body is made again from `body`).
    #[allow(clippy::too_many_arguments)]
    async fn signed(
        &self,
        target: &NodeTarget,
        w: &Writer,
        method: reqwest::Method,
        path: &str,
        query: &str,
        len: u64,
        extra: &[(String, String)],
        body: &(dyn Fn() -> Option<reqwest::Body> + Send + Sync),
        timeout: Duration,
        obs: &dyn UploadObserver,
    ) -> Result<(u16, Vec<u8>), HbpError> {
        // Phase 1 writes go to our own node only: a pass is never shown to a friend's.
        if !target.own {
            return Err(HbpError::Refused("not our node"));
        }
        let scope = hbp_auth::personal_scope(&w.master);
        for attempt in 0..2 {
            if obs.cancelled() {
                return Err(HbpError::Local(CANCELLED.into()));
            }
            self.ensure_fresh(target).await?;
            let mut headers = storage_nodes::write_headers(self, &w.device, &scope, &target.addr, target.own, method.as_str(), path, query, len)
                .await
                .map_err(|_| HbpError::Unreachable("clock"))?;
            headers.extend(extra.iter().cloned());
            let resp = self
                .send(
                    &target.addr.endpoint,
                    target.own,
                    Req { method: method.clone(), path, query, headers, body: body().map(|b| (b, len)), timeout, head: timeout },
                )
                .await?;
            if let (Some(ours), Some(theirs)) = (w.roster_digest.as_deref(), single_header(&resp, "hbp-roster")) {
                storage_nodes::note_node_digest(&w.device.peer_id(), &target.addr, theirs, ours);
            }
            let status = resp.status().as_u16();
            let body = read_bounded(resp, MAX_SMALL_BODY, self.timeouts().idle).await?;
            if attempt == 0 && status == 401 && error_code(&body) == "time" {
                storage_nodes::forget_clock(&target.addr);
                continue;
            }
            if (200..300).contains(&status) {
                note_worked(target);
            }
            return Ok((status, body));
        }
        Err(HbpError::Unreachable("clock"))
    }

    /// Places a blob on `target`: one PUT up to the node's single-PUT size, else multipart
    /// (resumable through `resume`). The node's file size limit is checked first, so a
    /// file it would refuse is never sent.
    pub(crate) async fn put(
        &self,
        target: &NodeTarget,
        w: &Writer,
        index: &BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &mut Option<Multipart>,
    ) -> Result<Stored, HbpError> {
        self.put_observed(target, w, index, src, resume, Arc::new(NoObserver)).await
    }

    /// [`HbpClient::put`] watched and paced by `obs` (S7's placer).
    pub(crate) async fn put_observed(
        &self,
        target: &NodeTarget,
        w: &Writer,
        index: &BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &mut Option<Multipart>,
        obs: Arc<dyn UploadObserver>,
    ) -> Result<Stored, HbpError> {
        let shape = blob::cipher_shape(src.len()).map_err(|_| HbpError::Local("not a blob".into()))?;
        if shape.chunks != index.chunks() {
            return Err(HbpError::Local("index and ciphertext differ".into()));
        }
        let fresh = self.status(target).await?;
        let limit = fresh.body.get("max_file_bytes").and_then(|v| v.as_u64());
        if limit.is_some_and(|l| shape.stored > l) {
            return Err(HbpError::Denied { status: 413, code: "file_limit".into() });
        }
        let single_max = fresh.body.get("single_put_max").and_then(|v| v.as_u64()).unwrap_or(SINGLE_PUT_MAX).min(SINGLE_PUT_MAX);
        if resume.is_none() && src.len() <= single_max {
            match self.put_single_observed(target, w, index, src.clone(), obs.clone()).await {
                Err(HbpError::Denied { status: 413, code }) if code == "use_multipart" => {}
                other => return other,
            }
        }
        self.put_multipart_observed(target, w, index, src, resume, obs).await
    }

    /// The send side's seam (S5/S7): place a sealed blob on `node`; the id is the index's.
    pub(crate) async fn upload(
        &self,
        node: &NodeAddr,
        own: bool,
        w: &Writer,
        index: &BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &mut Option<Multipart>,
    ) -> Result<Uploaded, HbpError> {
        let target = NodeTarget { addr: node.clone(), own };
        let stored = self.put(&target, w, index, src, resume).await?;
        Ok(Uploaded { id: index.id(), stored, idx_len: index.as_bytes().len() })
    }

    /// PUT /b/<id> with the index in `Hbp-Index`. A blob that left the node while the body
    /// streamed (409 `gone`) is sent once more as a fresh upload.
    async fn put_single_observed(
        &self,
        target: &NodeTarget,
        w: &Writer,
        index: &BlobIndex,
        src: Arc<dyn CipherSource>,
        obs: Arc<dyn UploadObserver>,
    ) -> Result<Stored, HbpError> {
        let id = index.id();
        let len = src.len();
        let path = format!("/b/{}", id.hex());
        let extra = vec![("Hbp-Index".to_string(), base64::engine::general_purpose::STANDARD.encode(index.as_bytes()))];
        let body = || Some(stream_body(src.clone(), 0, len, obs.clone()));
        for attempt in 0..2 {
            obs.before_body().await;
            let (status, answer) = self
                .signed(target, w, reqwest::Method::PUT, &path, "", len, &extra, &body, self.timeouts().bulk(len), &*obs)
                .await
                .map_err(|e| cancel_wins(e, &*obs))?;
            match status {
                201 | 200 => {
                    obs.between_bodies(len).await;
                    return Ok(if status == 201 { Stored::New } else { Stored::Held });
                }
                409 if attempt == 0 && error_code(&answer) == "gone" => continue,
                s => return Err(HbpError::Denied { status: s, code: error_code(&answer) }),
            }
        }
        Err(HbpError::Denied { status: 409, code: "gone".into() })
    }

    /// Multipart: start (the index rides it), every part not yet verified, done. With
    /// `resume` set, the node's own count of missing parts decides what is sent; an
    /// upload the node let go (idle six hours, or two days old) starts over once.
    pub(crate) async fn put_multipart(
        &self,
        target: &NodeTarget,
        w: &Writer,
        index: &BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &mut Option<Multipart>,
    ) -> Result<Stored, HbpError> {
        self.put_multipart_observed(target, w, index, src, resume, Arc::new(NoObserver)).await
    }

    async fn put_multipart_observed(
        &self,
        target: &NodeTarget,
        w: &Writer,
        index: &BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &mut Option<Multipart>,
        obs: Arc<dyn UploadObserver>,
    ) -> Result<Stored, HbpError> {
        let id = index.id();
        let len = src.len();
        let mut restarted = false;
        loop {
            let outcome: Result<(), HbpError> = async {
                let mp = match resume.clone() {
                    Some(mp) => mp,
                    None => {
                        let mp = self.start_multipart(target, w, index, len, &*obs).await?;
                        // The resume point is saved before any part goes (F12b); if it
                        // cannot be, the node lets the upload go now, not after six hours.
                        if let Err(why) = obs.started(&mp).await {
                            let _ = self.abort_multipart(target, w, &id, &mp.upload).await;
                            return Err(HbpError::Local(why));
                        }
                        *resume = Some(mp.clone());
                        for n in 0..mp.parts {
                            self.put_part(target, w, &id, &mp, n, src.clone(), &obs).await?;
                        }
                        mp
                    }
                };
                // The node names at most 64 missing parts a round; the rounds are bounded.
                let mut rounds = mp.parts / 64 + 3;
                loop {
                    match self.finish_multipart(target, w, &id, &mp, &*obs).await? {
                        Finish::Stored => return Ok(()),
                        Finish::Missing(missing) if rounds > 0 => {
                            rounds -= 1;
                            for n in missing {
                                self.put_part(target, w, &id, &mp, n, src.clone(), &obs).await?;
                            }
                        }
                        Finish::Missing(_) => return Err(HbpError::BadAnswer("parts")),
                        Finish::Expired => return Err(HbpError::Gone),
                    }
                }
            }
            .await;
            match outcome.map_err(|e| cancel_wins(e, &*obs)) {
                Ok(()) => {
                    *resume = None;
                    return Ok(Stored::New);
                }
                // The node let the upload go: start over, once.
                Err(HbpError::Gone) if !restarted && !obs.cancelled() => {
                    restarted = true;
                    *resume = None;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn start_multipart(&self, target: &NodeTarget, w: &Writer, index: &BlobIndex, len: u64, obs: &dyn UploadObserver) -> Result<Multipart, HbpError> {
        let path = format!("/m/{}", index.id().hex());
        let query = format!("size={len}");
        let idx = index.as_bytes().to_vec();
        let ilen = idx.len() as u64;
        let body = move || Some(reqwest::Body::from(idx.clone()));
        let (status, answer) =
            self.signed(target, w, reqwest::Method::POST, &path, &query, ilen, &[], &body, self.timeouts().bulk(ilen), obs).await?;
        if status != 201 {
            return Err(HbpError::Denied { status, code: error_code(&answer) });
        }
        let v: serde_json::Value = serde_json::from_slice(&answer).map_err(|_| HbpError::BadAnswer("json"))?;
        let upload = v.get("upload").and_then(|u| u.as_str()).filter(|u| is_lower_hex(u, 32)).ok_or(HbpError::BadAnswer("upload"))?;
        let part_size = v.get("part_size").and_then(|p| p.as_u64()).ok_or(HbpError::BadAnswer("part size"))?;
        let parts = v.get("parts").and_then(|p| p.as_u64()).ok_or(HbpError::BadAnswer("parts"))?;
        // Parts are whole chunks the client can buffer, and they must tile the blob.
        if part_size == 0 || !part_size.is_multiple_of(CHUNK_CIPHER) || part_size > MAX_PART || parts != len.div_ceil(part_size) {
            return Err(HbpError::BadAnswer("part size"));
        }
        Ok(Multipart { upload: upload.to_string(), part_size, parts })
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_part(
        &self,
        target: &NodeTarget,
        w: &Writer,
        id: &BlobId,
        mp: &Multipart,
        n: u64,
        src: Arc<dyn CipherSource>,
        obs: &Arc<dyn UploadObserver>,
    ) -> Result<(), HbpError> {
        let offset = n.checked_mul(mp.part_size).filter(|o| *o < src.len()).ok_or(HbpError::BadAnswer("part"))?;
        let plen = mp.part_size.min(src.len() - offset);
        let path = format!("/m/{}/{}/{n}", id.hex(), mp.upload);
        let body = || Some(stream_body(src.clone(), offset, plen, obs.clone()));
        obs.before_body().await;
        let (status, answer) =
            self.signed(target, w, reqwest::Method::PUT, &path, "", plen, &[], &body, self.timeouts().bulk(plen), &**obs).await?;
        match status {
            200 => {
                obs.part_done(n, plen);
                obs.between_bodies(plen).await;
                Ok(())
            }
            404 | 410 if matches!(error_code(&answer).as_str(), "no_upload" | "upload_expired") => Err(HbpError::Gone),
            s => Err(HbpError::Denied { status: s, code: error_code(&answer) }),
        }
    }

    async fn finish_multipart(&self, target: &NodeTarget, w: &Writer, id: &BlobId, mp: &Multipart, obs: &dyn UploadObserver) -> Result<Finish, HbpError> {
        let path = format!("/m/{}/{}/done", id.hex(), mp.upload);
        let body = || -> Option<reqwest::Body> { None };
        let (status, answer) = self.signed(target, w, reqwest::Method::POST, &path, "", 0, &[], &body, self.timeouts().small, obs).await?;
        match status {
            201 => Ok(Finish::Stored),
            409 if error_code(&answer) == "parts_missing" => {
                let v: serde_json::Value = serde_json::from_slice(&answer).map_err(|_| HbpError::BadAnswer("json"))?;
                let missing: Vec<u64> = v
                    .get("missing")
                    .and_then(|m| m.as_array())
                    .ok_or(HbpError::BadAnswer("missing"))?
                    .iter()
                    .take(64)
                    .map(|n| n.as_u64().filter(|n| *n < mp.parts))
                    .collect::<Option<_>>()
                    .ok_or(HbpError::BadAnswer("missing"))?;
                if missing.is_empty() {
                    return Err(HbpError::BadAnswer("missing"));
                }
                Ok(Finish::Missing(missing))
            }
            404 | 410 if matches!(error_code(&answer).as_str(), "no_upload" | "upload_expired") => Ok(Finish::Expired),
            s => Err(HbpError::Denied { status: s, code: error_code(&answer) }),
        }
    }

    /// DELETE /b/<id>: whether the bytes went (`false`: other uploaders keep it).
    pub(crate) async fn delete(&self, target: &NodeTarget, w: &Writer, id: &BlobId) -> Result<bool, HbpError> {
        let path = format!("/b/{}", id.hex());
        let body = || -> Option<reqwest::Body> { None };
        let (status, answer) = self.signed(target, w, reqwest::Method::DELETE, &path, "", 0, &[], &body, self.timeouts().small, &NoObserver).await?;
        match status {
            200 => serde_json::from_slice::<serde_json::Value>(&answer)
                .ok()
                .and_then(|v| v.get("deleted").and_then(|d| d.as_bool()))
                .ok_or(HbpError::BadAnswer("json")),
            404 | 410 => Err(HbpError::Gone),
            s => Err(HbpError::Denied { status: s, code: error_code(&answer) }),
        }
    }
}

impl HbpClient {
    /// DELETE /m/<id>/<upload>: give up a multipart upload this device opened, so the node
    /// frees what it reserved now. `false`: the node holds no such upload (already gone).
    pub(crate) async fn abort_multipart(&self, target: &NodeTarget, w: &Writer, id: &BlobId, upload: &str) -> Result<bool, HbpError> {
        if !is_lower_hex(upload, 32) {
            return Err(HbpError::Local("upload".into()));
        }
        let path = format!("/m/{}/{upload}", id.hex());
        let body = || -> Option<reqwest::Body> { None };
        let (status, answer) = self.signed(target, w, reqwest::Method::DELETE, &path, "", 0, &[], &body, self.timeouts().small, &NoObserver).await?;
        match status {
            200 => Ok(true),
            404 | 410 => Ok(false),
            s => Err(HbpError::Denied { status: s, code: error_code(&answer) }),
        }
    }
}

/// A transfer that failed because its owner cancelled it reports that, whatever the
/// network said when the body stopped.
fn cancel_wins(e: HbpError, obs: &dyn UploadObserver) -> HbpError {
    if obs.cancelled() { HbpError::Local(CANCELLED.into()) } else { e }
}

enum Finish {
    Stored,
    Missing(Vec<u64>),
    Expired,
}

/// The roster pusher's requests (claim, roster push and pull, status) over this client.
impl NodeTransport for HbpClient {
    fn send(&self, req: NodeRequest) -> NodeFuture<'_> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|_| "method".to_string())?;
            let len = req.body.len() as u64;
            let body = (!req.body.is_empty() || req.method == "POST").then(|| (reqwest::Body::from(req.body), len));
            let t = self.timeouts();
            let r = Req { method, path: &req.path, query: &req.query, headers: req.headers, body, timeout: t.small, head: t.small };
            let resp = HbpClient::send(self, &req.endpoint, req.own, r).await.map_err(request_failed)?;
            into_reply(resp, MAX_ADMIN_BODY, t.idle).await.map_err(request_failed)
        })
    }
}

// ── helpers ─────────────────────────────────────────────────────────────────

/// The endpoint's own path without its trailing slash ("" for a bare host).
fn url_prefix(endpoint: &str) -> String {
    reqwest::Url::parse(endpoint).map(|u| u.path().trim_end_matches('/').to_string()).unwrap_or_default()
}

/// A body of `len` bytes from `src` at `offset`, read in pieces off the async runtime,
/// each piece paced by `obs` and refused once it cancels.
fn stream_body(src: Arc<dyn CipherSource>, offset: u64, len: u64, obs: Arc<dyn UploadObserver>) -> reqwest::Body {
    let end = offset.saturating_add(len);
    let stream = futures_util::stream::unfold((src, offset, obs), move |(src, at, obs)| async move {
        if at >= end {
            return None;
        }
        if obs.cancelled() {
            return Some((Err(std::io::Error::other(CANCELLED)), (src, end, obs)));
        }
        let n = obs.piece_size().clamp(1, PIECE).min(end - at);
        obs.pace(n).await;
        let s = src.clone();
        let piece = tokio::task::spawn_blocking(move || {
            let mut buf = vec![0u8; n as usize];
            s.read_at(at, &mut buf).map(|_| buf)
        })
        .await
        .map_err(|_| "source task".to_string())
        .and_then(|r| r);
        if piece.is_ok() {
            obs.sent(at + n - offset);
        }
        let next = if piece.is_ok() { at + n } else { end };
        Some((piece.map_err(std::io::Error::other), (src, next, obs)))
    });
    reqwest::Body::wrap_stream(stream)
}

/// A response header present exactly once, as text.
fn single_header<'a>(resp: &'a reqwest::Response, name: &str) -> Option<&'a str> {
    let mut all = resp.headers().get_all(name).iter();
    let first = all.next()?;
    all.next().is_none().then(|| first.to_str().ok()).flatten()
}

/// Appends the body's next piece to `out`; `false` at its end. Nothing for `idle` is a
/// stall; past `deadline` the source is too slow, however steadily it trickles.
async fn next_piece(resp: &mut reqwest::Response, out: &mut Vec<u8>, idle: Duration, deadline: Option<Instant>) -> Result<bool, HbpError> {
    let (wait, why) = match deadline.map(|d| d.saturating_duration_since(Instant::now())) {
        Some(left) if left.is_zero() => return Err(HbpError::Unreachable("slow")),
        Some(left) if left < idle => (left, "slow"),
        _ => (idle, "timeout"),
    };
    match tokio::time::timeout(wait, resp.chunk()).await {
        Err(_) => Err(HbpError::Unreachable(why)),
        Ok(Err(e)) => Err(transport_err(e)),
        Ok(Ok(None)) => Ok(false),
        Ok(Ok(Some(piece))) => {
            out.extend_from_slice(&piece);
            Ok(true)
        }
    }
}

/// The body, refused whole past `max` bytes (by its declared length first).
async fn read_bounded(mut resp: reqwest::Response, max: usize, idle: Duration) -> Result<Vec<u8>, HbpError> {
    if resp.content_length().is_some_and(|l| l > max as u64) {
        return Err(HbpError::BadAnswer("too large"));
    }
    let mut out = Vec::new();
    while next_piece(&mut resp, &mut out, idle, None).await? {
        if out.len() > max {
            return Err(HbpError::BadAnswer("too large"));
        }
    }
    Ok(out)
}

async fn into_reply(resp: reqwest::Response, max: usize, idle: Duration) -> Result<NodeReply, HbpError> {
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.as_str().to_string(), v.to_string())))
        .collect();
    let body = read_bounded(resp, max, idle).await?;
    Ok(NodeReply { status, headers, body })
}

/// A decimal with no sign, space or leading zero, as the node writes them.
fn decimal(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.parse().ok()
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `Content-Range: bytes a-b/len` (RFC 7233 4.2) for one satisfied range: `a <= b < len`.
pub(crate) fn parse_content_range(v: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = v.strip_prefix("bytes ")?.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let (a, b, total) = (decimal(a)?, decimal(b)?, decimal(total)?);
    (a <= b && b < total).then_some((a, b, total))
}

/// Of chunk `i`'s plaintext, the part inside `span` (padding never is).
fn keep_of<'a>(span: &Span, i: u32, pt: &'a [u8]) -> &'a [u8] {
    let start = u64::from(span.first) * CHUNK_PLAIN + span.skip;
    let end = start + span.len;
    let base = u64::from(i) * CHUNK_PLAIN;
    let lo = start.saturating_sub(base).min(pt.len() as u64) as usize;
    let hi = end.saturating_sub(base).min(pt.len() as u64) as usize;
    pt.get(lo..hi.max(lo)).unwrap_or(&[])
}

/// Plaintext of `span` before chunk `next`.
fn delivered_before(span: &Span, next: u32) -> u64 {
    let start = u64::from(span.first) * CHUNK_PLAIN + span.skip;
    let upto = (u64::from(next) * CHUNK_PLAIN).max(start);
    upto.saturating_sub(start).min(span.len)
}

#[cfg(test)]
#[path = "hbp_client_scan.rs"]
mod scan;

#[cfg(test)]
#[path = "hbp_client_tests.rs"]
pub(crate) mod tests;
