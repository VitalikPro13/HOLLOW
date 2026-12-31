//! HBP routes (plan section 5, S3 DESIGN_V2 A2-A8). Reads are open; every write
//! passes A6 in order (headers, node-time window, pass, counted device, pass and
//! request signatures, body binding, nonce, budgets) and a reservation before a
//! byte is kept, and every byte kept was hashed against the index the id commits to.

// Handlers answer refusals as finished responses; boxing them buys nothing here.
#![allow(clippy::result_large_err)]

use std::io::SeekFrom;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use base64::Engine;
use bytes::{Buf, Bytes};
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::Node;
use crate::blobfmt::{self, BlobId, CHUNK_CT, HASH};
use crate::envelope::{self, EnvRefusal, NonceErr};
use crate::node::hbp_auth::{self, AdminOp, BudgetKey, Refusal, WriteAuthority};
use crate::range::{self, RangeReq};
use crate::store::{Ask, Budget, Join, Kind, Leave, Store, StoreErr, tmp_path};

/// Largest single PUT body (plan section 5): 95 MiB.
pub const SINGLE_PUT_MAX: u64 = 95 * 1024 * 1024;
/// A multipart part is 16 whole ciphertext chunks, so each part verifies on its own.
pub const PART_SIZE: u64 = 16 * CHUNK_CT;
const CHUNKS_PER_PART: u64 = 16;
/// A body that sends nothing for this long is dropped and its reservation released.
pub const BODY_IDLE: Duration = Duration::from_secs(60);
const SLOT_WAIT: Duration = Duration::from_secs(30);
/// Admin bodies are at most 257 KiB of JSON: a short idle limit, and a short wait
/// for one of the few admin slots.
const ADMIN_IDLE: Duration = Duration::from_secs(10);
const ADMIN_SLOT_WAIT: Duration = Duration::from_secs(5);
const MAX_INDEX_HEADER: usize = 8192;
pub const IDLE_UPLOAD_SECS: u64 = crate::store::UPLOAD_IDLE_S;

/// On every answer, blobs included ([`finish_answer`]): a cache in front of the node would go on
/// serving a blob that was erased here.
const NO_STORE: &str = "private, no-store";

type Shared = Arc<Node>;

pub fn router(node: Shared) -> Router {
    Router::new()
        .route("/b/{name}", get(get_blob).head(get_blob).put(put_blob).delete(delete_blob))
        .route("/m/{name}", post(start_multipart))
        .route("/m/{name}/{upload}", delete(abort_multipart))
        .route("/m/{name}/{upload}/{part}", put(put_part).post(finish_multipart))
        .route("/status", get(status))
        .route("/admin/claim", post(admin_claim))
        .route("/admin/roster", post(push_roster).get(read_roster))
        // Personal scope has no remote configuration (A7): quota, limits and budgets are the operator's.
        .route("/admin/config", post(|| async { err(StatusCode::NOT_FOUND, "not_found") }))
        .fallback(|| async { err(StatusCode::NOT_FOUND, "not_found") })
        .layer(axum::middleware::from_fn_with_state(node.clone(), finish_answer))
        .with_state(node)
}

pub fn err(status: StatusCode, code: &'static str) -> Response {
    json(status, serde_json::json!({ "error": code }))
}

fn json(status: StatusCode, v: serde_json::Value) -> Response {
    let mut r = (status, v.to_string()).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

fn store_err(e: &StoreErr) -> Response {
    match e {
        StoreErr::DailyWrites => err(StatusCode::TOO_MANY_REQUESTS, "daily_writes"),
        StoreErr::DailyBytes => err(StatusCode::TOO_MANY_REQUESTS, "daily_bytes"),
        StoreErr::TooLarge => err(StatusCode::PAYLOAD_TOO_LARGE, "over_quota"),
        StoreErr::NoRoom => err(StatusCode::INSUFFICIENT_STORAGE, "no_room"),
        StoreErr::UploadersFull => err(StatusCode::CONFLICT, "uploaders_full"),
        StoreErr::Outstanding => err(StatusCode::TOO_MANY_REQUESTS, "uploads_pending"),
        StoreErr::Db(_) | StoreErr::Io(_) => {
            crate::info!("storage error: {}", e.describe());
            err(StatusCode::INTERNAL_SERVER_ERROR, "storage")
        }
    }
}

fn env_err(e: EnvRefusal) -> Response {
    crate::debug!("write refused: {e:?}");
    match e {
        EnvRefusal::Malformed => err(StatusCode::BAD_REQUEST, "bad_auth_header"),
        EnvRefusal::Unauthenticated => err(StatusCode::UNAUTHORIZED, "pass_required"),
        // The client re-reads the node's time from a fresh /status and retries once (A4).
        EnvRefusal::Time => err(StatusCode::UNAUTHORIZED, "time"),
    }
}

fn refusal(e: Refusal) -> Response {
    crate::debug!("write refused: {e:?}");
    match e {
        Refusal::Malformed | Refusal::BadRoster => err(StatusCode::BAD_REQUEST, "bad_pass"),
        Refusal::BodyMismatch => err(StatusCode::BAD_REQUEST, "body_hash"),
        Refusal::WrongNode => err(StatusCode::FORBIDDEN, "wrong_node"),
        Refusal::WrongScope => err(StatusCode::FORBIDDEN, "wrong_scope"),
        Refusal::NotYetValid | Refusal::Overlong => err(StatusCode::FORBIDDEN, "pass_time"),
        Refusal::Expired => err(StatusCode::FORBIDDEN, "pass_expired"),
        Refusal::NotCounted => err(StatusCode::FORBIDDEN, "not_counted"),
        Refusal::BadPassSignature | Refusal::BadRequestSignature => err(StatusCode::UNAUTHORIZED, "bad_signature"),
        Refusal::Unclaimed => err(StatusCode::FORBIDDEN, "unclaimed"),
        Refusal::AlreadyClaimed => err(StatusCode::CONFLICT, "claimed"),
        Refusal::BadToken => err(StatusCode::FORBIDDEN, "bad_token"),
        Refusal::RecoveryKey => err(StatusCode::FORBIDDEN, "recovery_key"),
        Refusal::PushRefused => err(StatusCode::FORBIDDEN, "push_refused"),
    }
}

/// Set once a request's device is established, so its response carries `Hbp-Roster`.
#[derive(Clone, Default)]
pub struct AuthFlag(Arc<std::sync::atomic::AtomicBool>);

/// The connection's peer address, for the pre-auth counter only.
#[derive(Clone, Copy)]
pub struct PeerIp(pub std::net::IpAddr);

/// What every authenticated route needs of the request beyond its body.
pub struct Ctx {
    path: String,
    query: String,
    flag: AuthFlag,
    ip: Option<std::net::IpAddr>,
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Ctx {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Ctx {
            // A5 signs the path and query exactly as sent.
            path: parts.uri.path().to_string(),
            query: parts.uri.query().unwrap_or("").to_string(),
            flag: parts.extensions.get::<AuthFlag>().cloned().unwrap_or_default(),
            ip: parts.extensions.get::<PeerIp>().map(|p| p.0),
        })
    }
}

