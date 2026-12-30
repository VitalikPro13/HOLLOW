//! Placing our own files on our storage node (S7 W1): the production placer.
//!
//! One task per device runs that device's own rows of `blob_placements` (the durable
//! queue); nothing else uploads to or deletes from a node. Every start re-reads the key
//! through `blob_ref::bound_blob` (never from the row), re-seals our at-rest copy chunk by
//! chunk against the pinned index ([`ResealSource`]), and records `placed` only after the
//! post still binds. A node can make us wait or fail; it can never strip a ref, delete a
//! row, or get bytes other than the pinned ones. Node-wide answers park the NODE, not each
//! row. A wipe only signals ([`stop_for_wipe`]). A call slows uploads, never pauses them
//! (`blob_pace`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use zeroize::Zeroizing;

use super::blob::{BlobId, BlobKey, BlobOpener, NoncePrefix, CHUNK_CIPHER, CHUNK_PLAIN};
use super::blob_pace::{self, Bucket, CallLoad, Throttle};
use super::blob_send::StatusFacts;
use super::hbp_client::{CipherSource, HbpClient, HbpError, Multipart, NodeTarget, Stored, UploadObserver, Writer};
use super::node_offer::NodeAddr;
use super::types::NetworkEvent;
use crate::identity::native_identity::NativeKeypair;
use crate::storage::messages::{PlacementRow, PlacementSet};
use crate::storage::MessageStore;

// ── vocabulary ──────────────────────────────────────────────────────────────

pub(crate) const QUEUED: &str = "queued";
pub(crate) const UPLOADING: &str = "uploading";
pub(crate) const WAITING: &str = "waiting";
pub(crate) const PLACED: &str = "placed";
pub(crate) const FAILED: &str = "failed";
pub(crate) const DROPPED: &str = "dropped";

/// Why a row waits, failed or was dropped (fixed; the app maps each to one string).
pub(crate) const WHY_UNREACHABLE: &str = "unreachable";
pub(crate) const WHY_FULL: &str = "full";
pub(crate) const WHY_DAILY: &str = "daily";
pub(crate) const WHY_REFUSED: &str = "refused";
pub(crate) const WHY_KEY_CHANGED: &str = "key_changed";
pub(crate) const WHY_TOO_BIG: &str = "too_big";
pub(crate) const WHY_LOCAL: &str = "local";
pub(crate) const WHY_NODE_CHANGED: &str = "node_changed";
pub(crate) const WHY_UNBOUND: &str = "unbound";

const BACKOFF_FIRST_MS: i64 = 30_000;
const BACKOFF_MAX_MS: i64 = 30 * 60_000;
const FULL_WAIT_MS: i64 = 15 * 60_000;
const REFUSED_WAIT_MS: i64 = 6 * 3_600_000;
const DAY_S: i64 = 86_400;
const DAILY_JITTER_MAX_MS: i64 = 10 * 60_000;
const DAILY_CAP_MS: i64 = DAY_S * 1000 + DAILY_JITTER_MAX_MS;
/// Every wait ends in a failure this long after the job was queued (F10).
pub(crate) const GIVE_UP_MS: i64 = 30 * 86_400_000;
/// A large send's job whose message row never came is dropped after this (F13).
const UNBOUND_LARGE_MS: i64 = 10 * 60_000;
/// Progress events per file at most this often (state changes always go).
const PROGRESS_EVERY: Duration = Duration::from_secs(1);
/// A job that ended without moving its row waits this long before it is picked again.
const COOLDOWN_MS: i64 = 5_000;
/// A job whose post has no DM row yet looks again this soon (the send signs in between).
const ROW_WAIT_MS: i64 = 2_000;
/// How long a terminal placement event waits for room in the app's event channel.
const END_SEND_WAIT: Duration = Duration::from_secs(5);
/// A body the node cut while a call throttled us is sent again after this; the node is
/// not parked for it.
const BODY_CUT_WAIT_MS: i64 = BACKOFF_FIRST_MS;
/// The scheduler looks again at least this often.
const IDLE_WAKE: Duration = Duration::from_secs(60);

// ── the rule per node answer (D6) ───────────────────────────────────────────

/// What a node said to one job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NodeAnswer {
    Hbp(HbpError),
    /// A fresh status said it takes no writes now.
    NotAccepting,
    /// The reservation is over a cap the node states (quota, a day's byte budget, the
    /// file size limit): it can never fit.
    OverCap,
}

/// What the placer does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Fail(&'static str),
    /// Park the node: no job runs there until `wait_ms` passes (`None`: until a re-arm).
    Park { why: &'static str, wait_ms: Option<i64> },
    /// A daily refusal while the node's clock is unknown: read a status first.
    StatusFirst,
}

/// The one table (D6). `node_now_s`: the node's time from a fresh status, `None` when stale;
/// `backoff_ms`: this park's next step of the 30 s .. 30 min ladder; `jitter_ms` in 0..=10 min.
pub(crate) fn next_step(a: &NodeAnswer, node_now_s: Option<i64>, backoff_ms: i64, jitter_ms: i64) -> Step {
    let backoff = Step::Park { why: WHY_UNREACHABLE, wait_ms: Some(backoff_ms.clamp(BACKOFF_FIRST_MS, BACKOFF_MAX_MS)) };
    match a {
        NodeAnswer::NotAccepting => Step::Park { why: WHY_FULL, wait_ms: Some(FULL_WAIT_MS) },
        NodeAnswer::OverCap => Step::Fail(WHY_TOO_BIG),
        NodeAnswer::Hbp(e) if e.revoked() => Step::Park { why: WHY_REFUSED, wait_ms: Some(REFUSED_WAIT_MS) },
        NodeAnswer::Hbp(HbpError::KeyChanged) => Step::Park { why: WHY_KEY_CHANGED, wait_ms: None },
        NodeAnswer::Hbp(HbpError::Local(_)) => Step::Fail(WHY_LOCAL),
        NodeAnswer::Hbp(HbpError::Denied { status: 413, code }) if matches!(code.as_str(), "over_quota" | "file_limit") => {
            Step::Fail(WHY_TOO_BIG)
        }
        NodeAnswer::Hbp(HbpError::Denied { status: 429, code }) if matches!(code.as_str(), "daily_bytes" | "daily_writes") => {
            match node_now_s {
                Some(now) => {
                    let to_midnight = (DAY_S - now.rem_euclid(DAY_S)) * 1000;
                    let wait = to_midnight + jitter_ms.clamp(0, DAILY_JITTER_MAX_MS);
                    Step::Park { why: WHY_DAILY, wait_ms: Some(wait.min(DAILY_CAP_MS)) }
                }
                None => Step::StatusFirst,
            }
        }
        // Our own request was malformed for this node (an index it refused, a length): it
        // would be refused again.
        NodeAnswer::Hbp(HbpError::Denied { status: 400 | 422, .. }) => Step::Fail(WHY_LOCAL),
        // A later node's word that this blob was removed and is not taken back: the others go on.
        NodeAnswer::Hbp(HbpError::Denied { status: 410, .. }) => Step::Fail(WHY_LOCAL),
        _ => backoff,
    }
}

/// The 30 s doubling ladder after `prev_ms` (0 = first).
fn next_backoff(prev_ms: i64) -> i64 {
    if prev_ms <= 0 { BACKOFF_FIRST_MS } else { prev_ms.saturating_mul(2).min(BACKOFF_MAX_MS) }
}

// ── the upload source (D5) ──────────────────────────────────────────────────

/// Our at-rest copy re-sealed chunk by chunk: every chunk is checked against the pinned
/// index (`BlobOpener::reseal_chunk`) before a byte of it is copied out, so a changed copy
/// only refuses. Holds at most two verified CIPHERTEXT chunks; plaintext lives only inside
/// one call, zeroized.
pub(crate) struct ResealSource {
    opener: BlobOpener,
    path: PathBuf,
    cache: Mutex<VecDeque<(u32, Arc<Vec<u8>>)>>,
    cancel: Arc<AtomicBool>,
    failed: AtomicBool,
}