/// Every answer of the router passes here last, a refusal by the framework itself included, so
/// no route can forget what an answer must carry.
async fn finish_answer(State(node): State<Shared>, mut req: Request, next: axum::middleware::Next) -> Response {
    let flag = AuthFlag::default();
    req.extensions_mut().insert(flag.clone());
    let mut r = next.run(req).await;
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    if flag.0.load(Ordering::Relaxed)
        && let Some(d) = node.authority().digest()
        && let Ok(v) = HeaderValue::from_str(&d)
    {
        r.headers_mut().insert("hbp-roster", v);
    }
    r
}

/// The established writer of one request, and what it signed, so a long body can be
/// judged again before it commits.
pub struct Authed {
    pub device: String,
    /// The device's public key: the uploader set's key.
    pub key: [u8; 32],
    pub lineage: String,
    pub budgets: Vec<Budget>,
    env: envelope::Envelope,
    method: &'static str,
    path: String,
    query: String,
    cl: u64,
}

/// A device removed while its body streamed commits nothing: the held roster is
/// asked again at the end, as at the start.
fn still_counted(node: &Shared, who: &Authed) -> bool {
    let req = who.env.request(who.method, &who.path, &who.query, who.cl, None);
    node.authority().judge(&req, (node.clock)() as i64).is_ok_and(|w| w.device == who.device)
}

fn not_counted(node: &Shared) -> Response {
    refused(node, err(StatusCode::FORBIDDEN, "not_counted"))
}

fn budgets_of(node: &Shared, keys: &[BudgetKey]) -> Vec<Budget> {
    let b = &node.cfg.budgets;
    keys.iter()
        .map(|k| match k {
            BudgetKey::Device(d) => Budget { key: format!("d:{d}"), bytes: b.device_bytes, writes: b.device_writes },
            BudgetKey::Lineage(l) => Budget { key: format!("l:{l}"), bytes: b.lineage_bytes, writes: b.lineage_writes },
            BudgetKey::Scope(s) => Budget { key: format!("s:{s}"), bytes: b.scope_bytes, writes: b.scope_writes },
        })
        .collect()
}

/// The address had its refusals for this hour. Its own word: `slow_down` frees up in seconds,
/// and the app tells people how long to wait.
fn locked_out() -> Response {
    err(StatusCode::TOO_MANY_REQUESTS, "too_many_refused")
}

fn preauth_refused(node: &Shared, ctx: &Ctx, now: i64, r: Response) -> Response {
    node.preauth.refused(ctx.ip, now);
    refused(node, r)
}

/// A6 for blob, multipart, delete and roster reads: steps 1-2 here, 3-7 in the
/// shared authority, then 8 (nonce) and 9 (one write against every budget).
async fn authorize(node: &Shared, ctx: &Ctx, headers: &HeaderMap, method: &'static str, cl: u64) -> Result<Authed, Response> {
    let now = (node.clock)() as i64;
    if node.preauth.blocked(ctx.ip, now) {
        return Err(refused(node, locked_out()));
    }
    let env = envelope::parse(headers, now).map_err(|e| preauth_refused(node, ctx, now, env_err(e)))?;
    let req = env.request(method, &ctx.path, &ctx.query, cl, None);
    let writer = node.authority().judge(&req, now).map_err(|e| preauth_refused(node, ctx, now, refusal(e)))?;
    let key = crate::crypto::safety_number::pubkey_from_peer_id(&writer.device)
        .ok_or_else(|| refused(node, err(StatusCode::BAD_REQUEST, "bad_pass")))?;
    match node.nonces.check_and_insert(&writer.device, &env.nonce, env.time, now) {
        Ok(()) => {}
        Err(NonceErr::Replay) => return Err(refused(node, err(StatusCode::UNAUTHORIZED, "replay"))),
        Err(NonceErr::Full) => return Err(refused(node, err(StatusCode::TOO_MANY_REQUESTS, "nonce_cache_full"))),
    }
    ctx.flag.0.store(true, Ordering::Relaxed);
    let budgets = budgets_of(node, &writer.budgets);
    let lineage = lineage_of(&writer.budgets, &writer.device);
    let charge = budgets.clone();
    db(node, move |s| s.count_write(&charge, crate::store::day_of(now as u64)))
        .await
        .map_err(|e| refused(node, store_err(&e)))?;
    Ok(Authed {
        device: writer.device,
        key,
        lineage,
        budgets,
        env,
        method,
        path: ctx.path.clone(),
        query: ctx.query.clone(),
        cl,
    })
}

fn lineage_of(keys: &[BudgetKey], device: &str) -> String {
    keys.iter()
        .find_map(|k| if let BudgetKey::Lineage(l) = k { Some(l.clone()) } else { None })
        .unwrap_or_else(|| device.to_string())
}

/// Runs a store operation on the blocking pool under the one store lock, in the order asked:
/// the lock alone could go to the same long job step after step while a read waits.
pub async fn db<T: Send + 'static>(node: &Shared, f: impl FnOnce(&mut Store) -> T + Send + 'static) -> T {
    let (store, turn) = (node.store.clone(), node.store_turn.clone());
    // A task of its own: a release asked for by a request that is dropped while it waits
    // still happens.
    let task = tokio::spawn(async move {
        let turn = turn.lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s)
        })
        .await
    });
    match task.await {
        Ok(Ok(v)) => v,
        // A panic inside a store call is a bug; the lock is poisoned-tolerant, the request fails.
        _ => std::panic::panic_any("store task failed"),
    }
}

/// Reserves room for an upload. A full node makes that room in steps, and whoever waits for
/// the store has a turn between them.
pub(crate) async fn reserve(node: &Shared, ask: Ask) -> Result<(), StoreErr> {
    let ask = Arc::new(ask);
    loop {
        let a = ask.clone();
        if db(node, move |s| s.reserve_step(&a)).await?.reserved {
            return Ok(());
        }
    }
}

fn refused(node: &Shared, r: Response) -> Response {
    node.stats.refused.fetch_add(1, Ordering::Relaxed);
    r
}

/// The declared body length: one well-formed Content-Length, never chunked framing.
fn content_length(headers: &HeaderMap) -> Result<Option<u64>, Response> {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        return Err(err(StatusCode::BAD_REQUEST, "transfer_encoding"));
    }
    match envelope::single(headers, header::CONTENT_LENGTH.as_str()) {
        Ok(None) => Ok(None),
        Ok(Some(v)) => envelope::parse_decimal(v).map(Some).ok_or_else(|| err(StatusCode::BAD_REQUEST, "content_length")),
        Err(_) => Err(err(StatusCode::BAD_REQUEST, "content_length")),
    }
}