impl ResealSource {
    /// The opener comes from the BOUND ref (id, key, prefix, size) and the row's index; the
    /// opener refuses an index that does not hash to the id or commit to the key (C1).
    pub(crate) fn new(
        id: &BlobId,
        key: &BlobKey,
        prefix: &NoncePrefix,
        size: u64,
        index: Vec<u8>,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
    ) -> Result<ResealSource, String> {
        let opener = BlobOpener::new(id, key, prefix, size, index).map_err(|e| format!("{e:?}"))?;
        Ok(ResealSource { opener, path, cache: Mutex::new(VecDeque::new()), cancel, failed: AtomicBool::new(false) })
    }

    /// The source refused (missing, changed or short bytes): the job fails `local`.
    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    fn chunk(&self, i: u32) -> Result<Arc<Vec<u8>>, String> {
        if stopped() || self.cancel.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        if let Some((_, ct)) = self.cache.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|(c, _)| *c == i) {
            return Ok(ct.clone());
        }
        let real = self.opener.true_len(i).ok_or("chunk")?;
        let fail = |e: String| {
            self.failed.store(true, Ordering::SeqCst);
            e
        };
        let plain = Zeroizing::new(
            super::at_rest::read_range(&self.path, u64::from(i) * CHUNK_PLAIN, real as usize).map_err(fail)?,
        );
        if plain.len() as u64 != real {
            return Err(fail("short read".into()));
        }
        let ct = Arc::new(self.opener.reseal_chunk(i, &plain).map_err(|e| fail(format!("{e:?}")))?);
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= 2 {
            cache.pop_front();
        }
        cache.push_back((i, ct.clone()));
        Ok(ct)
    }
}

impl CipherSource for ResealSource {
    fn len(&self) -> u64 {
        self.opener.geometry().cipher_len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
        let end = offset.checked_add(buf.len() as u64).filter(|e| *e <= self.len()).ok_or("short source")?;
        let mut at = offset;
        while at < end {
            let i = (at / CHUNK_CIPHER) as u32;
            let ct = self.chunk(i)?;
            let base = u64::from(i) * CHUNK_CIPHER;
            let lo = (at - base) as usize;
            let hi = ((end - base) as usize).min(ct.len());
            let piece = ct.get(lo..hi).ok_or("chunk range")?;
            let dst = (at - offset) as usize;
            buf.get_mut(dst..dst + piece.len()).ok_or("buffer")?.copy_from_slice(piece);
            at += piece.len() as u64;
            if piece.is_empty() {
                return Err("chunk range".into());
            }
        }
        Ok(())
    }
}

// ── the transport seam ──────────────────────────────────────────────────────

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the placer asks of a node: the HBP client in production, a fake in unit tests.
pub(crate) trait PlaceTransport: Send + Sync {
    fn status<'a>(&'a self, t: &'a NodeTarget) -> BoxFut<'a, Result<StatusFacts, HbpError>>;
    fn head<'a>(&'a self, t: &'a NodeTarget, id: &'a BlobId) -> BoxFut<'a, Result<Option<u64>, HbpError>>;
    #[allow(clippy::too_many_arguments)]
    fn put<'a>(
        &'a self,
        t: &'a NodeTarget,
        w: &'a Writer,
        index: &'a super::blob::BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &'a mut Option<Multipart>,
        obs: Arc<dyn UploadObserver>,
    ) -> BoxFut<'a, Result<Stored, HbpError>>;
    fn delete<'a>(&'a self, t: &'a NodeTarget, w: &'a Writer, id: &'a BlobId) -> BoxFut<'a, Result<bool, HbpError>>;
    fn abort<'a>(&'a self, t: &'a NodeTarget, w: &'a Writer, id: &'a BlobId, upload: &'a str) -> BoxFut<'a, Result<bool, HbpError>>;
}

impl PlaceTransport for HbpClient {
    fn status<'a>(&'a self, t: &'a NodeTarget) -> BoxFut<'a, Result<StatusFacts, HbpError>> {
        Box::pin(async move { HbpClient::status(self, t).await.map(|f| StatusFacts::from_body(&f.body)) })
    }
    fn head<'a>(&'a self, t: &'a NodeTarget, id: &'a BlobId) -> BoxFut<'a, Result<Option<u64>, HbpError>> {
        Box::pin(HbpClient::head(self, t, id))
    }
    fn put<'a>(
        &'a self,
        t: &'a NodeTarget,
        w: &'a Writer,
        index: &'a super::blob::BlobIndex,
        src: Arc<dyn CipherSource>,
        resume: &'a mut Option<Multipart>,
        obs: Arc<dyn UploadObserver>,
    ) -> BoxFut<'a, Result<Stored, HbpError>> {
        Box::pin(HbpClient::put_observed(self, t, w, index, src, resume, obs))
    }
    fn delete<'a>(&'a self, t: &'a NodeTarget, w: &'a Writer, id: &'a BlobId) -> BoxFut<'a, Result<bool, HbpError>> {
        Box::pin(HbpClient::delete(self, t, w, id))
    }
    fn abort<'a>(&'a self, t: &'a NodeTarget, w: &'a Writer, id: &'a BlobId, upload: &'a str) -> BoxFut<'a, Result<bool, HbpError>> {
        Box::pin(HbpClient::abort_multipart(self, t, w, id, upload))
    }
}

// ── per-device state (RAM) ──────────────────────────────────────────────────

/// A parked node: no job of this device runs there until `until_ms` (or a re-arm).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Park {
    pub why: &'static str,
    pub until_ms: Option<i64>,
    pub backoff_ms: i64,
}

#[derive(Default)]
struct Device {
    notify: Arc<Notify>,
    running: HashMap<String, Arc<AtomicBool>>,
    busy: HashSet<&'static str>,
    parks: HashMap<String, Park>,
    probing: HashSet<String>,
    throttle: Throttle,
    bucket: Arc<Bucket>,
    small_idle: Arc<Notify>,
    /// Bodies on the wire now, and the wake when one ends.
    bodies: usize,
    body_done: Arc<Notify>,
    started: bool,
    /// A job that ended without moving its row is not picked again before this.
    cooldown: HashMap<String, i64>,
    /// Files whose last state told to the app is `uploading`: the app holds Android for
    /// them until a terminal state follows.
    told: HashSet<String>,
    /// Our box is read again soon ([`read_figures_after`]).
    figures_due: bool,
    #[cfg(test)]
    transport: Option<Arc<dyn PlaceTransport>>,
}

fn devices() -> &'static Mutex<HashMap<String, Device>> {
    static D: OnceLock<Mutex<HashMap<String, Device>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

fn with<R>(device: &str, f: impl FnOnce(&mut Device) -> R) -> R {
    let mut all = devices().lock().unwrap_or_else(|p| p.into_inner());
    f(all.entry(device.to_owned()).or_default())
}

static STOPPED: AtomicBool = AtomicBool::new(false);

fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

/// The wipe: no upload continues past its next piece, no job or run starts, no tombstone
/// goes. It only signals (no await, no lease, no network), like `blob_fill`'s.
pub(crate) fn stop_for_wipe() {
    STOPPED.store(true, Ordering::SeqCst);
    let all = devices().lock().unwrap_or_else(|p| p.into_inner());
    for d in all.values() {
        for flag in d.running.values() {
            flag.store(true, Ordering::SeqCst);
        }
        d.notify.notify_one();
    }
}