fn random16() -> [u8; 16] {
    let mut b = [0u8; 16];
    // getrandom failing means no entropy source at all; refuse to mint ids from zeros.
    getrandom::fill(&mut b).unwrap_or_else(|_| std::process::abort());
    b
}

// ---------------------------------------------------------------- body reading

#[derive(Debug, PartialEq, Eq)]
enum ReadErr {
    Short,
    Long,
    Idle,
    Io,
}

fn read_err(e: ReadErr) -> Response {
    match e {
        ReadErr::Short | ReadErr::Long => err(StatusCode::BAD_REQUEST, "body_length"),
        ReadErr::Idle => err(StatusCode::REQUEST_TIMEOUT, "body_idle"),
        ReadErr::Io => err(StatusCode::BAD_REQUEST, "body"),
    }
}

/// Reads a body in exact pieces, never past its declared length.
struct Reader {
    body: Body,
    pending: Bytes,
    left: u64,
    idle: Duration,
    deadline: tokio::time::Instant,
}

/// The slowest average a body may arrive at (512 kbit/s); a trickle cannot hold a
/// slot or a reservation for long: a 16 MiB part has about five minutes.
pub const MIN_BODY_RATE: u64 = 64 * 1024;

/// The whole time a body of `declared` bytes may take.
pub fn body_budget(declared: u64, idle: Duration) -> Duration {
    idle + Duration::from_secs(declared / MIN_BODY_RATE)
}

impl Reader {
    fn new(body: Body, declared: u64) -> Reader {
        Reader::with(body, declared, BODY_IDLE)
    }

    /// `idle`: the longest silence, and the slack on top of the rate floor.
    fn with(body: Body, declared: u64, idle: Duration) -> Reader {
        let deadline = tokio::time::Instant::now() + body_budget(declared, idle);
        Reader { body, pending: Bytes::new(), left: declared, idle, deadline }
    }

    async fn fill(&mut self) -> Result<bool, ReadErr> {
        loop {
            let wait = self.idle.min(self.deadline.saturating_duration_since(tokio::time::Instant::now()));
            let frame = tokio::time::timeout(wait, self.body.frame()).await.map_err(|_| ReadErr::Idle)?;
            match frame {
                None => return Ok(false),
                Some(Err(_)) => return Err(ReadErr::Io),
                Some(Ok(f)) => {
                    if let Ok(data) = f.into_data() {
                        if data.is_empty() {
                            continue;
                        }
                        if data.len() as u64 > self.left {
                            return Err(ReadErr::Long);
                        }
                        self.left -= data.len() as u64;
                        self.pending = data;
                        return Ok(true);
                    }
                }
            }
        }
    }

    async fn take(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), ReadErr> {
        out.clear();
        while out.len() < n {
            if self.pending.is_empty() && !self.fill().await? {
                return Err(ReadErr::Short);
            }
            let k = (n - out.len()).min(self.pending.len());
            out.extend_from_slice(&self.pending[..k]);
            self.pending.advance(k);
        }
        Ok(())
    }

    /// The body must end exactly here.
    async fn finish(&mut self) -> Result<(), ReadErr> {
        if !self.pending.is_empty() || self.left > 0 {
            return Err(if self.left > 0 { ReadErr::Short } else { ReadErr::Long });
        }
        if self.fill().await? { Err(ReadErr::Long) } else { Ok(()) }
    }
}

/// Streams `chunks` ciphertext chunks from the body into `file` at `offset`, each
/// hashed against its index entry BEFORE it is written: no unverified byte lands.
async fn write_verified(
    reader: &mut Reader,
    file: &mut tokio::fs::File,
    offset: u64,
    index: &[u8],
    first_chunk: u64,
    lens: &[u64],
) -> Result<(), Response> {
    file.seek(SeekFrom::Start(offset)).await.map_err(|e| store_err(&e.into()))?;
    verify_chunks(reader, Some(&mut *file), index, first_chunk, lens).await?;
    file.sync_data().await.map_err(|e| store_err(&e.into()))?;
    Ok(())
}

/// Reads exactly `lens` chunks, refusing at the first that does not hash to its
/// entry; with a sink, only verified chunks reach it.
async fn verify_chunks(
    reader: &mut Reader,
    mut sink: Option<&mut tokio::fs::File>,
    index: &[u8],
    first_chunk: u64,
    lens: &[u64],
) -> Result<(), Response> {
    let mut buf = Vec::with_capacity(CHUNK_CT as usize);
    for (k, &len) in lens.iter().enumerate() {
        reader.take(len as usize, &mut buf).await.map_err(read_err)?;
        if !blobfmt::chunk_matches(&buf, &index[k * HASH..(k + 1) * HASH]) {
            crate::debug!("chunk {} refused", first_chunk + k as u64);
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "chunk_mismatch"));
        }
        if let Some(f) = sink.as_mut() {
            f.write_all(&buf).await.map_err(|e| store_err(&e.into()))?;
        }
    }
    reader.finish().await.map_err(read_err)
}

/// One count in a per-device or per-lineage body table, returned on drop.
struct Held<K: std::hash::Hash + Eq + Clone> {
    key: K,
    table: fn(&Node) -> &std::sync::Mutex<std::collections::HashMap<K, u32>>,
    node: Shared,
}

impl<K: std::hash::Hash + Eq + Clone> Held<K> {
    fn take(
        node: &Shared,
        table: fn(&Node) -> &std::sync::Mutex<std::collections::HashMap<K, u32>>,
        key: &K,
        cap: u32,
    ) -> Option<Held<K>> {
        let mut m = table(node).lock().unwrap_or_else(|e| e.into_inner());
        let c = m.entry(key.clone()).or_insert(0);
        if *c >= cap {
            return None;
        }
        *c += 1;
        Some(Held { key: key.clone(), table, node: node.clone() })
    }
}

impl<K: std::hash::Hash + Eq + Clone> Drop for Held<K> {
    fn drop(&mut self) {
        let mut m = (self.table)(&self.node).lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = m.get_mut(&self.key) {
            *c = c.saturating_sub(1);
            if *c == 0 {
                m.remove(&self.key);
            }
        }
    }
}