fn transport_for(device: &str) -> Option<Arc<dyn PlaceTransport>> {
    #[cfg(test)]
    {
        with(device, |d| d.transport.clone())
    }
    #[cfg(not(test))]
    {
        let _ = device;
        Some(Arc::new(super::hbp_client::shared()))
    }
}

/// The transport a harness or unit-test device uses (tests only; production uses the
/// shared HBP client). A device without one never uploads.
#[cfg(test)]
pub(crate) fn set_transport(device: &str, t: Option<Arc<dyn PlaceTransport>>) {
    with(device, |d| d.transport = t);
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    STOPPED.store(false, Ordering::SeqCst);
    devices().lock().unwrap_or_else(|p| p.into_inner()).clear();
    AFTER_BIND_CHECK.lock().unwrap_or_else(|p| p.into_inner()).take();
}

/// Runs inside `finish_placed`'s store hop, right after the binding check said yes.
#[cfg(test)]
pub(crate) static AFTER_BIND_CHECK: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn park_of_for_test(device: &str, node_id: &str) -> Option<Park> {
    with(device, |d| d.parks.get(node_id).cloned())
}

/// One body's turn on the wire. While a call throttles us the device runs ONE body at a
/// time: two would split the bucket below the node's body floor and the node would cut both.
struct BodyTurn(String);

impl Drop for BodyTurn {
    fn drop(&mut self) {
        with(&self.0, |d| {
            d.bodies = d.bodies.saturating_sub(1);
            d.body_done.notify_waiters();
        });
    }
}

/// Waits for a body's turn: at once outside a call (or for a job already cancelled, whose
/// body sends nothing), else once no other body of this device is on the wire.
async fn body_turn(device: &str, cancelled: impl Fn() -> bool) -> BodyTurn {
    let done = with(device, |d| d.body_done.clone());
    loop {
        let wait = done.notified();
        tokio::pin!(wait);
        wait.as_mut().enable();
        let free = current_cap(device).is_none() || cancelled();
        if with(device, |d| {
            let go = free || d.bodies == 0;
            if go {
                d.bodies += 1;
            }
            go
        }) {
            return BodyTurn(device.to_owned());
        }
        // A call that ends wakes nothing here: look again within a second.
        let _ = tokio::time::timeout(Duration::from_secs(1), wait).await;
    }
}

fn wake(device: &str) {
    with(device, |d| d.notify.notify_one());
}

/// Every placer in this process looks again now.
pub(crate) fn wake_all() {
    for d in devices().lock().unwrap_or_else(|p| p.into_inner()).values() {
        d.notify.notify_one();
    }
}

/// Our own node setting changed: rows naming another node drop at the next look, and a
/// node parked for a changed key is asked again (the person trusted the new key).
pub(crate) fn note_node_changed() {
    let mut all = devices().lock().unwrap_or_else(|p| p.into_inner());
    for d in all.values_mut() {
        d.parks.retain(|_, p| p.why != WHY_KEY_CHANGED);
        d.notify.notify_one();
    }
}

/// A node took a roster push from us: a node that refused this device asks again.
pub(crate) fn note_roster_pushed(node_id: &str) {
    let mut all = devices().lock().unwrap_or_else(|p| p.into_inner());
    for d in all.values_mut() {
        if d.parks.get(node_id).is_some_and(|p| p.why == WHY_REFUSED) {
            d.parks.remove(node_id);
            d.notify.notify_one();
        }
    }
}

/// A post was hidden: its running upload stops at its next piece, and its tombstone (if
/// the node may hold it) goes out now.
pub(crate) fn cancel(fid: &str) {
    let all = devices().lock().unwrap_or_else(|p| p.into_inner());
    for d in all.values() {
        if let Some(flag) = d.running.get(fid) {
            flag.store(true, Ordering::SeqCst);
        }
        d.notify.notify_one();
    }
}

/// This device's own call presence moved (`call_book`); the one source of "in a call".
pub(crate) fn note_call(device: &str, active: bool) {
    with(device, |d| d.throttle.note_call(active));
}

/// A stats sample of this device's calls (fresh for ten seconds).
pub(crate) fn note_call_load(load: CallLoad) {
    let now = Instant::now();
    for d in devices().lock().unwrap_or_else(|p| p.into_inner()).values_mut() {
        d.throttle.note_load(load, now);
    }
}

/// The upload cap now (bytes/s), `None` outside a call.
pub(crate) fn current_cap(device: &str) -> Option<f64> {
    with(device, |d| d.throttle.cap(Instant::now()))
}

/// The park state of our node as this device sees it (captions show it on queued rows).
pub(crate) fn park_of(device: &str, node_id: &str) -> Option<Park> {
    with(device, |d| d.parks.get(node_id).cloned())
}

// ── context ─────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct Ctx {
    device: NativeKeypair,
    device_id: String,
    master: String,
    event_tx: mpsc::Sender<NetworkEvent>,
    db_path: String,
    db_pass: String,
}

impl Ctx {
    /// Store work off the runtime, through the node's warm pool (C3).
    async fn db<T: Send + 'static>(&self, f: impl FnOnce(&MessageStore) -> T + Send + 'static) -> Option<T> {
        let (p, q) = (self.db_path.clone(), self.db_pass.clone());
        tokio::task::spawn_blocking(move || MessageStore::lease(&p, &q).ok().map(|s| f(&s))).await.ok().flatten()
    }

    fn event(&self, row: &PlacementRow, state: &str, why: Option<&str>, sent: u64) -> NetworkEvent {
        with(&self.device_id, |d| {
            if state == UPLOADING {
                d.told.insert(row.fid.clone());
            } else {
                d.told.remove(&row.fid);
            }
        });
        NetworkEvent::FilePlacement {
            file_id: row.fid.clone(),
            state: state.to_owned(),
            why: why.map(str::to_owned),
            sent,
            total: row.size,
            node_only: row.node_only,
        }
    }

    /// Progress: a frame lost to a full channel costs nothing, the next one follows.
    fn emit(&self, row: &PlacementRow, state: &str, why: Option<&str>, sent: u64) {
        let _ = self.event_tx.try_send(self.event(row, state, why, sent));
    }

    /// Any other state, the end of the app's hold among them: never dropped for a full
    /// channel, never waiting past `END_SEND_WAIT` (the placer's own task, not the loop).
    async fn emit_end(&self, row: &PlacementRow, state: &str, why: Option<&str>, sent: u64) {
        let ev = self.event(row, state, why, sent);
        let _ = tokio::time::timeout(END_SEND_WAIT, self.event_tx.send(ev)).await;
    }

    async fn set(&self, row: &PlacementRow, state: &'static str, why: Option<&'static str>, next_at: Option<i64>) {
        let (dev, fid) = (self.device_id.clone(), row.fid.clone());
        let moved = self
            .db(move |s| s.placement_set(&dev, &fid, &PlacementSet { state, why, next_at }, super::types::now_ms()).unwrap_or(false))
            .await
            .unwrap_or(false);
        if moved {
            let sent = if state == PLACED { row.size } else { row.sent };
            if state == UPLOADING {
                self.emit(row, state, why, sent);
            } else {
                self.emit_end(row, state, why, sent).await;
            }
        }
    }

    fn writer(&self, roster_digest: Option<String>) -> Writer {
        Writer { device: self.device.clone(), master: self.master.clone(), roster_digest }
    }
}

// ── the event loop's entry ──────────────────────────────────────────────────

/// From `storage_nodes::tick` (30 s): the first tick of a device starts its placer, later
/// ticks wake it. The push fetch never ticks, so it never places.
pub(crate) fn tick(device: &NativeKeypair, local_master: &str, event_tx: &mpsc::Sender<NetworkEvent>, db_path: &str, db_passphrase: &str) {
    if stopped() {
        return;
    }
    let me = device.peer_id();
    let first = with(&me, |d| !std::mem::replace(&mut d.started, true));
    if !first {
        wake(&me);
        return;
    }
    let ctx = Ctx {
        device: device.clone(),
        device_id: me,
        master: local_master.to_owned(),
        event_tx: event_tx.clone(),
        db_path: db_path.to_owned(),
        db_pass: db_passphrase.to_owned(),
    };
    tokio::spawn(run(ctx));
}