/// An upload body slot, held for a counted device within its own and its lineage's share.
pub struct Slot {
    _device: Held<[u8; 32]>,
    _lineage: Held<String>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// Only an established (counted) writer reaches the upload pool.
async fn body_slot(node: &Shared, who: &Authed) -> Result<Slot, Response> {
    let busy = || err(StatusCode::TOO_MANY_REQUESTS, "too_many_uploads");
    let device = Held::take(node, |n| &n.device_bodies, &who.key, crate::BODIES_PER_DEVICE).ok_or_else(busy)?;
    let lineage = Held::take(node, |n| &n.lineage_bodies, &who.lineage, crate::BODIES_PER_LINEAGE).ok_or_else(busy)?;
    match tokio::time::timeout(SLOT_WAIT, node.body_slots.clone().acquire_owned()).await {
        Ok(Ok(p)) => Ok(Slot { _device: device, _lineage: lineage, _permit: p }),
        _ => Err(err(StatusCode::SERVICE_UNAVAILABLE, "busy")),
    }
}

fn parse_id(name: &str) -> Result<BlobId, Response> {
    BlobId::parse(name).ok_or_else(|| err(StatusCode::NOT_FOUND, "not_found"))
}

fn plain_within_limit(node: &Shared, ct_len: u64) -> bool {
    match (blobfmt::plain_len(ct_len), node.cfg.max_file_bytes) {
        (Some(p), Some(limit)) => p <= limit,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

// ---------------------------------------------------------------- reads

async fn get_blob(State(node): State<Shared>, Path(name): Path<String>, method: Method, headers: HeaderMap) -> Response {
    let (stem, is_idx) = match name.strip_suffix(".idx") {
        Some(s) => (s, true),
        None => (name.as_str(), false),
    };
    let Ok(id) = parse_id(stem) else { return err(StatusCode::NOT_FOUND, "not_found") };
    let now = (node.clock)();
    let row = match db(&node, move |s| {
        let row = s.blob(&id)?;
        if row.is_some() && !is_idx {
            // A disk too full to note the day still serves the bytes.
            let _ = s.touch_read(&id, now);
        }
        Ok::<_, StoreErr>(row.map(|_| s.blob_path(&id)))
    })
    .await
    {
        Ok(Some(p)) => p,
        Ok(None) => return err(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return store_err(&e),
    };
    let path = if is_idx { crate::store::idx_path(&row) } else { row };
    let Ok(mut file) = tokio::fs::File::open(&path).await else { return err(StatusCode::NOT_FOUND, "not_found") };
    let Ok(len) = file.metadata().await.map(|m| m.len()) else { return err(StatusCode::NOT_FOUND, "not_found") };
    let etag = format!("\"{}\"", id.hex());
    let range_header = headers.get(header::RANGE).map(|v| v.as_bytes());
    let mut req = if is_idx || len == 0 { RangeReq::Full } else { range::parse(range_header, len) };
    if matches!(req, RangeReq::Partial { .. })
        && headers.get(header::IF_RANGE).is_some_and(|v| v.as_bytes() != etag.as_bytes())
    {
        req = RangeReq::Full;
    }
    if headers.get_all(header::RANGE).iter().count() > 1 {
        req = RangeReq::Refused;
    }
    node.stats.reads.fetch_add(1, Ordering::Relaxed);
    let (status, start, count) = match req {
        RangeReq::Full => (StatusCode::OK, 0, len),
        RangeReq::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeReq::Unsatisfiable | RangeReq::Refused => {
            let mut r = err(StatusCode::RANGE_NOT_SATISFIABLE, if req == RangeReq::Refused { "one_range_only" } else { "range" });
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{len}")) {
                r.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return r;
        }
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "storage");
        }
        Body::from_stream(file_stream(file.take(count)))
    };
    let mut r = Response::new(body);
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static(if is_idx { "none" } else { "bytes" }));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&count.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{len}", start + count - 1))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    r
}

/// A file reader as a body stream of 32 KiB frames.
fn file_stream<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    reader: R,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    futures_util::stream::unfold((reader, vec![0u8; 32 * 1024]), |(mut r, mut buf)| async move {
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => Some((Ok(Bytes::copy_from_slice(&buf[..n])), (r, buf))),
            Err(e) => Some((Err(e), (r, buf))),
        }
    })
}

// ---------------------------------------------------------------- single PUT

async fn put_blob(State(node): State<Shared>, Path(name): Path<String>, ctx: Ctx, req: Request) -> Response {
    let Ok(id) = parse_id(&name) else { return err(StatusCode::NOT_FOUND, "not_found") };
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let cl = match content_length(&headers) {
        Ok(Some(cl)) => cl,
        Ok(None) => return err(StatusCode::LENGTH_REQUIRED, "content_length"),
        Err(r) => return r,
    };
    if cl > SINGLE_PUT_MAX {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "use_multipart");
    }
    let Some(chunks) = blobfmt::chunks_for_ct_len(cl) else { return err(StatusCode::BAD_REQUEST, "bad_length") };
    if !plain_within_limit(&node, cl) {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "file_limit");
    }
    let index = match envelope::single(&headers, "hbp-index") {
        Ok(Some(v)) if v.len() <= MAX_INDEX_HEADER => match base64::engine::general_purpose::STANDARD.decode(v) {
            Ok(i) => i,
            Err(_) => return err(StatusCode::BAD_REQUEST, "index"),
        },
        Ok(Some(_)) => return err(StatusCode::BAD_REQUEST, "index"),
        _ => return err(StatusCode::BAD_REQUEST, "index_required"),
    };
    match blobfmt::index_matches_id(&index, &id) {
        None => return refused(&node, err(StatusCode::UNPROCESSABLE_ENTITY, "index_mismatch")),
        Some(n) if n != chunks => return err(StatusCode::BAD_REQUEST, "index_length"),
        Some(_) => {}
    }
    let who = match authorize(&node, &ctx, &headers, "PUT", cl).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let held = match db(&node, move |s| s.blob(&id)).await {
        Ok(row) => row.is_some(),
        Err(e) => return store_err(&e),
    };
    let _slot = match body_slot(&node, &who).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    if held {
        return join_held_blob(&node, &who, id, body, cl, chunks, &index).await;
    }
    let upload = random16();
    let bytes = cl + index.len() as u64;
    let ask = Ask {
        upload,
        blob: id,
        uploader: who.key,
        files: bytes,
        kind: Kind::Single,
        total: cl,
        parts: 0,
        now: (node.clock)(),
        budgets: who.budgets.clone(),
    };
    if let Err(e) = reserve(&node, ask).await {
        return refused(&node, store_err(&e));
    }
    let outcome = receive_single(&node, &upload, body, cl, chunks, &index).await;
    let now = (node.clock)();
    let done = match outcome {
        Ok(()) if !still_counted(&node, &who) => Err(not_counted(&node)),
        Ok(()) => db(&node, move |s| s.commit(&upload, now)).await.map_err(|e| store_err(&e)),
        Err(r) => Err(r),
    };
    match done {
        Ok(()) => {
            node.stats.stored.fetch_add(1, Ordering::Relaxed);
            json(StatusCode::CREATED, serde_json::json!({ "stored": true }))
        }
        Err(r) => {
            let _ = db(&node, move |s| s.release(&upload)).await;
            refused(&node, r)
        }
    }
}

/// A re-PUT of a blob the node holds: the bytes are checked against the index like
/// any upload but not kept again, and the device joins the uploader set. "Stored" is
/// answered only while the row exists: a blob deleted or evicted meanwhile is `gone`
/// (409), and the client uploads it again.
async fn join_held_blob(node: &Shared, who: &Authed, id: BlobId, body: Body, cl: u64, chunks: u64, index: &[u8]) -> Response {
    let lens: Vec<u64> = (0..chunks).map(|i| blobfmt::chunk_len(cl, i)).collect();
    let mut reader = Reader::new(body, cl);
    if let Err(r) = verify_chunks(&mut reader, None, &index[HASH..], 0, &lens).await {
        return refused(node, r);
    }
    if !still_counted(node, who) {
        return not_counted(node);
    }
    let dev = who.key;
    loop {
        return match db(node, move |s| s.add_uploader(&id, &dev)).await {
            Ok(Join::MakingRoom) => continue,
            Ok(Join::Joined | Join::AlreadyIn) => json(StatusCode::OK, serde_json::json!({ "stored": true })),
            Ok(Join::Gone) => refused(node, err(StatusCode::CONFLICT, "gone")),
            Err(e) => refused(node, store_err(&e)),
        };
    }
}

async fn receive_single(
    node: &Shared,
    upload: &[u8; 16],
    body: Body,
    cl: u64,
    chunks: u64,
    index: &[u8],
) -> Result<(), Response> {
    let (idx_tmp, part_tmp) = (tmp_path(&node.root, upload, "idx"), tmp_path(&node.root, upload, "part"));
    let idx_bytes = index.to_vec();
    tokio::task::spawn_blocking(move || crate::store::write_atomic(&idx_tmp, &idx_bytes))
        .await
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "storage"))?
        .map_err(|e| store_err(&e))?;
    let mut file = tokio::fs::File::create(&part_tmp).await.map_err(|e| store_err(&e.into()))?;
    let lens: Vec<u64> = (0..chunks).map(|i| blobfmt::chunk_len(cl, i)).collect();
    let mut reader = Reader::new(body, cl);
    write_verified(&mut reader, &mut file, 0, &index[HASH..], 0, &lens).await
}

// ---------------------------------------------------------------- delete

async fn delete_blob(State(node): State<Shared>, Path(name): Path<String>, ctx: Ctx, headers: HeaderMap) -> Response {
    let Ok(id) = parse_id(&name) else { return err(StatusCode::NOT_FOUND, "not_found") };
    match content_length(&headers) {
        Ok(None) | Ok(Some(0)) => {}
        Ok(Some(_)) => return err(StatusCode::BAD_REQUEST, "body"),
        Err(r) => return r,
    }
    let who = match authorize(&node, &ctx, &headers, "DELETE", 0).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    // Only a device in the blob's uploader set may delete, whatever its pass class:
    // it leaves the set, and the bytes go when the last uploader has left.
    let dev = who.key;
    match db(&node, move |s| s.leave_uploaders(&id, &dev)).await {
        Ok(Leave::Deleted) => json(StatusCode::OK, serde_json::json!({ "deleted": true })),
        Ok(Leave::Left) => json(StatusCode::OK, serde_json::json!({ "deleted": false })),
        Ok(Leave::NotAnUploader) => refused(&node, err(StatusCode::FORBIDDEN, "not_an_uploader")),
        Ok(Leave::NotFound) => err(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => store_err(&e),
    }
}

// ---------------------------------------------------------------- multipart

/// `POST /m/<id>?size=<ciphertext length>`: body = the index object. The size rides
/// the signed query, so nothing between the device and the node can change what is
/// reserved. The index comes first so every part is verified as it lands.
async fn start_multipart(State(node): State<Shared>, Path(name): Path<String>, ctx: Ctx, req: Request) -> Response {
    let Ok(id) = parse_id(&name) else { return err(StatusCode::NOT_FOUND, "not_found") };
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let cl = match content_length(&headers) {
        Ok(Some(cl)) => cl,
        Ok(None) => return err(StatusCode::LENGTH_REQUIRED, "content_length"),
        Err(r) => return r,
    };
    // An unsigned size header is refused, never read.
    if headers.contains_key("hbp-size") {
        return err(StatusCode::BAD_REQUEST, "size");
    }
    let Some(size) = ctx.query.strip_prefix("size=").and_then(envelope::parse_decimal) else {
        return err(StatusCode::BAD_REQUEST, "size");
    };
    let Some(chunks) = blobfmt::chunks_for_ct_len(size) else { return err(StatusCode::BAD_REQUEST, "bad_length") };
    if blobfmt::index_chunks(cl) != Some(chunks) {
        return err(StatusCode::BAD_REQUEST, "index_length");
    }
    if !plain_within_limit(&node, size) {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "file_limit");
    }
    let who = match authorize(&node, &ctx, &headers, "POST", cl).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    // A blob already held is uploaded again in full and joins its set at done (S1/S3: identical bytes).
    let _slot = match body_slot(&node, &who).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let upload = random16();
    let n_parts = size.div_ceil(PART_SIZE);
    let ask = Ask {
        upload,
        blob: id,
        uploader: who.key,
        files: size + cl,
        kind: Kind::Multipart,
        total: size,
        parts: n_parts as usize,
        now: (node.clock)(),
        budgets: who.budgets.clone(),
    };
    if let Err(e) = reserve(&node, ask).await {
        return refused(&node, store_err(&e));
    }
    match receive_index(&node, &upload, &id, body, cl, size).await {
        Ok(()) => json(
            StatusCode::CREATED,
            serde_json::json!({ "upload": hex::encode(upload), "part_size": PART_SIZE, "parts": n_parts }),
        ),
        Err(r) => {
            let _ = db(&node, move |s| s.release(&upload)).await;
            refused(&node, r)
        }
    }
}

async fn receive_index(node: &Shared, upload: &[u8; 16], id: &BlobId, body: Body, cl: u64, size: u64) -> Result<(), Response> {
    let (idx_tmp, part_tmp) = (tmp_path(&node.root, upload, "idx"), tmp_path(&node.root, upload, "part"));
    let mut reader = Reader::new(body, cl);
    let mut file = tokio::fs::File::create(&idx_tmp).await.map_err(|e| store_err(&e.into()))?;
    let mut hasher = Sha256::new();
    let mut buf = Vec::new();
    let mut left = cl;
    while left > 0 {
        let n = left.min(64 * 1024);
        reader.take(n as usize, &mut buf).await.map_err(read_err)?;
        hasher.update(&buf);
        file.write_all(&buf).await.map_err(|e| store_err(&e.into()))?;
        left -= n;
    }
    reader.finish().await.map_err(read_err)?;
    let digest: [u8; 32] = hasher.finalize().into();
    // The streamed index must hash to the id, exactly as a single PUT's does.
    if digest.iter().zip(id.0.iter()).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
        return Err(err(StatusCode::UNPROCESSABLE_ENTITY, "index_mismatch"));
    }
    file.sync_all().await.map_err(|e| store_err(&e.into()))?;
    let part = tokio::fs::File::create(&part_tmp).await.map_err(|e| store_err(&e.into()))?;
    part.set_len(size).await.map_err(|e| store_err(&e.into()))?;
    Ok(())
}