/// Start (or wake) the placer for `device` right after a send queued a job.
pub(crate) fn queued(device: &str) {
    wake(device);
}

async fn run(ctx: Ctx) {
    let notify = with(&ctx.device_id, |d| d.notify.clone());
    start_cleanup(&ctx).await;
    loop {
        if stopped() || ctx.event_tx.is_closed() {
            break;
        }
        let next = schedule(&ctx).await;
        let wait = next.unwrap_or(IDLE_WAKE).min(IDLE_WAKE);
        let _ = tokio::time::timeout(wait, notify.notified()).await;
    }
    with(&ctx.device_id, |d| d.started = false);
}

/// At start: the queue's bounds, and a large send whose message row never came (F13)
/// loses its job, its files row and its at-rest copy.
async fn start_cleanup(ctx: &Ctx) {
    let dev = ctx.device_id.clone();
    let now = super::types::now_ms();
    let orphans = ctx
        .db(move |s| {
            let _ = s.prune_placements(&dev, now);
            s.placements_unbound_large(&dev, now - UNBOUND_LARGE_MS)
        })
        .await
        .unwrap_or_default();
    for (fid, path) in orphans {
        if stopped() {
            return;
        }
        drop_orphan_large(ctx, &fid, path).await;
    }
}

/// A large send whose message row never came (F13): its job, files row and copy go.
async fn drop_orphan_large(ctx: &Ctx, fid: &str, path: Option<String>) {
    let (dev, fid2) = (ctx.device_id.clone(), fid.to_owned());
    let dropped = ctx.db(move |s| s.drop_unbound_large(&dev, &fid2).is_ok()).await.unwrap_or(false);
    if dropped && let Some(p) = path {
        let _ = tokio::task::spawn_blocking(move || super::at_rest::remove(std::path::Path::new(&p))).await;
    }
    hollow_log!("[HOLLOW-NODE] {fid}: a large send that never reached its message was dropped");
}

/// A job whose post does not bind. The send writes the job before the DM row (signing
/// comes between), so a post with no row yet waits for it, up to F13's bound; any other
/// unbound post is dropped for good.
async fn unbound(ctx: &Ctx, row: &PlacementRow) {
    let fid = row.fid.clone();
    let rowless = ctx.db(move |s| s.awaiting_dm_row(&fid)).await.flatten();
    let now = super::types::now_ms();
    match rowless {
        Some(_) if now.saturating_sub(row.queued_at) <= UNBOUND_LARGE_MS => {
            let (dev, fid) = (ctx.device_id.clone(), row.fid.clone());
            let _ = ctx.db(move |s| s.placement_wait_for_row(&dev, &fid, now.saturating_add(ROW_WAIT_MS))).await;
        }
        Some(path) if row.lane == "large" => drop_orphan_large(ctx, &row.fid, path).await,
        _ => ctx.set(row, DROPPED, Some(WHY_UNBOUND), None).await,
    }
}

/// One look at the queue: start what is due; returns when to look again.
async fn schedule(ctx: &Ctx) -> Option<Duration> {
    transport_for(&ctx.device_id)?;
    let dev = ctx.device_id.clone();
    let master = ctx.master.clone();
    let (rows, own_id) = ctx
        .db(move |s| (s.placements_open(&dev), super::node_offer::own_node(s, &master).and_then(|n| n.node_id())))
        .await?;
    let now = super::types::now_ms();
    let mut next: Option<i64> = None;
    let mut soonest = |at: i64| next = Some(next.map_or(at, |n: i64| n.min(at)));
    let throttled = current_cap(&ctx.device_id).is_some();

    for row in &rows {
        if row.kind != "place" {
            continue;
        }
        if own_id.as_deref() != Some(row.node_id.as_str()) {
            cancel_running(&ctx.device_id, &row.fid);
            ctx.set(row, DROPPED, Some(WHY_NODE_CHANGED), None).await;
            continue;
        }
        let park = park_of(&ctx.device_id, &row.node_id);
        let waiting_why = park.as_ref().map(|p| p.why).or_else(|| (row.state == WAITING).then_some(WHY_UNREACHABLE));
        if now.saturating_sub(row.queued_at) > GIVE_UP_MS && (row.state == WAITING || park.is_some()) {
            let why = row.why.as_deref().and_then(static_why).or(waiting_why).unwrap_or(WHY_UNREACHABLE);
            ctx.set(row, FAILED, Some(why), None).await;
        }
    }

    // Tombstones: one request at a time, never blocking uploads.
    if !with(&ctx.device_id, |d| d.busy.contains("delete")) {
        let due = rows.iter().find(|r| r.kind != "place" && r.next_at.is_none_or(|t| t <= now) && !is_running(&ctx.device_id, &r.fid));
        if let Some(row) = due {
            with(&ctx.device_id, |d| d.busy.insert("delete"));
            tokio::spawn(run_tombstone(ctx.clone(), row.clone()));
        }
    }
    for r in rows.iter().filter(|r| r.kind != "place") {
        if let Some(t) = r.next_at.filter(|t| *t > now) {
            soonest(t);
        }
    }

    for lane in ["small", "large"] {
        if with(&ctx.device_id, |d| d.busy.contains(lane)) {
            continue;
        }
        if lane == "large" && throttled && with(&ctx.device_id, |d| d.busy.contains("small")) {
            continue;
        }
        let mut pick = None;
        for row in rows.iter().filter(|r| r.kind == "place" && r.lane == lane && own_id.as_deref() == Some(r.node_id.as_str())) {
            if is_running(&ctx.device_id, &row.fid) || row.state == FAILED {
                continue;
            }
            if let Some(t) = with(&ctx.device_id, |d| d.cooldown.get(&row.fid).copied()).filter(|t| *t > now) {
                soonest(t);
                continue;
            }
            if let Some(p) = park_of(&ctx.device_id, &row.node_id) {
                match p.until_ms {
                    Some(t) if t <= now => probe_parked(ctx, &row.node_id),
                    Some(t) => soonest(t),
                    None => {}
                }
                continue;
            }
            match row.next_at {
                Some(t) if t > now => soonest(t),
                _ => {
                    pick = Some(row.clone());
                    break;
                }
            }
        }
        if let Some(row) = pick {
            let flag = Arc::new(AtomicBool::new(false));
            with(&ctx.device_id, |d| {
                d.busy.insert(lane);
                d.running.insert(row.fid.clone(), flag.clone());
            });
            tokio::spawn(run_job(ctx.clone(), row, lane, flag));
        }
    }
    next.map(|t| Duration::from_millis(t.saturating_sub(now).max(0) as u64))
}

fn static_why(w: &str) -> Option<&'static str> {
    [WHY_UNREACHABLE, WHY_FULL, WHY_DAILY, WHY_REFUSED, WHY_KEY_CHANGED, WHY_TOO_BIG, WHY_LOCAL].into_iter().find(|s| *s == w)
}

fn is_running(device: &str, fid: &str) -> bool {
    with(device, |d| d.running.contains_key(fid))
}

fn cancel_running(device: &str, fid: &str) {
    with(device, |d| {
        if let Some(f) = d.running.get(fid) {
            f.store(true, Ordering::SeqCst);
        }
    });
}

fn own_target(node_id: &str, node: &NodeAddr) -> Option<NodeTarget> {
    (node.node_id().as_deref() == Some(node_id)).then(|| NodeTarget { addr: node.clone(), own: true })
}