fn parse_upload(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut b = [0u8; 16];
    hex::decode_to_slice(s, &mut b).ok()?;
    Some(b)
}

/// The upload, if it is this blob's multipart upload begun by this device.
async fn own_upload(node: &Shared, upload: [u8; 16], id: BlobId, dev: [u8; 32]) -> Result<crate::store::Reservation, Response> {
    match db(node, move |s| s.reservation(&upload)).await {
        Ok(Some(r)) if r.kind == Kind::Multipart && r.blob == id && r.uploader == dev => Ok(r),
        Ok(_) => Err(refused(node, err(StatusCode::NOT_FOUND, "no_upload"))),
        Err(e) => Err(store_err(&e)),
    }
}

async fn put_part(
    State(node): State<Shared>,
    Path((name, upload, part)): Path<(String, String, String)>,
    ctx: Ctx,
    req: Request,
) -> Response {
    let (Ok(id), Some(upload), Some(n)) = (parse_id(&name), parse_upload(&upload), envelope::parse_decimal(&part)) else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    let cl = match content_length(&headers) {
        Ok(Some(cl)) => cl,
        Ok(None) => return err(StatusCode::LENGTH_REQUIRED, "content_length"),
        Err(r) => return r,
    };
    let who = match authorize(&node, &ctx, &headers, "PUT", cl).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let res = match own_upload(&node, upload, id, who.key).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    if n >= res.parts.len() as u64 {
        return err(StatusCode::BAD_REQUEST, "part_number");
    }
    let offset = n * PART_SIZE;
    let expected = PART_SIZE.min(res.total - offset);
    if cl != expected {
        return err(StatusCode::BAD_REQUEST, "part_length");
    }
    let _slot = match body_slot(&node, &who).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    // The part's bytes are about to change: unverified until they hash. Not activity.
    let now = (node.clock)();
    if let Err(e) = db(&node, move |s| s.set_part(&upload, n as usize, false, now)).await {
        return store_err(&e);
    }
    let first = n * CHUNKS_PER_PART;
    let total_chunks = blobfmt::chunks_for_ct_len(res.total).unwrap_or(0);
    let lens: Vec<u64> = (first..(first + CHUNKS_PER_PART).min(total_chunks)).map(|i| blobfmt::chunk_len(res.total, i)).collect();
    let (idx_tmp, part_tmp) = (tmp_path(&node.root, &upload, "idx"), tmp_path(&node.root, &upload, "part"));
    let index = match read_index_slice(&idx_tmp, first, lens.len() as u64).await {
        Ok(i) => i,
        Err(_) => return err(StatusCode::NOT_FOUND, "no_upload"),
    };
    let mut file = match tokio::fs::OpenOptions::new().write(true).open(&part_tmp).await {
        Ok(f) => f,
        Err(_) => return err(StatusCode::NOT_FOUND, "no_upload"),
    };
    let mut reader = Reader::new(body, cl);
    if let Err(r) = write_verified(&mut reader, &mut file, offset, &index, first, &lens).await {
        return refused(&node, r);
    }
    if !still_counted(&node, &who) {
        return not_counted(&node);
    }
    let now = (node.clock)();
    match db(&node, move |s| {
        s.set_part(&upload, n as usize, true, now)?;
        s.reservation(&upload)
    })
    .await
    {
        Ok(Some(r)) => {
            let received = r.parts.iter().filter(|&&p| p == 1).count();
            json(StatusCode::OK, serde_json::json!({ "received": received, "parts": r.parts.len() }))
        }
        Ok(None) => err(StatusCode::GONE, "upload_expired"),
        Err(e) => store_err(&e),
    }
}

async fn read_index_slice(idx: &std::path::Path, first_chunk: u64, count: u64) -> std::io::Result<Vec<u8>> {
    let mut f = tokio::fs::File::open(idx).await?;
    f.seek(SeekFrom::Start((first_chunk + 1) * HASH as u64)).await?;
    let mut out = vec![0u8; (count as usize) * HASH];
    f.read_exact(&mut out).await?;
    Ok(out)
}

async fn finish_multipart(
    State(node): State<Shared>,
    Path((name, upload, part)): Path<(String, String, String)>,
    ctx: Ctx,
    headers: HeaderMap,
) -> Response {
    let (Ok(id), Some(upload), "done") = (parse_id(&name), parse_upload(&upload), part.as_str()) else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    match content_length(&headers) {
        Ok(None) | Ok(Some(0)) => {}
        Ok(Some(_)) => return err(StatusCode::BAD_REQUEST, "body"),
        Err(r) => return r,
    }
    let who = match authorize(&node, &ctx, &headers, "POST", 0).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let res = match own_upload(&node, upload, id, who.key).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let missing: Vec<usize> = res.parts.iter().enumerate().filter(|(_, p)| **p != 1).map(|(i, _)| i).take(64).collect();
    if !missing.is_empty() {
        return json(StatusCode::CONFLICT, serde_json::json!({ "error": "parts_missing", "missing": missing }));
    }
    let now = (node.clock)();
    match db(&node, move |s| {
        // Every part was verified chunk by chunk as it landed; the part file is whole.
        std::fs::OpenOptions::new().write(true).open(s.tmp_path(&upload, "part"))?.sync_all()?;
        s.commit(&upload, now)
    })
    .await
    {
        Ok(()) => {
            node.stats.stored.fetch_add(1, Ordering::Relaxed);
            json(StatusCode::CREATED, serde_json::json!({ "stored": true }))
        }
        Err(e) => store_err(&e),
    }
}

/// DELETE /m/<id>/<upload>: the device that opened a multipart upload gives it up, and
/// its reservation (space and the daily budget it held) goes at once instead of after
/// the idle abort. Another device's upload, or an unknown one, is 404.
async fn abort_multipart(
    State(node): State<Shared>,
    Path((name, upload)): Path<(String, String)>,
    ctx: Ctx,
    headers: HeaderMap,
) -> Response {
    let (Ok(id), Some(upload)) = (parse_id(&name), parse_upload(&upload)) else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    match content_length(&headers) {
        Ok(None) | Ok(Some(0)) => {}
        Ok(Some(_)) => return err(StatusCode::BAD_REQUEST, "body"),
        Err(r) => return r,
    }
    let who = match authorize(&node, &ctx, &headers, "DELETE", 0).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = own_upload(&node, upload, id, who.key).await {
        return r;
    }
    match db(&node, move |s| s.release(&upload)).await {
        Ok(()) => json(StatusCode::OK, serde_json::json!({ "aborted": true })),
        Err(e) => store_err(&e),
    }
}

/// Aborts the uploads [`Store::stale_uploads`] names and releases what they reserved.
pub async fn abort_idle_uploads(node: &Shared) -> usize {
    let now = (node.clock)();
    db(node, move |s| {
        let idle = s.stale_uploads(now)?;
        for u in &idle {
            s.release(u)?;
        }
        Ok::<_, StoreErr>(idle.len())
    })
    .await
    .unwrap_or(0)
}

// ---------------------------------------------------------------- status and admin

/// `GET /status?c=<32 hex>`: the body, the node's time and a signature over both
/// and the client's own challenge (A4), so a replayed status is never fresh.
async fn status(State(node): State<Shared>, uri: axum::http::Uri) -> Response {
    let challenge = match uri.query() {
        None => Vec::new(),
        Some(q) => match q.strip_prefix("c=").and_then(envelope::lower_hex::<16>) {
            Some(c) => c.to_vec(),
            None => return err(StatusCode::BAD_REQUEST, "challenge"),
        },
    };
    let now = (node.clock)();
    let cached = {
        let c = node.status_cache.lock().unwrap_or_else(|e| e.into_inner());
        c.as_ref().filter(|(at, _)| now.saturating_sub(*at) < 5 && *at <= now).map(|(_, b)| b.clone())
    };
    let body = match cached {
        Some(b) => b,
        None => {
            let totals = match db(&node, |s| s.totals()).await {
                Ok(t) => t,
                Err(e) => return store_err(&e),
            };
            // Claimed or not, never whose: the scope is a hash of the owner's master id,
            // which every contact of the owner could match.
            let claimed = node.authority().scope().is_some();
            let b = &node.cfg.budgets;
            let v = serde_json::json!({
                "v": 1,
                "version": env!("CARGO_PKG_VERSION"),
                "node": hex::encode(node.node_pub),
                "node_id": hbp_auth::node_id(&node.node_pub),
                "url": node.cfg.public_url,
                "claimed": claimed,
                "plan": "free",
                "quota_bytes": totals.quota,
                "used_bytes": totals.used,
                "reserved_bytes": totals.reserved,
                "accepting": claimed && totals.reserved < totals.quota,
                "evicted_count": totals.evicted,
                "oldest_retained_upload": totals.oldest_upload,
                "max_file_bytes": node.cfg.max_file_bytes,
                "single_put_max": SINGLE_PUT_MAX,
                "part_size": PART_SIZE,
                "budgets": {
                    "device_bytes": b.device_bytes, "device_writes": b.device_writes,
                    "lineage_bytes": b.lineage_bytes, "lineage_writes": b.lineage_writes,
                    "scope_bytes": b.scope_bytes, "scope_writes": b.scope_writes,
                },
                "class_a_month": null,
                "class_b_month_approx": null,
                "writes_left_today": null,
            });
            let body = Bytes::from(v.to_string());
            *node.status_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((now, body.clone()));
            body
        }
    };
    let sig = hbp_auth::sign_status(&node.node_key, &challenge, now as i64, &body);
    let mut r = Response::new(Body::from(body));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let (Ok(t), Ok(s)) = (HeaderValue::from_str(&now.to_string()), HeaderValue::from_str(&hex::encode(sig))) {
        h.insert("hbp-time", t);
        h.insert("hbp-sig", s);
    }
    r
}