/// A parked node whose wait ended gets ONE status probe; the lanes resume when it clears.
fn probe_parked(ctx: &Ctx, node_id: &str) {
    if !with(&ctx.device_id, |d| d.probing.insert(node_id.to_owned())) {
        return;
    }
    let (ctx, node_id) = (ctx.clone(), node_id.to_owned());
    tokio::spawn(async move {
        let master = ctx.master.clone();
        let node = ctx.db(move |s| super::node_offer::own_node(s, &master)).await.flatten();
        let target = node.as_ref().and_then(|n| own_target(&node_id, n));
        let verdict = match (target, transport_for(&ctx.device_id)) {
            (Some(t), Some(tr)) if !stopped() => Some(tr.status(&t).await.map(|f| f.accepting).map_err(NodeAnswer::Hbp)),
            _ => None,
        };
        if matches!(verdict, Some(Ok(true))) {
            // The rows that waited for this node are due again with it.
            let (dev, n) = (ctx.device_id.clone(), node_id.clone());
            let _ = ctx.db(move |s| s.placements_node_resumed(&dev, &n)).await;
        }
        with(&ctx.device_id, |d| {
            d.probing.remove(&node_id);
            match verdict {
                Some(Ok(true)) => {
                    d.parks.remove(&node_id);
                }
                Some(Ok(false)) => {
                    park_in(d, &node_id, &NodeAnswer::NotAccepting, None);
                }
                Some(Err(a)) => {
                    park_in(d, &node_id, &a, None);
                }
                None => {}
            }
            d.notify.notify_one();
        });
    });
}

fn jitter_ms() -> i64 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    i64::from(u32::from_le_bytes(b)) % (DAILY_JITTER_MAX_MS + 1)
}

/// Apply a node-wide step to the park book; returns the step taken.
fn park_in(d: &mut Device, node_id: &str, a: &NodeAnswer, node_now_s: Option<i64>) -> Step {
    let prev = d.parks.get(node_id).map_or(0, |p| p.backoff_ms);
    let backoff = next_backoff(prev);
    let step = match next_step(a, node_now_s, backoff, jitter_ms()) {
        // Still no clock after a status: wait the ladder, then ask again.
        Step::StatusFirst => Step::Park { why: WHY_DAILY, wait_ms: Some(backoff) },
        s => s,
    };
    if let Step::Park { why, wait_ms } = &step {
        let until_ms = wait_ms.map(|w| super::types::now_ms().saturating_add(w));
        d.parks.insert(node_id.to_owned(), Park { why, until_ms, backoff_ms: backoff });
    }
    step
}

// ── one placement ───────────────────────────────────────────────────────────

async fn run_job(ctx: Ctx, row: PlacementRow, lane: &'static str, cancel: Arc<AtomicBool>) {
    place_one(&ctx, &row, lane, cancel).await;
    close_hold(&ctx, &row).await;
    with(&ctx.device_id, |d| {
        d.busy.remove(lane);
        d.running.remove(&row.fid);
        d.cooldown.retain(|_, t| *t > super::types::now_ms());
        d.cooldown.insert(row.fid.clone(), super::types::now_ms().saturating_add(COOLDOWN_MS));
        if lane == "small" {
            d.small_idle.notify_waiters();
        }
        d.notify.notify_one();
    });
}

/// A job that told the app it uploads ends with a terminal state, whatever ended it: a hide's
/// tombstone, `kill_file_blob` or a prune takes the row and moves nothing, and a held Android
/// process would never be let go. The store says which; a row still open waits for its next
/// start, so the app hears `waiting`. Nothing after a wipe.
async fn close_hold(ctx: &Ctx, row: &PlacementRow) {
    if stopped() || !with(&ctx.device_id, |d| d.told.contains(&row.fid)) {
        return;
    }
    let (dev, fid) = (ctx.device_id.clone(), row.fid.clone());
    let now = ctx.db(move |s| s.placement_row(&dev, &fid)).await;
    let (state, why, sent) = match &now {
        Some(Some(r)) if r.kind == "place" => match r.state.as_str() {
            PLACED => (PLACED, None, row.size),
            FAILED | DROPPED | WAITING => (r.state.as_str(), r.why.as_deref(), r.sent),
            _ => (WAITING, r.why.as_deref(), r.sent),
        },
        Some(Some(r)) => (DROPPED, None, r.sent),
        Some(None) => (DROPPED, None, row.sent),
        // The store cannot say: the hold ends all the same, the row keeps its state.
        None => (WAITING, None, row.sent),
    };
    ctx.emit_end(row, state, why, sent).await;
}

/// Everything one start does, in order (D4).
async fn place_one(ctx: &Ctx, row: &PlacementRow, lane: &'static str, cancel: Arc<AtomicBool>) {
    if stopped() || cancel.load(Ordering::SeqCst) {
        return;
    }
    let Some(transport) = transport_for(&ctx.device_id) else { return };
    let (master, fid) = (ctx.master.clone(), row.fid.clone());
    let Some((node, bound, file, digest)) = ctx
        .db(move |s| {
            (
                super::node_offer::own_node(s, &master),
                super::blob_ref::bound_blob(s, &master, &fid),
                s.get_file_metadata(&fid).ok().flatten(),
                super::roster_book::load(s, &master).map(|r| r.digest()),
            )
        })
        .await
    else {
        return;
    };
    let Some(target) = node.as_ref().and_then(|n| own_target(&row.node_id, n)) else {
        ctx.set(row, DROPPED, Some(WHY_NODE_CHANGED), None).await;
        return;
    };
    // The ref names the key; the row names only the index (C1).
    let Some(r) = bound else {
        return unbound(ctx, row).await;
    };
    let material = (BlobId::parse(&r.id), BlobKey::parse(&r.key), NoncePrefix::parse(&r.nonce));
    let (Ok(id), Ok(key), Ok(prefix)) = material else {
        ctx.set(row, DROPPED, Some(WHY_UNBOUND), None).await;
        return;
    };
    if BlobId::of_index(&row.idx) != id {
        ctx.set(row, DROPPED, Some(WHY_UNBOUND), None).await;
        return;
    }
    // `final_file_path` creates the files folder: never after a wipe.
    if stopped() {
        return;
    }
    let path = file
        .as_ref()
        .and_then(|f| f.disk_path.clone().map(PathBuf::from))
        .or_else(|| file.as_ref().map(|f| super::file_transfer::final_file_path(&f.file_id, &f.file_ext)));
    let src_len = match path.clone() {
        Some(p) => tokio::task::spawn_blocking(move || super::at_rest::plaintext_len(&p).ok()).await.ok().flatten(),
        None => None,
    };
    let (Some(path), Some(len)) = (path, src_len) else {
        ctx.set(row, FAILED, Some(WHY_LOCAL), None).await;
        return;
    };
    if len != r.size {
        ctx.set(row, FAILED, Some(WHY_LOCAL), None).await;
        return;
    }
    let src = match ResealSource::new(&id, &key, &prefix, r.size, row.idx.clone(), path, cancel.clone()) {
        Ok(s) => Arc::new(s),
        Err(_) => {
            ctx.set(row, FAILED, Some(WHY_LOCAL), None).await;
            return;
        }
    };
    let index = match super::blob::BlobIndex::verify(&id, row.idx.clone()) {
        Ok(i) => i,
        Err(_) => {
            ctx.set(row, FAILED, Some(WHY_LOCAL), None).await;
            return;
        }
    };

    // A fresh status that takes writes, and a reservation that can ever fit (F10).
    let facts = match transport.status(&target).await {
        Ok(f) => f,
        Err(e) => return answer(ctx, row, &target, NodeAnswer::Hbp(e)).await,
    };
    if stopped() || cancel.load(Ordering::SeqCst) {
        return;
    }
    let reserve = super::blob_send::reservation(r.size).unwrap_or(u64::MAX);
    let over = facts.max_file_bytes.is_some_and(|l| super::blob::padded_len(r.size) > l)
        || reserve > facts.quota_bytes
        || facts.byte_caps.iter().any(|c| reserve > *c);
    if over {
        return answer(ctx, row, &target, NodeAnswer::OverCap).await;
    }
    if !facts.accepting {
        return answer(ctx, row, &target, NodeAnswer::NotAccepting).await;
    }

    // HEAD first: a blob the node already holds whole is placed with no upload (F12a).
    match transport.head(&target, &id).await {
        Ok(Some(held)) if held == src.len() => return finish_placed(ctx, row, &target, &id).await,
        Ok(_) => {}
        Err(e) => return answer(ctx, row, &target, NodeAnswer::Hbp(e)).await,
    }
    if stopped() || cancel.load(Ordering::SeqCst) {
        return;
    }
    ctx.set(row, UPLOADING, None, None).await;
    let mut resume = row.mp_json.as_deref().and_then(mp_from_json);
    let obs = Arc::new(JobObserver::new(ctx, row, lane, cancel.clone(), src.clone()));
    let writer = ctx.writer(digest);
    obs.take_turn().await;
    let out = transport.put(&target, &writer, &index, src.clone(), &mut resume, obs.clone()).await;
    match out {
        Ok(_) => {
            finish_placed(ctx, row, &target, &id).await
        }
        Err(_) if stopped() => {}
        Err(_) if cancel.load(Ordering::SeqCst) && !src.failed() => {}
        Err(_) if src.failed() => ctx.set(row, FAILED, Some(WHY_LOCAL), None).await,
        // Our own throttle slowed the body under the node's floor: this job waits, the node
        // is not parked for everyone.
        Err(HbpError::Unreachable(_)) if obs.throttled.load(Ordering::SeqCst) => {
            ctx.set(row, WAITING, None, Some(super::types::now_ms().saturating_add(BODY_CUT_WAIT_MS))).await
        }
        Err(e) => answer(ctx, row, &target, NodeAnswer::Hbp(e)).await,
    }
}

/// The node holds the blob: `placed` only while the post still binds (C3). What landed is
/// deleted again only for a post deleted for everyone meanwhile; a prune, an expiry or a
/// stripped ref keeps it there (R-SN-32), and the job ends with no row.
async fn finish_placed(ctx: &Ctx, row: &PlacementRow, target: &NodeTarget, id: &BlobId) {
    // The check and its outcome are one write transaction, retried while the store cannot
    // answer: a hide landing between a "binds" and `placed` would find an open upload and
    // queue an abort for a blob that is already whole.
    let mut landed = None;
    for attempt in 1..=FINISH_TRIES {
        let (master, dev, fid, node_id, blob) = (ctx.master.clone(), ctx.device_id.clone(), row.fid.clone(), row.node_id.clone(), id.hex());
        landed = ctx
            .db(move |s| {
                s.placement_tx(|s| {
                    if super::blob_ref::bound_blob(s, &master, &fid).is_some() {
                        #[cfg(test)]
                        if let Some(hook) = AFTER_BIND_CHECK.lock().unwrap_or_else(|p| p.into_inner()).take() {
                            hook();
                        }
                        let set = PlacementSet { state: PLACED, why: None, next_at: None };
                        return s.placement_set(&dev, &fid, &set, super::types::now_ms()).map(Landed::Placed);
                    }
                    if s.landed_blob_goes(&dev, &fid)? && !s.placement_add_tombstone(&dev, &fid, &node_id, &blob, super::types::now_ms()) {
                        return Err("tombstone".into());
                    }
                    Ok(Landed::Unbound)
                })
                .ok()
            })
            .await
            .flatten();
        if landed.is_some() || stopped() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250 * attempt as u64)).await;
    }
    match landed {
        Some(Landed::Placed(moved)) => {
            if moved {
                ctx.emit_end(row, PLACED, None, row.size).await;
            }
            with(&ctx.device_id, |d| {
                if let Some(n) = target.addr.node_id() {
                    d.parks.remove(&n);
                }
            });
            read_figures_after(ctx, target);
        }
        Some(Landed::Unbound) => {}
        None => hollow_log!("[HOLLOW-STORAGE] a landed blob's placement could not be settled; its row stays for the next start"),
    }
}

/// The box repeats one status for five seconds: read sooner after an upload, its figures can
/// be those from before it.
const FIGURES_WAIT: Duration = Duration::from_secs(6);

/// An upload took space on our box: its status is read again, once for all that land until
/// then, and the app re-reads what it shows of it.
fn read_figures_after(ctx: &Ctx, target: &NodeTarget) {
    if with(&ctx.device_id, |d| std::mem::replace(&mut d.figures_due, true)) {
        return;
    }
    let (ctx, target) = (ctx.clone(), target.clone());
    tokio::spawn(async move {
        tokio::time::sleep(FIGURES_WAIT).await;
        // Before the ask: what lands during it may be missing from the answer.
        with(&ctx.device_id, |d| d.figures_due = false);
        let Some(transport) = transport_for(&ctx.device_id).filter(|_| !stopped()) else { return };
        let _ = transport.status(&target).await;
        let ev = NetworkEvent::NodeLinkChanged { peer: ctx.master.clone() };
        let _ = tokio::time::timeout(END_SEND_WAIT, ctx.event_tx.send(ev)).await;
    });
}

/// What `finish_placed`'s store hop decided; `Placed` says whether the row moved.
enum Landed {
    Placed(bool),
    Unbound,
}

/// Store hops `finish_placed` tries before it leaves a landed blob's row as it was.
const FINISH_TRIES: u32 = 5;

/// A node answer to one job: node-wide answers park the node; the job waits or fails.
async fn answer(ctx: &Ctx, row: &PlacementRow, target: &NodeTarget, a: NodeAnswer) {
    let node_now = super::storage_nodes::node_now_s(&target.addr);
    let step = with(&ctx.device_id, |d| match next_step(&a, node_now, 0, 0) {
        Step::Fail(w) => Step::Fail(w),
        _ => park_in(d, &row.node_id, &a, node_now),
    });
    match step {
        Step::Fail(why) => ctx.set(row, FAILED, Some(why), None).await,
        Step::Park { why, wait_ms } => {
            let next_at = wait_ms.map(|w| super::types::now_ms().saturating_add(w));
            ctx.set(row, WAITING, Some(why), next_at).await
        }
        Step::StatusFirst => {}
    }
}

fn mp_from_json(s: &str) -> Option<Multipart> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let upload = v.get("upload")?.as_str()?;
    if upload.len() != 32 || !upload.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    Some(Multipart { upload: upload.to_owned(), part_size: v.get("part_size")?.as_u64()?, parts: v.get("parts")?.as_u64()? })
}

fn mp_to_json(mp: &Multipart) -> String {
    serde_json::json!({ "upload": mp.upload, "part_size": mp.part_size, "parts": mp.parts }).to_string()
}

// ── the observer: resume point, progress, cancel, pace ─────────────────────

struct JobObserver {
    ctx: Ctx,
    row: PlacementRow,
    lane: &'static str,
    cancel: Arc<AtomicBool>,
    src: Arc<ResealSource>,
    done: AtomicU64,
    body: AtomicU64,
    last_emit: Mutex<Option<Instant>>,
    bucket: Arc<Bucket>,
    small_idle: Arc<Notify>,
    /// This job's body turn while it holds one.
    turn: Mutex<Option<BodyTurn>>,
    /// A body of this job started or went at the call's pace.
    throttled: AtomicBool,
    /// When the body on its way started, while no call has slowed it.
    free_since: Mutex<Option<Instant>>,
}