/// Where an admin body waits while it is read: a counted device's upload slot, or
/// one of the few admin slots (one per address share) for anyone else.
enum AdminHold {
    Counted(#[allow(dead_code)] Slot),
    Stranger(#[allow(dead_code)] crate::limits::AdminSlot),
}

async fn admin_hold(node: &Shared, ctx: &Ctx, counted: Option<&Authed>) -> Result<AdminHold, Response> {
    match counted {
        Some(who) => body_slot(node, who).await.map(AdminHold::Counted),
        None => node
            .admin_slots
            .take(ctx.ip, ADMIN_SLOT_WAIT)
            .await
            .map(AdminHold::Stranger)
            .ok_or_else(|| err(StatusCode::SERVICE_UNAVAILABLE, "busy")),
    }
}

/// The declared admin body length, judged before any byte is read: larger is
/// refused whole, never clipped.
fn admin_length(headers: &HeaderMap, max: usize) -> Result<u64, Response> {
    match content_length(headers)? {
        Some(cl) if cl > max as u64 => Err(err(StatusCode::PAYLOAD_TOO_LARGE, "too_large")),
        Some(cl) => Ok(cl),
        None => Err(err(StatusCode::LENGTH_REQUIRED, "content_length")),
    }
}

/// Reads an admin body of exactly `cl` bytes under a short deadline and hashes it for
/// the `Hbp-Body` binding. The caller holds the slot.
async fn admin_body(body: Body, cl: u64) -> Result<(Vec<u8>, [u8; 32]), Response> {
    let mut reader = Reader::with(body, cl, ADMIN_IDLE);
    let mut buf = Vec::new();
    reader.take(cl as usize, &mut buf).await.map_err(read_err)?;
    reader.finish().await.map_err(read_err)?;
    let hash: [u8; 32] = Sha256::digest(&buf).into();
    Ok((buf, hash))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimBody {
    /// `hbp_auth::claim_proof` in hex: the setup token itself never travels.
    proof: String,
    roster: crate::identity::roster::Roster,
}

/// `POST /admin/claim` (A2): proof of the one-time setup token plus a phrase-rooted
/// roster that counts the claiming device pins this node to that identity.
async fn admin_claim(State(node): State<Shared>, ctx: Ctx, req: Request) -> Response {
    let now = (node.clock)() as i64;
    if node.preauth.blocked(ctx.ip, now) {
        return refused(&node, locked_out());
    }
    let (parts, body) = req.into_parts();
    let env = match envelope::parse(&parts.headers, now) {
        Ok(e) => e,
        Err(e) => return preauth_refused(&node, &ctx, now, env_err(e)),
    };
    // Everything that needs no body is judged before a byte of it is read.
    if node.authority().scope().is_some() {
        return preauth_refused(&node, &ctx, now, refusal(Refusal::AlreadyClaimed));
    }
    let cl = match admin_length(&parts.headers, crate::identity::roster::MAX_ROSTER_BYTES + 1024) {
        Ok(cl) => cl,
        Err(r) => return preauth_refused(&node, &ctx, now, r),
    };
    let (raw, hash) = {
        let _hold = match admin_hold(&node, &ctx, None).await {
            Ok(h) => h,
            Err(r) => return refused(&node, r),
        };
        match admin_body(body, cl).await {
            Ok(b) => b,
            Err(r) => return preauth_refused(&node, &ctx, now, r),
        }
    };
    let Ok(claim) = serde_json::from_slice::<ClaimBody>(&raw) else {
        return preauth_refused(&node, &ctx, now, err(StatusCode::BAD_REQUEST, "body"));
    };
    let Some(proof) = envelope::lower_hex::<64>(&claim.proof) else {
        return preauth_refused(&node, &ctx, now, err(StatusCode::BAD_REQUEST, "proof"));
    };
    let outcome = match admin_change(&node, &ctx, &env, AdminOp::Claim { proof, roster: claim.roster }, raw.len() as u64, hash, now).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    ctx.flag.0.store(true, Ordering::Relaxed);
    crate::info!("box claimed");
    json(StatusCode::OK, serde_json::json!({ "digest": outcome.digest }))
}

/// Every check, then the nonce (step 8), then the change to a copy, which is saved
/// (compare-and-set against the CLI) BEFORE it becomes the live authority. All of it
/// under the one authority mutex, so a confirmed change is always the saved one.
async fn admin_change(
    node: &Shared,
    ctx: &Ctx,
    env: &envelope::Envelope,
    op: AdminOp,
    cl: u64,
    hash: [u8; 32],
    now: i64,
) -> Result<hbp_auth::AdminOutcome, Response> {
    let mut saved = node.authority_saved.lock().await;
    let (next, outcome) = {
        let req = env.request("POST", &ctx.path, &ctx.query, cl, Some(hash));
        let admitted = node.authority().admit(op, &req, now).map_err(|e| preauth_refused(node, ctx, now, refusal(e)))?;
        match node.nonces.check_and_insert(&admitted.device, &env.nonce, env.time, now) {
            Ok(()) => {}
            Err(NonceErr::Replay) => return Err(refused(node, err(StatusCode::UNAUTHORIZED, "replay"))),
            Err(NonceErr::Full) => return Err(refused(node, err(StatusCode::TOO_MANY_REQUESTS, "nonce_cache_full"))),
        }
        let mut next = node.authority_copy(&saved);
        let outcome = next.apply(admitted, now).map_err(|e| refused(node, refusal(e)))?;
        (next, outcome)
    };
    let state = next.export();
    match node.save_authority(saved.clone(), state.clone()).await {
        Ok(Ok(())) => {
            node.install_authority(&mut saved, Box::new(next), state);
            Ok(outcome)
        }
        // The operator's CLI wrote in between: its change is newer and wins; ours is
        // not made, and the client sends it again.
        Ok(Err(disk)) => {
            let current = node.authority_copy(&disk);
            node.install_authority(&mut saved, Box::new(current), disk);
            Err(refused(node, err(StatusCode::SERVICE_UNAVAILABLE, "retry")))
        }
        Err(e) => Err(store_err(&e)),
    }
}

/// `POST /admin/roster` (A3): a roster push the held roster admits, merged.
async fn push_roster(State(node): State<Shared>, ctx: Ctx, req: Request) -> Response {
    let now = (node.clock)() as i64;
    if node.preauth.blocked(ctx.ip, now) {
        return refused(&node, locked_out());
    }
    let (parts, body) = req.into_parts();
    let env = match envelope::parse(&parts.headers, now) {
        Ok(e) => e,
        Err(e) => return preauth_refused(&node, &ctx, now, env_err(e)),
    };
    let cl = match admin_length(&parts.headers, crate::identity::roster::MAX_ROSTER_BYTES) {
        Ok(cl) => cl,
        Err(r) => return preauth_refused(&node, &ctx, now, r),
    };
    let Some(binding) = env.body_binding else {
        return preauth_refused(&node, &ctx, now, refusal(Refusal::BodyMismatch));
    };
    // Before the body: a subject the held roster counts is judged whole on its pass
    // and request signature over the claimed body hash (path a). Any other subject
    // needs the body (paths b and c) and waits for an admin slot, never an upload slot.
    let pre = env.request("POST", &ctx.path, &ctx.query, cl, Some(binding));
    let judged = node.authority().judge(&pre, now);
    let counted = match judged {
        Ok(w) => {
            let Some(key) = crate::crypto::safety_number::pubkey_from_peer_id(&w.device) else {
                return refused(&node, err(StatusCode::BAD_REQUEST, "bad_pass"));
            };
            let lineage = lineage_of(&w.budgets, &w.device);
            Some(Authed {
                budgets: Vec::new(),
                device: w.device,
                key,
                lineage,
                env: env.clone(),
                method: "POST",
                path: ctx.path.clone(),
                query: ctx.query.clone(),
                cl,
            })
        }
        Err(Refusal::NotCounted) => None,
        Err(e) => return preauth_refused(&node, &ctx, now, refusal(e)),
    };
    let bucket_key = match &counted {
        Some(w) => w.device.clone(),
        None => hbp_auth::parse_pass(&env.pass).map(|p| p.sub).unwrap_or_default(),
    };
    // A merge costs real work: a device out of tokens is refused before it starts.
    if !node.roster_buckets.has(&bucket_key, now) {
        return refused(&node, err(StatusCode::TOO_MANY_REQUESTS, "slow_down"));
    }
    let (raw, hash) = {
        let _hold = match admin_hold(&node, &ctx, counted.as_ref()).await {
            Ok(h) => h,
            Err(r) => return refused(&node, r),
        };
        match admin_body(body, cl).await {
            Ok(b) => b,
            Err(r) => return preauth_refused(&node, &ctx, now, r),
        }
    };
    let Ok(roster) = serde_json::from_slice::<crate::identity::roster::Roster>(&raw) else {
        return preauth_refused(&node, &ctx, now, err(StatusCode::BAD_REQUEST, "body"));
    };
    let outcome = match admin_change(&node, &ctx, &env, AdminOp::Push { roster }, raw.len() as u64, hash, now).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    node.roster_buckets.take(&bucket_key, now);
    ctx.flag.0.store(true, Ordering::Relaxed);
    json(StatusCode::OK, serde_json::json!({ "digest": outcome.digest }))
}

/// `GET /admin/roster`: the held roster, to a device it counts, at the push rate (N8).
/// HEAD is served too, but only signed as HEAD.
async fn read_roster(State(node): State<Shared>, ctx: Ctx, method: Method, headers: HeaderMap) -> Response {
    let signed_as = if method == Method::HEAD { "HEAD" } else { "GET" };
    let who = match authorize(&node, &ctx, &headers, signed_as, 0).await {
        Ok(w) => w,
        Err(r) => return r,
    };
    if !node.roster_buckets.take(&who.device, (node.clock)() as i64) {
        return err(StatusCode::TOO_MANY_REQUESTS, "slow_down");
    }
    let body = node.authority().roster().map(|r| serde_json::to_string(r).unwrap_or_default());
    match body {
        Some(b) => {
            let mut r = (StatusCode::OK, b).into_response();
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            r
        }
        None => err(StatusCode::FORBIDDEN, "unclaimed"),
    }
}