impl JobObserver {
    fn new(ctx: &Ctx, row: &PlacementRow, lane: &'static str, cancel: Arc<AtomicBool>, src: Arc<ResealSource>) -> JobObserver {
        let (bucket, small_idle) = with(&ctx.device_id, |d| (d.bucket.clone(), d.small_idle.clone()));
        JobObserver {
            ctx: ctx.clone(),
            row: row.clone(),
            lane,
            cancel,
            src,
            done: AtomicU64::new(0),
            body: AtomicU64::new(0),
            last_emit: Mutex::new(None),
            bucket,
            small_idle,
            turn: Mutex::new(None),
            throttled: AtomicBool::new(false),
            free_since: Mutex::new(None),
        }
    }

    fn slowed(&self) {
        self.throttled.store(true, Ordering::SeqCst);
        *self.free_since.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Takes this job's body turn unless it holds one.
    async fn take_turn(&self) {
        if self.turn.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
            return;
        }
        let t = body_turn(&self.ctx.device_id, || self.cancelled()).await;
        if current_cap(&self.ctx.device_id).is_some() {
            self.slowed();
        }
        *self.turn.lock().unwrap_or_else(|p| p.into_inner()) = Some(t);
    }

    fn end_turn(&self) {
        drop(self.turn.lock().unwrap_or_else(|p| p.into_inner()).take());
    }

    fn progress(&self) {
        // A late `uploading` after a cancel would hold the app again with no end after it.
        if self.cancelled() {
            return;
        }
        let sent = (self.done.load(Ordering::SeqCst) + self.body.load(Ordering::SeqCst)).min(self.row.size);
        let now = Instant::now();
        {
            let mut last = self.last_emit.lock().unwrap_or_else(|p| p.into_inner());
            if last.is_some_and(|t| now.saturating_duration_since(t) < PROGRESS_EVERY) {
                return;
            }
            *last = Some(now);
        }
        self.ctx.emit(&self.row, UPLOADING, None, sent);
        let (dev, fid) = (self.ctx.device_id.clone(), self.row.fid.clone());
        let (p, q) = (self.ctx.db_path.clone(), self.ctx.db_pass.clone());
        tokio::task::spawn_blocking(move || {
            if let Ok(s) = MessageStore::lease(&p, &q) {
                s.placement_set_sent(&dev, &fid, sent);
            }
        });
    }
}

impl UploadObserver for JobObserver {
    fn started<'a>(&'a self, mp: &'a Multipart) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        let json = mp_to_json(mp);
        Box::pin(async move {
            let (dev, fid) = (self.ctx.device_id.clone(), self.row.fid.clone());
            match self.ctx.db(move |s| s.placement_set_mp(&dev, &fid, Some(&json))).await {
                Some(Ok(true)) => Ok(()),
                _ => Err("the resume point was not saved".into()),
            }
        })
    }

    fn part_done(&self, _n: u64, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::SeqCst);
        self.body.store(0, Ordering::SeqCst);
        self.progress();
    }

    fn sent(&self, bytes: u64) {
        self.body.store(bytes, Ordering::SeqCst);
        self.progress();
    }

    fn cancelled(&self) -> bool {
        stopped() || self.cancel.load(Ordering::SeqCst) || self.src.failed()
    }

    fn pace(&self, n: u64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let (rate, _) = blob_pace::body_plan(current_cap(&self.ctx.device_id), 0);
        if rate.is_some() {
            self.slowed();
        }
        with(&self.ctx.device_id, |d| d.throttle.note_sent(n, Instant::now()));
        let wait = self.bucket.charge(n, rate, Instant::now());
        Box::pin(async move {
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        })
    }

    fn before_body(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.take_turn().await;
            let free = current_cap(&self.ctx.device_id).is_none();
            *self.free_since.lock().unwrap_or_else(|p| p.into_inner()) = free.then(Instant::now);
        })
    }

    fn between_bodies(&self, bytes: u64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        // Each body the node took teaches the speed: a call can start hours into the first
        // large file.
        if let Some(at) = self.free_since.lock().unwrap_or_else(|p| p.into_inner()).take() {
            with(&self.ctx.device_id, |d| d.throttle.note_body(bytes, at.elapsed()));
        }
        Box::pin(async move {
            // The gap is the device's: no other body runs in it, so the average is the cap.
            let (_, gap) = blob_pace::body_plan(current_cap(&self.ctx.device_id), bytes);
            if !gap.is_zero() {
                tokio::time::sleep(gap).await;
            }
            self.end_turn();
            // While throttled, photos go first: the large lane starts no new body while
            // the small lane works (after its last body there is none to hold back).
            let last = self.done.load(Ordering::SeqCst).max(bytes) >= self.src.len();
            while self.lane == "large"
                && !last
                && !self.cancelled()
                && current_cap(&self.ctx.device_id).is_some()
                && with(&self.ctx.device_id, |d| d.busy.contains("small"))
            {
                let _ = tokio::time::timeout(Duration::from_secs(5), self.small_idle.notified()).await;
            }
        })
    }

    fn piece_size(&self) -> u64 {
        if current_cap(&self.ctx.device_id).is_some() { blob_pace::THROTTLED_PIECE } else { CHUNK_PLAIN }
    }
}

// ── tombstones (F7) ─────────────────────────────────────────────────────────

async fn run_tombstone(ctx: Ctx, row: PlacementRow) {
    tombstone_one(&ctx, &row).await;
    with(&ctx.device_id, |d| {
        d.busy.remove("delete");
        d.notify.notify_one();
    });
}

/// DELETE a hidden post's blob (or abort its upload) on the node it went to. Only the
/// node the tombstone names, and only while it is still our own node.
async fn tombstone_one(ctx: &Ctx, queued: &PlacementRow) {
    if stopped() {
        return;
    }
    let Some(transport) = transport_for(&ctx.device_id) else { return };
    let (master, dev, fid) = (ctx.master.clone(), ctx.device_id.clone(), queued.fid.clone());
    // Read again: the scheduler's list can predate a tombstone written over this one (an
    // upload that landed whole after its abort was queued turns it into a delete).
    let Some((node, digest, Some(row))) = ctx
        .db(move |s| {
            (
                super::node_offer::own_node(s, &master),
                super::roster_book::load(s, &master).map(|r| r.digest()),
                s.placement_tombstone(&dev, &fid),
            )
        })
        .await
    else {
        return;
    };
    let forget = |row: PlacementRow| {
        let dev = ctx.device_id.clone();
        ctx.db(move |s| s.placement_forget(&dev, &row))
    };
    let (dev, fid) = (ctx.device_id.clone(), row.fid.clone());
    let Some(target) = node.as_ref().and_then(|n| own_target(&row.node_id, n)) else {
        // Not our node any more: no pass of ours is shown to it (R2).
        let _ = forget(row).await;
        return;
    };
    let Some(id) = row.blob_id.as_deref().and_then(|b| BlobId::parse(b).ok()) else {
        let _ = forget(row).await;
        return;
    };
    let w = ctx.writer(digest);
    let res = match (row.kind.as_str(), row.mp_json.as_deref().and_then(mp_from_json)) {
        ("abort", Some(mp)) => match transport.abort(&target, &w, &id, &mp.upload).await {
            // No such upload: it may have committed whole (a lost completion answer, a stop
            // before `placed`), so the blob itself goes too before the tombstone is forgotten.
            Ok(false) => transport.delete(&target, &w, &id).await,
            other => other,
        },
        _ => transport.delete(&target, &w, &id).await,
    };
    match res {
        Ok(_) | Err(HbpError::Gone) => {
            let _ = forget(row).await;
        }
        Err(_) if stopped() => {}
        Err(_) => {
            let wait = next_backoff(BACKOFF_FIRST_MS << row.tries.clamp(0, 6));
            let at = super::types::now_ms().saturating_add(wait);
            let _ = ctx.db(move |s| s.placement_tombstone_wait(&dev, &fid, at)).await;
        }
    }
}

// ── health (D11) ────────────────────────────────────────────────────────────

/// A health verdict handed back to the event loop to send: the leading device's on our
/// node (`owner` None), or a real download's on a friend's node (`owner` = that friend).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HealthSend {
    /// The address tried; a verdict says nothing of any other.
    pub addr: super::node_offer::NodeAddr,
    pub ok: bool,
    pub owner: Option<String>,
}

/// The owner probes at most this often.
const HEALTH_PROBE_MS: i64 = 3_600_000;
/// An unchanged verdict is sent to one device again this often.
const HEALTH_RESEND_MS: i64 = 6 * 3_600_000;
/// Verdicts kept at most, and stamps held before the spent ones go.
const HEALTH_KEPT: usize = 512;
/// Blobs one probe HEADs.
pub(crate) const HEALTH_SAMPLE: usize = 3;

#[derive(Default)]
struct HealthBook {
    probed_at: HashMap<String, i64>,
    /// Each device's last verdict on each node (keyed by `HealthSend::owner`) and when it
    /// was found: whoever was away for it hears it later.
    kept: HashMap<(String, Option<String>), (HealthSend, i64)>,
    /// What we last told each device, by (ours, theirs, whether about our node).
    told: HashMap<(String, String, bool), (HealthSend, i64)>,
}

fn health_book() -> &'static Mutex<HealthBook> {
    static B: OnceLock<Mutex<HealthBook>> = OnceLock::new();
    B.get_or_init(Default::default)
}

/// Whether `device` (already the leading device) probes now: hourly at most.
pub(crate) fn health_due(device: &str, now_ms: i64) -> bool {
    let mut b = health_book().lock().unwrap_or_else(|p| p.into_inner());
    if b.probed_at.get(device).is_some_and(|t| now_ms.saturating_sub(*t) < HEALTH_PROBE_MS) {
        return false;
    }
    b.probed_at.insert(device.to_owned(), now_ms);
    true
}

/// Keep a verdict just found, in the place of the last one on that node.
pub(crate) fn keep_health(device: &str, send: HealthSend, now_ms: i64) {
    let mut b = health_book().lock().unwrap_or_else(|p| p.into_inner());
    let key = (device.to_owned(), send.owner.clone());
    if b.kept.len() >= HEALTH_KEPT && !b.kept.contains_key(&key) {
        let oldest = b.kept.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone());
        oldest.and_then(|k| b.kept.remove(&k));
    }
    b.kept.insert(key, (send, now_ms));
}

/// The verdicts `device` keeps, each with its age: all of them, or only those `friend` may
/// hear. A look at our own node counts until the next one is due; what a download found
/// stands until another download.
pub(crate) fn kept_health(device: &str, friend: Option<&str>, now_ms: i64) -> Vec<(HealthSend, u64)> {
    let b = health_book().lock().unwrap_or_else(|p| p.into_inner());
    b.kept
        .iter()
        .filter(|((d, owner), _)| d == device && (friend.is_none() || owner.is_none() || owner.as_deref() == friend))
        .map(|(_, (send, at))| (send.clone(), now_ms.saturating_sub(*at).max(0)))
        .filter(|(send, age)| send.owner.is_some() || *age < HEALTH_PROBE_MS)
        .map(|(send, age)| (send, age.unsigned_abs()))
        .collect()
}

/// Whether `to` has yet to hear this verdict: it heard none, another one, or this one six
/// hours ago.
pub(crate) fn health_unheard(device: &str, to: &str, send: &HealthSend, now_ms: i64) -> bool {
    let b = health_book().lock().unwrap_or_else(|p| p.into_inner());
    b.told
        .get(&(device.to_owned(), to.to_owned(), send.owner.is_none()))
        .is_none_or(|(told, at)| told != send || !(0..HEALTH_RESEND_MS).contains(&now_ms.saturating_sub(*at)))
}

/// `to` was sent this verdict.
pub(crate) fn note_health_told(device: &str, to: &str, send: &HealthSend, now_ms: i64) {
    let mut b = health_book().lock().unwrap_or_else(|p| p.into_inner());
    if b.told.len() >= HEALTH_KEPT {
        b.told.retain(|_, (_, at)| (0..HEALTH_RESEND_MS).contains(&now_ms.saturating_sub(*at)));
    }
    b.told.insert((device.to_owned(), to.to_owned(), send.owner.is_none()), (send.clone(), now_ms));
}

#[cfg(test)]
pub(crate) fn forget_health_for_test(device: &str) {
    let mut b = health_book().lock().unwrap_or_else(|p| p.into_inner());
    b.probed_at.remove(device);
    b.kept.retain(|(d, _), _| d != device);
    b.told.retain(|(d, _, _), _| d != device);
}

#[cfg(test)]
pub(crate) fn forget_told_for_test(device: &str) {
    health_book().lock().unwrap_or_else(|p| p.into_inner()).told.retain(|(d, _, _), _| d != device);
}

/// What one health probe asks of the node: up to three of our own BOUND blobs drawn at
/// random over every conversation (never grouped by one, F9), as (id, ciphertext length).
pub(crate) fn health_sample(store: &MessageStore, local_master: &str, node_id: &str) -> Vec<(BlobId, u64)> {
    store
        .own_blob_fids_random(64)
        .into_iter()
        .filter_map(|fid| super::blob_ref::bound_blob(store, local_master, &fid))
        .filter(|r| r.nodes.iter().any(|n| n == node_id))
        .filter_map(|r| {
            let id = BlobId::parse(&r.id).ok()?;
            let len = super::blob::Geometry::for_size(r.size).ok()?.cipher_len();
            Some((id, len))
        })
        .take(HEALTH_SAMPLE)
        .collect()
}

/// The owner's verdict (D11): our node answers a signed status, takes writes, and holds
/// the sampled blobs at their lengths. `None` without a node or a client.
pub(crate) async fn probe_health(device: &str, local_master: &str, db_path: &str, db_passphrase: &str) -> Option<HealthSend> {
    if stopped() {
        return None;
    }
    let (m, p, q) = (local_master.to_owned(), db_path.to_owned(), db_passphrase.to_owned());
    let (addr, sample) = tokio::task::spawn_blocking(move || {
        let s = MessageStore::lease(&p, &q).ok()?;
        let node = super::node_offer::own_node(&s, &m)?;
        let id = node.node_id()?;
        let sample = health_sample(&s, &m, &id);
        Some((node, sample))
    })
    .await
    .ok()
    .flatten()?;
    let client = health_client(device)?;
    let h = client.probe_health(&NodeTarget { addr: addr.clone(), own: true }, &sample).await;
    Some(HealthSend { addr, ok: h.answers && h.accepting && h.holds != Some(false), owner: None })
}

#[cfg(not(test))]
fn health_client(_device: &str) -> Option<HbpClient> {
    Some(super::hbp_client::shared())
}

#[cfg(test)]
fn health_client(device: &str) -> Option<HbpClient> {
    health_clients().lock().unwrap_or_else(|p| p.into_inner()).get(device).cloned()
}

#[cfg(test)]
fn health_clients() -> &'static Mutex<HashMap<String, HbpClient>> {
    static C: OnceLock<Mutex<HashMap<String, HbpClient>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The HBP client a harness device probes its node with (tests only).
#[cfg(test)]
pub(crate) fn set_health_client(device: &str, c: Option<HbpClient>) {
    let mut m = health_clients().lock().unwrap_or_else(|p| p.into_inner());
    match c {
        Some(c) => m.insert(device.to_owned(), c),
        None => m.remove(device),
    };
}

#[cfg(test)]
#[path = "blob_place_tests.rs"]
mod tests;
