//! S7 placer tests against a fake transport (every platform): the answer table, the
//! scheduler, the source, the device scope, hides, wipes, node changes and tombstones.

use std::sync::atomic::AtomicUsize;

use super::*;
use crate::node::blob_send::{self, SealedSend};
use crate::node::node_offer::tests::{self as off, Ident};
use crate::node::node_offer::{self, OwnBody};
use crate::storage::messages::{NewPlacement, RowV4};

const MID: &str = "0123456789abcdef0123456789abcdef";
const MIB: u64 = 1 << 20;

fn bytes(size: u64, seed: u8) -> Vec<u8> {
    (0..size).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ ((i >> 11) as u8)).collect()
}

fn facts(accepting: bool) -> StatusFacts {
    StatusFacts { accepting, quota_bytes: 1 << 40, max_file_bytes: None, byte_caps: vec![] }
}

type MidPut = (u64, Box<dyn FnOnce() + Send>);

/// A node that records what it was asked and answers as told.
#[derive(Default)]
struct Fake {
    log: Mutex<Vec<String>>,
    status: Mutex<Option<Result<StatusFacts, HbpError>>>,
    head: Mutex<Option<Result<Option<u64>, HbpError>>>,
    /// Runs as the node is asked HEAD, before it answers.
    on_head: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    put: Mutex<VecDeque<Result<Stored, HbpError>>>,
    /// Bytes a put read from its source (it reads the whole body unless told to stop).
    got: Mutex<Vec<u8>>,
    /// Runs while a put reads, after this many bytes.
    mid_put: Mutex<Option<MidPut>>,
    /// Runs once a put has read its whole body, before the node's answer.
    after_put: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Opens a multipart upload with this id first (its resume point saved, as a real one).
    multipart: Mutex<Option<String>>,
    /// Runs as the multipart upload opens, before its resume point is saved.
    on_open: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    puts: AtomicUsize,
    /// Bodies streaming now, and the most ever at once.
    inflight: AtomicUsize,
    most: AtomicUsize,
    /// Sends the blob as this many bodies, each asking its turn and ending with its gap
    /// as `HbpClient`'s parts do (one body otherwise).
    parts: Mutex<Option<u64>>,
    /// Reports progress once more right after `mid_put` ran, before it looks at cancel (as a
    /// real body's last piece can).
    sent_after_hook: std::sync::atomic::AtomicBool,
    /// An abort finds no such upload (it committed whole, or the node let it go).
    abort_gone: std::sync::atomic::AtomicBool,
}

/// One body on the fake's wire: counted while it streams.
struct InBody<'a>(&'a Fake);

impl<'a> InBody<'a> {
    fn new(f: &'a Fake) -> InBody<'a> {
        let now = f.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        f.most.fetch_max(now, Ordering::SeqCst);
        InBody(f)
    }
}

impl Drop for InBody<'_> {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fake {
    fn note(&self, s: &str) {
        self.log.lock().unwrap().push(s.to_owned());
    }
    fn count(&self, prefix: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|l| l.starts_with(prefix)).count()
    }
}

impl PlaceTransport for Fake {
    fn status<'a>(&'a self, _t: &'a NodeTarget) -> BoxFut<'a, Result<StatusFacts, HbpError>> {
        self.note("status");
        let r = self.status.lock().unwrap().clone().unwrap_or(Ok(facts(true)));
        Box::pin(async move { r })
    }
    fn head<'a>(&'a self, _t: &'a NodeTarget, _id: &'a BlobId) -> BoxFut<'a, Result<Option<u64>, HbpError>> {
        self.note("head");
        let hook = self.on_head.lock().unwrap().take();
        if let Some(f) = hook {
            f();
        }
        let r = self.head.lock().unwrap().clone().unwrap_or(Ok(None));
        Box::pin(async move { r })
    }
    fn put<'a>(
        &'a self,
        _t: &'a NodeTarget,
        _w: &'a Writer,
        _index: &'a super::super::blob::BlobIndex,
        src: Arc<dyn CipherSource>,
        _resume: &'a mut Option<Multipart>,
        obs: Arc<dyn UploadObserver>,
    ) -> BoxFut<'a, Result<Stored, HbpError>> {
        self.note("put");
        self.puts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let len = src.len();
            let opened = self.multipart.lock().unwrap().clone();
            if let Some(upload) = opened {
                let mp = Multipart { upload, part_size: len, parts: 1 };
                let hook = self.on_open.lock().unwrap().take();
                if let Some(f) = hook {
                    f();
                }
                if let Err(e) = obs.started(&mp).await {
                    self.note("open refused");
                    return Err(HbpError::Local(e));
                }
            }
            const PIECE: u64 = 256 * 1024;
            let part = self.parts.lock().unwrap().map(|n| len.div_ceil(n).div_ceil(PIECE) * PIECE);
            let mut body = part.is_none().then(|| InBody::new(self));
            let mut at = 0;
            let mut out = Vec::new();
            while at < len {
                if let Some(p) = part.filter(|p| at % p == 0 && body.is_none()) {
                    obs.before_body().await;
                    body = Some(InBody::new(self));
                    let _ = p;
                }
                if obs.cancelled() {
                    return Err(HbpError::Local("cancelled".into()));
                }
                let take = self.mid_put.lock().unwrap().take_if(|(after, _)| at >= *after);
                if let Some((_, f)) = take {
                    f();
                    // The next piece's pace, as the real body asks it.
                    obs.pace(blob_pace::THROTTLED_PIECE).await;
                    if self.sent_after_hook.load(Ordering::SeqCst) {
                        obs.sent(at);
                    }
                    continue;
                }
                let n = (256 * 1024).min(len - at);
                let mut buf = vec![0u8; n as usize];
                let s = src.clone();
                let r = tokio::task::spawn_blocking(move || s.read_at(at, &mut buf).map(|_| buf)).await.unwrap();
                match r {
                    Ok(b) => out.extend_from_slice(&b),
                    Err(_) => return Err(HbpError::Unreachable("transport")),
                }
                at += n;
                obs.sent(at);
                tokio::task::yield_now().await;
                if let Some(p) = part.filter(|p| at % p == 0 || at == len) {
                    drop(body.take());
                    let bytes = if at % p == 0 { p } else { at % p };
                    obs.part_done(at.div_ceil(p) - 1, bytes);
                    obs.between_bodies(bytes).await;
                }
            }
            drop(body);
            *self.got.lock().unwrap() = out;
            let after = self.after_put.lock().unwrap().take();
            if let Some(f) = after {
                f();
            }
            self.put.lock().unwrap().pop_front().unwrap_or(Ok(Stored::New))
        })
    }
    fn delete<'a>(&'a self, _t: &'a NodeTarget, _w: &'a Writer, id: &'a BlobId) -> BoxFut<'a, Result<bool, HbpError>> {
        self.note(&format!("delete {}", id.hex()));
        Box::pin(async { Ok(true) })
    }
    fn abort<'a>(&'a self, _t: &'a NodeTarget, _w: &'a Writer, id: &'a BlobId, upload: &'a str) -> BoxFut<'a, Result<bool, HbpError>> {
        self.note(&format!("abort {} {upload}", id.hex()));
        let held = !self.abort_gone.load(Ordering::SeqCst);
        Box::pin(async move { Ok(held) })
    }
}

/// One own DM post of `data` sealed as `sealed`: card, ref + job, message row, at-rest copy.
#[allow(clippy::too_many_arguments)]
fn post_with(s: &MessageStore, master: &str, device: &str, node: &NodeAddr, data: &[u8], sealed: &SealedSend, fid: &str, mid: &str, lane: &str) {
    let friend = Ident::new(10, 1).master();
    s.insert_file_metadata(fid, "a.bin", "bin", "x", data.len() as u64, 0, false, None, None, Some(mid), "dm", &friend, master, true, 1, None, None, None).unwrap();
    let r = blob_send::blob_ref_for(sealed, node).expect("ref");
    let json = serde_json::to_string(&r).unwrap();
    let node_id = node.node_id().unwrap();
    assert!(s.set_own_file_blob_job(&NewPlacement {
        fid, json: &json, node_id: &node_id, idx: sealed.sealed.index.as_bytes(), device,
        lane, size: data.len() as u64, node_only: false, now_ms: off::now(),
    }).unwrap());
    s.insert(&friend, "[file:x]", true, 2, Some("sig"), Some("pk"), Some(mid), None, Some(fid), Some(2_000), None, RowV4::new(r.pin().as_deref(), None)).unwrap();
    let path = super::super::file_transfer::final_file_path(fid, "bin");
    super::super::at_rest::write_all(&path, data).unwrap();
    s.mark_file_complete(fid, &path.to_string_lossy()).unwrap();
    assert!(super::super::blob_ref::bound_blob(s, master, fid).is_some(), "the post binds");
}

struct Fix {
    w: off::World,
    db: String,
    pass: String,
    fid: String,
    data: Vec<u8>,
    sealed: SealedSend,
    node: NodeAddr,
    fake: Arc<Fake>,
    tx: mpsc::Sender<NetworkEvent>,
    rx: mpsc::Receiver<NetworkEvent>,
    _g: std::sync::MutexGuard<'static, ()>,
}

impl Fix {
    fn new(size: u64) -> Fix {
        let g = off::guard();
        reset_for_test();
        let w = off::world(Ident::new(30, 1), &[&Ident::new(10, 1)]);
        let root = w._tmp.path().to_path_buf();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &root) };
        let db = root.join("node_offer.db").to_string_lossy().to_string();
        let pass = "ab".repeat(32);
        super::super::at_rest::reset_for_test();
        super::super::at_rest::init(&db, &pass).expect("ring");
        let node = off::addr(1);
        let own = node_offer::sign_own(&w.me.d[0], &w.me.master(), OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false }, off::now());
        assert!(matches!(node_offer::ingest_own(&w.store, &w.me.master(), &w.me.dev(0), &own, off::now()), node_offer::Ingested::Stored { .. }));
        let data = bytes(size, 3);
        let (sha, sealed) = blob_send::seal_for_send(&data, true);
        let sealed = sealed.expect("sealed");
        let fid = format!("{sha}f");
        let fake = Arc::new(Fake::default());
        set_transport(&w.me.dev(0), Some(fake.clone()));
        let (tx, rx) = mpsc::channel(1024);
        let f = Fix { w, db, pass, fid, data, sealed, node, fake, tx, rx, _g: g };
        f.post(&f.fid.clone(), MID, "small", None);
        f
    }

    fn master(&self) -> String {
        self.w.me.master()
    }
    fn dev(&self) -> String {
        self.w.me.dev(0)
    }

    /// Our own DM post of the sealed file: card, ref + job, message row, at-rest copy.
    fn post(&self, fid: &str, mid: &str, lane: &str, device: Option<&str>) {
        post_with(&self.w.store, &self.master(), device.unwrap_or(&self.dev()), &self.node, &self.data, &self.sealed, fid, mid, lane);
    }

    fn start(&self) {
        tick(&self.w.me.d[0], &self.master(), &self.tx, &self.db, &self.pass);
    }

    fn row(&self, fid: &str) -> Option<PlacementRow> {
        self.w.store.placement_row(&self.dev(), fid)
    }

    async fn until(&self, what: &str, f: impl Fn(&Fix) -> bool) {
        // Generous: debug builds re-seal slowly on a loaded machine.
        for _ in 0..3000 {
            if f(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}: row {:?}, log {:?}", self.row(&self.fid), self.fake.log.lock().unwrap());
    }

    fn state(&self) -> Option<(String, Option<String>)> {
        self.row(&self.fid).map(|r| (r.state, r.why))
    }

    /// The pinned ciphertext the node must get, sealed independently.
    fn pinned(&self) -> Vec<u8> {
        let s = &self.sealed.sealed;
        let op = BlobOpener::new(&s.id, &s.key, &s.prefix, s.size, s.index.as_bytes().to_vec()).unwrap();
        let mut ct = Vec::new();
        op.reseal(&self.data[..], |_, c| {
            ct.extend_from_slice(c);
            Ok(())
        })
        .unwrap();
        ct
    }
}

impl Drop for Fix {
    fn drop(&mut self) {
        reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }
}

// ── the answer table (U04) ──────────────────────────────────────────────────

fn denied(status: u16, code: &str) -> NodeAnswer {
    NodeAnswer::Hbp(HbpError::Denied { status, code: code.into() })
}

#[test]
fn s7_every_node_answer_maps_to_one_step() {
    let park = |why, w| Step::Park { why, wait_ms: Some(w) };
    for a in [
        NodeAnswer::Hbp(HbpError::Unreachable("timeout")),
        NodeAnswer::Hbp(HbpError::BadAnswer("json")),
        NodeAnswer::Hbp(HbpError::BadStatus),
        denied(503, "busy"),
        denied(429, "slow_down"),
        denied(429, "busy"),
        denied(429, "too_many_uploads"),
        denied(429, "uploads_pending"),
        denied(429, "nonce_cache_full"),
        NodeAnswer::Hbp(HbpError::Gone),
    ] {
        assert_eq!(next_step(&a, Some(0), 60_000, 0), park(WHY_UNREACHABLE, 60_000), "{a:?}");
    }
    assert_eq!(next_step(&denied(503, "x"), None, 0, 0), park(WHY_UNREACHABLE, BACKOFF_FIRST_MS), "the ladder starts at 30 s");
    assert_eq!(next_step(&denied(503, "x"), None, i64::MAX, 0), park(WHY_UNREACHABLE, BACKOFF_MAX_MS), "and stops at 30 min");
    assert_eq!(next_step(&NodeAnswer::NotAccepting, None, 0, 0), park(WHY_FULL, FULL_WAIT_MS));
    assert_eq!(next_step(&NodeAnswer::OverCap, None, 0, 0), Step::Fail(WHY_TOO_BIG));
    assert_eq!(next_step(&denied(413, "over_quota"), None, 0, 0), Step::Fail(WHY_TOO_BIG));
    assert_eq!(next_step(&denied(413, "file_limit"), None, 0, 0), Step::Fail(WHY_TOO_BIG));
    for code in ["not_counted", "unclaimed", "wrong_scope"] {
        assert_eq!(next_step(&denied(403, code), None, 30_000, 0), park(WHY_REFUSED, REFUSED_WAIT_MS), "revoked waits for a roster push or 6 h, never the ladder");
    }
    assert_eq!(next_step(&NodeAnswer::Hbp(HbpError::KeyChanged), None, 0, 0), Step::Park { why: WHY_KEY_CHANGED, wait_ms: None });
    assert_eq!(next_step(&NodeAnswer::Hbp(HbpError::Local("x".into())), None, 0, 0), Step::Fail(WHY_LOCAL));
    assert_eq!(next_step(&denied(422, "index_mismatch"), None, 0, 0), Step::Fail(WHY_LOCAL));
    assert_eq!(next_step(&denied(410, "removed"), None, 0, 0), Step::Fail(WHY_LOCAL), "one removed blob never parks the node");
}

#[test]
fn s7_a_lying_node_clock_never_waits_past_a_day() {
    let daily = denied(429, "daily_bytes");
    // An hour before the node's midnight: an hour plus jitter.
    let now = 1_000 * DAY_S - 3_600;
    assert_eq!(next_step(&daily, Some(now), 0, 5_000), Step::Park { why: WHY_DAILY, wait_ms: Some(3_600_000 + 5_000) });
    // Any node time at all waits at most a day and ten minutes; a huge one too.
    for t in [0, 1, DAY_S - 1, i64::MAX / 2, -5, i64::MIN / 2] {
        match next_step(&daily, Some(t), 0, i64::MAX) {
            Step::Park { why: WHY_DAILY, wait_ms: Some(w) } => assert!((1..=DAILY_CAP_MS).contains(&w), "{t}: {w}"),
            s => panic!("{t}: {s:?}"),
        }
    }
    assert_eq!(next_step(&denied(429, "daily_writes"), None, 0, 0), Step::StatusFirst, "no clock: read a status, never 'no wait'");
}

#[test]
fn s7_a_file_over_a_daily_cap_fails_and_never_waits() {
    let size = 10 * MIB;
    let reserve = blob_send::reservation(size).unwrap();
    assert!(reserve > blob_send::reservation(size - 1).unwrap() || reserve >= size);
    assert_eq!(next_step(&NodeAnswer::OverCap, Some(0), 0, 0), Step::Fail(WHY_TOO_BIG));
}

// ── the source (U08) ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_the_reseal_source_serves_exactly_the_pinned_ciphertext() {
    let f = Fix::new(3 * MIB + 4321);
    let s = &f.sealed.sealed;
    let path = super::super::file_transfer::final_file_path(&f.fid, "bin");
    let src = ResealSource::new(&s.id, &s.key, &s.prefix, s.size, s.index.as_bytes().to_vec(), path.clone(), Arc::new(AtomicBool::new(false))).unwrap();
    let want = f.pinned();
    assert_eq!(src.len(), want.len() as u64);
    let c = CHUNK_CIPHER as usize;
    for (a, b) in [(0, 1), (0, want.len()), (c - 3, c + 5), (2 * c, 3 * c), (want.len() - 17, want.len()), (c, c + 1)] {
        let mut buf = vec![0u8; b - a];
        src.read_at(a as u64, &mut buf).unwrap();
        assert!(buf == want[a..b], "{a}..{b} is the pinned ciphertext");
    }
    let mut over = vec![0u8; 2];
    assert!(src.read_at(want.len() as u64 - 1, &mut over).is_err(), "never past the end");

    // One changed byte in our copy: that chunk refuses and nothing of it is copied.
    let mut changed = f.data.clone();
    changed[MIB as usize + 7] ^= 1;
    super::super::at_rest::write_all(&path, &changed).unwrap();
    let src = ResealSource::new(&s.id, &s.key, &s.prefix, s.size, s.index.as_bytes().to_vec(), path, Arc::new(AtomicBool::new(false))).unwrap();
    let mut buf = vec![0xAA; 10];
    src.read_at(0, &mut buf).unwrap();
    assert!(buf == want[..10], "chunk 0 still verifies");
    let mut buf = vec![0xAA; 10];
    assert!(src.read_at(c as u64, &mut buf).is_err(), "chunk 1 refuses");
    assert!(buf.iter().all(|b| *b == 0xAA), "no byte of a refused chunk reaches the body");
    assert!(src.failed(), "the job fails local");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_the_source_trusts_no_row_index_alone() {
    let f = Fix::new(MIB + 10);
    let s = &f.sealed.sealed;
    let path = super::super::file_transfer::final_file_path(&f.fid, "bin");
    let (_, other) = blob_send::seal_for_send(&f.data, true);
    let other = other.unwrap().sealed;
    // The row's index under the bound id: another seal's index does not hash to it.
    assert!(ResealSource::new(&s.id, &s.key, &s.prefix, s.size, other.index.as_bytes().to_vec(), path.clone(), Arc::new(AtomicBool::new(false))).is_err());
    // The right index with another key: the commitment refuses.
    assert!(ResealSource::new(&s.id, &other.key, &s.prefix, s.size, s.index.as_bytes().to_vec(), path, Arc::new(AtomicBool::new(false))).is_err());
}

// ── the placer end to end, against the fake ────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_queued_file_reaches_the_node_as_the_pinned_ciphertext() {
    let mut f = Fix::new(2 * MIB + 5);
    f.start();
    f.until("placed", |f| f.state() == Some((PLACED.into(), None))).await;
    assert!(*f.fake.got.lock().unwrap() == f.pinned(), "the node got exactly the pinned ciphertext");
    assert_eq!(f.fake.log.lock().unwrap()[..3], ["status", "head", "put"], "status, HEAD, then the upload");
    let mut states = Vec::new();
    while let Ok(NetworkEvent::FilePlacement { state, .. }) = f.rx.try_recv() {
        states.push(state);
    }
    assert_eq!(states.first().map(String::as_str), Some(UPLOADING));
    assert_eq!(states.last().map(String::as_str), Some(PLACED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_resume_finds_a_held_blob_and_uploads_nothing() {
    let f = Fix::new(MIB + 3);
    *f.fake.head.lock().unwrap() = Some(Ok(Some(f.pinned().len() as u64)));
    f.start();
    f.until("placed", |f| f.state() == Some((PLACED.into(), None))).await;
    assert_eq!(f.fake.count("put"), 0, "a blob the node holds whole is not uploaded again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_placer_runs_only_its_own_devices_rows() {
    let f = Fix::new(MIB);
    let other = "12D3KooWAnotherDeviceOfOurs";
    f.post("f".repeat(64).as_str(), "ffffffffffffffffffffffffffffffff", "small", Some(other));
    f.start();
    f.until("ours placed", |f| f.state() == Some((PLACED.into(), None))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.fake.count("put"), 1, "only our row ran");
    assert_eq!(f.w.store.placement_row(other, &"f".repeat(64)).map(|r| r.state), Some(QUEUED.into()), "another device's row is never run");
    assert!(f.w.store.placements_shown(&f.dev(), &["f".repeat(64)]).is_empty(), "and never shown here");
}

#[test]
fn s7_null_device_rows_are_dropped_not_adopted() {
    let _g = off::guard();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let path = tmp.path().join("m.db").to_string_lossy().to_string();
    {
        let s = MessageStore::open(&path, &"ab".repeat(32)).unwrap();
        s.conn_for_test()
            .execute("INSERT INTO blob_placements (file_id, node_id, idx, state) VALUES ('old', 'n', X'00', 'queued')", [])
            .unwrap();
    }
    // A copy at a new path is a database this process has never migrated.
    let copy = tmp.path().join("m2.db").to_string_lossy().to_string();
    std::fs::copy(&path, &copy).unwrap();
    let s = MessageStore::open(&copy, &"ab".repeat(32)).unwrap();
    let (state, why): (String, Option<String>) =
        s.conn_for_test().query_row("SELECT state, why FROM blob_placements WHERE file_id = 'old'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((state.as_str(), why.as_deref()), (DROPPED, Some("legacy")), "a row with no device is retired at open");
    assert!(s.placements_open("12D3KooWAnyDevice").is_empty());
}

#[test]
fn s7_another_devices_rows_show_no_caption_and_age_out() {
    let _g = off::guard();
    let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    let old = off::now() - 31 * 86_400_000;
    for (fid, device, at) in [("mine", "dev-me", old), ("theirs-old", "dev-other", old), ("theirs-new", "dev-other", off::now())] {
        s.conn_for_test()
            .execute(
                "INSERT INTO blob_placements (file_id, node_id, idx, state, device, queued_at, kind) VALUES (?1, 'n', X'00', 'queued', ?2, ?3, 'place')",
                rusqlite::params![fid, device, at],
            )
            .unwrap();
    }
    assert!(s.placements_shown("dev-me", &["theirs-new".into()]).is_empty(), "no caption for another device's job");
    s.prune_placements("dev-me", off::now()).unwrap();
    assert!(s.placement_row("dev-other", "theirs-old").is_none(), "a foreign row ages out after 30 days whatever its state");
    assert!(s.placement_row("dev-other", "theirs-new").is_some());
    assert!(s.placement_row("dev-me", "mine").is_some(), "our own queued row is never pruned");
}

// ── hides, wipes, node changes (U07, U10, U11) ─────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_post_hidden_before_or_during_upload_is_never_placed() {
    // Before: the hide drops the queued job; nothing is asked of the node.
    let f = Fix::new(MIB);
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    f.start();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(f.fake.count("put"), 0, "a hidden post is never uploaded");
    assert!(f.row(&f.fid).is_none());
    drop(f);

    // During: the upload stops at its next piece and the half-sent blob is deleted again.
    let f = Fix::new(3 * MIB);
    let (db, pass) = (f.db.clone(), f.pass.clone());
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap();
    })));
    f.start();
    f.until("tombstone gone", |f| f.fake.count("put") == 1 && f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    assert!(f.fake.got.lock().unwrap().is_empty(), "the upload never finished");
    assert!(f.row(&f.fid).is_none(), "no placed row, and the tombstone went once the node answered");
}

/// The hide finds a multipart upload (an abort tombstone), but every part already landed:
/// only the placer's re-check of the binding before `placed` deletes the whole blob.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_post_hidden_as_its_last_part_lands_is_deleted_again() {
    let f = Fix::new(MIB);
    *f.fake.multipart.lock().unwrap() = Some("0a".repeat(16));
    let (db, pass) = (f.db.clone(), f.pass.clone());
    *f.fake.after_put.lock().unwrap() = Some(Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap();
    }));
    f.start();
    f.until("the landed blob deleted", |f| f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("put"), 1);
    assert_eq!(f.fake.count("abort"), 0, "a finished upload has nothing to abort");
}

/// F12b: the resume point is saved before any part; a save that fails (here the job's row
/// was replaced) ends the upload before a byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_resume_point_that_cannot_be_saved_sends_nothing() {
    let f = Fix::new(MIB);
    *f.fake.multipart.lock().unwrap() = Some("0a".repeat(16));
    let (db, pass, dev, fid) = (f.db.clone(), f.pass.clone(), f.dev(), f.fid.clone());
    let (node_id, blob) = (f.node.node_id().unwrap(), f.sealed.sealed.id.hex());
    *f.fake.on_open.lock().unwrap() = Some(Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().placement_add_tombstone(&dev, &fid, &node_id, &blob, off::now());
    }));
    f.start();
    f.until("the upload ended at its open", |f| f.fake.count("open refused") == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(f.fake.got.lock().unwrap().is_empty(), "no part went before the resume point was saved");
}

/// A card whose ref the DM row does not pin is never uploaded (C3: binding before the first byte).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_ref_its_row_does_not_pin_is_never_uploaded() {
    let f = Fix::new(MIB);
    let (fid, mid) = (format!("{}e", &f.fid[..f.fid.len() - 1]), "fedcba9876543210fedcba9876543210");
    let s = &f.w.store;
    let friend = Ident::new(10, 1).master();
    s.insert_file_metadata(&fid, "b.bin", "bin", "x", f.data.len() as u64, 0, false, None, None, Some(mid), "dm", &friend, &f.master(), true, 1, None, None, None).unwrap();
    let r = blob_send::blob_ref_for(&f.sealed, &f.node).expect("ref");
    let json = serde_json::to_string(&r).unwrap();
    let node_id = f.node.node_id().unwrap();
    assert!(s.set_own_file_blob_job(&NewPlacement {
        fid: &fid, json: &json, node_id: &node_id, idx: f.sealed.sealed.index.as_bytes(), device: &f.dev(),
        lane: "small", size: f.data.len() as u64, node_only: false, now_ms: off::now(),
    }).unwrap());
    s.insert(&friend, "[file:y]", true, 3, Some("sig"), Some("pk"), Some(mid), None, Some(&fid), Some(3_000), None, RowV4::new(None, None)).unwrap();
    let path = super::super::file_transfer::final_file_path(&fid, "bin");
    super::super::at_rest::write_all(&path, &f.data).unwrap();
    s.mark_file_complete(&fid, &path.to_string_lossy()).unwrap();
    assert!(super::super::blob_ref::bound_blob(s, &f.master(), &fid).is_none(), "premise: the row pins nothing");
    s.set_dm_message_hidden(MID, 9).unwrap();
    f.start();
    f.until("the unbound job dropped", |f| {
        f.row(&fid).is_some_and(|r| r.state == DROPPED && r.why.as_deref() == Some(WHY_UNBOUND))
    })
    .await;
    assert_eq!(f.fake.count("put"), 0, "nothing of an unbound ref reaches the node");
}

/// After the wipe no run starts: no status, no upload, no tombstone, whatever is queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_wipe_before_a_tick_starts_nothing() {
    let f = Fix::new(MIB);
    f.w.store.placement_add_tombstone(&f.dev(), &"d".repeat(64), &f.node.node_id().unwrap(), &"0d".repeat(32), off::now());
    stop_for_wipe();
    f.start();
    queued(&f.dev());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(f.fake.log.lock().unwrap().is_empty(), "nothing reached the node: {:?}", f.fake.log.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_wipe_signals_only() {
    let f = Fix::new(3 * MIB);
    let started = Arc::new(AtomicBool::new(false));
    let s2 = started.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        s2.store(true, Ordering::SeqCst);
        let t = std::time::Instant::now();
        stop_for_wipe();
        assert!(t.elapsed() < Duration::from_millis(50), "the wipe returns at once");
    })));
    f.start();
    f.until("stopped", |f| started.load(Ordering::SeqCst) && f.fake.puts.load(Ordering::SeqCst) == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(f.fake.got.lock().unwrap().is_empty(), "no piece went after the wipe");
    assert_ne!(f.state().map(|s| s.0), Some(PLACED.into()));
    // A tick after the wipe starts nothing.
    f.start();
    f.post(&"e".repeat(64), "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", "small", None);
    queued(&f.dev());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.fake.puts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_changed_or_removed_own_node_drops_its_queued_jobs() {
    let f = Fix::new(MIB);
    *f.fake.status.lock().unwrap() = Some(Err(HbpError::Unreachable("connect")));
    f.start();
    f.until("waiting", |f| f.state().is_some_and(|s| s.0 == WAITING)).await;
    let other = off::addr(2);
    let own = node_offer::sign_own(&f.w.me.d[0], &f.master(), OwnBody::Node { endpoint: other.endpoint.clone(), key: other.key.clone(), removed: false }, off::now() + 10);
    assert!(matches!(node_offer::ingest_own(&f.w.store, &f.master(), &f.dev(), &own, off::now()), node_offer::Ingested::Stored { .. }));
    f.until("dropped", |f| f.state() == Some((DROPPED.into(), Some(WHY_NODE_CHANGED.into())))).await;
    assert_eq!(f.fake.count("put"), 0);
}

// ── parks and lanes (U05) ───────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_parked_node_costs_one_probe_per_rearm() {
    let f = Fix::new(MIB);
    for i in 0..5u8 {
        let fid = format!("{:0>64}", i);
        f.post(&fid, &format!("{:0>32}", i), "small", None);
    }
    *f.fake.status.lock().unwrap() = Some(Ok(facts(false)));
    f.start();
    f.until("parked", |f| park_of_for_test(&f.dev(), &f.node.node_id().unwrap()).is_some()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(f.fake.count("status"), 1, "one refusal parks the node; no other row asks");
    // Re-arm: the park's time is up. One probe, then every row goes.
    *f.fake.status.lock().unwrap() = None;
    with(&f.dev(), |d| d.parks.values_mut().for_each(|p| p.until_ms = Some(0)));
    with(&f.dev(), |d| d.cooldown.clear());
    wake(&f.dev());
    f.until("all placed", |f| f.fake.count("put") == 6).await;
    let log = f.fake.log.lock().unwrap().clone();
    let first_put = log.iter().position(|l| l == "put").unwrap();
    assert_eq!(log[..first_put].iter().filter(|l| *l == "status").count(), 3, "the refusal, ONE probe, then the job's own status");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_waiting_head_never_blocks_its_lane() {
    let f = Fix::new(MIB);
    let later = "1".repeat(64);
    f.post(&later, "11111111111111111111111111111111", "small", None);
    // The head waits for its own next try (not a node-wide park).
    f.w.store.placement_set(&f.dev(), &f.fid, &PlacementSet { state: WAITING, why: Some(WHY_UNREACHABLE), next_at: Some(off::now() + 3_600_000) }, off::now()).unwrap();
    f.start();
    f.until("the later row placed", |f| f.row(&later).is_some_and(|r| r.state == PLACED)).await;
    assert_eq!(f.state().map(|s| s.0), Some(WAITING.into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_every_wait_ends_after_thirty_days() {
    let f = Fix::new(MIB);
    f.w.store
        .conn_for_test()
        .execute(
            "UPDATE blob_placements SET state = 'waiting', why = 'daily', next_at = ?2, queued_at = ?3 WHERE file_id = ?1",
            rusqlite::params![f.fid, off::now() + 3_600_000, off::now() - GIVE_UP_MS - 1],
        )
        .unwrap();
    f.start();
    f.until("failed", |f| f.state() == Some((FAILED.into(), Some(WHY_DAILY.into())))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_reservation_over_a_daily_cap_fails_at_once() {
    let f = Fix::new(2 * MIB);
    *f.fake.status.lock().unwrap() = Some(Ok(StatusFacts { byte_caps: vec![MIB], ..facts(true) }));
    f.start();
    f.until("failed", |f| f.state() == Some((FAILED.into(), Some(WHY_TOO_BIG.into())))).await;
    assert_eq!(f.fake.count("put"), 0);
}

// ── tombstones (U21) ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_post_deleted_for_everyone_leaves_a_tombstone() {
    let f = Fix::new(MIB);
    f.start();
    f.until("placed", |f| f.state() == Some((PLACED.into(), None))).await;
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    let id = f.sealed.sealed.id.hex();
    f.until("deleted", |f| f.fake.count(&format!("delete {id}")) == 1).await;
    f.until("forgotten", |f| f.w.store.placement_row(&f.dev(), &f.fid).is_none()).await;
}

#[test]
fn s7_a_prune_never_deletes_from_the_node() {
    let _g = off::guard();
    let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    s.insert_file_metadata("fp", "a.bin", "bin", "x", 5, 0, false, None, None, Some(MID), "dm", "peer", "me", true, 1, None, None, None).unwrap();
    s.insert("peer", "[file:x]", true, 2, Some("sig"), Some("pk"), Some(MID), None, Some("fp"), Some(2_000), None, RowV4::new(None, None)).unwrap();
    s.conn_for_test()
        .execute("INSERT INTO blob_placements (file_id, node_id, idx, state, device, kind) VALUES ('fp', 'n', X'00', 'placed', 'dev-me', 'place')", [])
        .unwrap();
    s.prune_dm_messages_before("peer", 10).unwrap();
    let n: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM blob_placements WHERE kind <> 'place'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "a prune leaves no tombstone: the friend still reads it");
}

// ── progress (U12) ──────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_progress_events_are_paced() {
    let mut f = Fix::new(8 * MIB);
    let t0 = std::time::Instant::now();
    f.start();
    f.until("placed", |f| f.state() == Some((PLACED.into(), None))).await;
    let secs = t0.elapsed().as_secs_f64().ceil() as usize;
    let mut uploading = 0;
    while let Ok(ev) = f.rx.try_recv() {
        if let NetworkEvent::FilePlacement { state, .. } = ev
            && state == UPLOADING
        {
            uploading += 1;
        }
    }
    // 32 pieces of 256 KiB: the state change plus at most one progress event a second.
    assert!(uploading <= 2 + secs, "{uploading} uploading events in {secs} s");
}

// ── a crash between the files row and the DM row (U22, F13) ─────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_crash_before_the_dm_row_leaves_no_large_copy() {
    let f = Fix::new(MIB);
    let orphan = "a".repeat(64);
    let s = &f.w.store;
    let friend = Ident::new(10, 1).master();
    s.insert_file_metadata(&orphan, "a.bin", "bin", "x", f.data.len() as u64, 0, false, None, None, Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"), "dm", &friend, &f.master(), true, 1, None, None, None).unwrap();
    let r = blob_send::blob_ref_for(&f.sealed, &f.node).unwrap();
    let node_id = f.node.node_id().unwrap();
    s.set_own_file_blob_job(&NewPlacement {
        fid: &orphan, json: &serde_json::to_string(&r).unwrap(), node_id: &node_id, idx: f.sealed.sealed.index.as_bytes(),
        device: &f.dev(), lane: "large", size: f.data.len() as u64, node_only: true, now_ms: off::now() - UNBOUND_LARGE_MS - 1,
    }).unwrap();
    let path = super::super::file_transfer::final_file_path(&orphan, "bin");
    super::super::at_rest::write_all(&path, &f.data).unwrap();
    s.mark_file_complete(&orphan, &path.to_string_lossy()).unwrap();
    f.start();
    f.until("dropped", |f| f.row(&orphan).is_some_and(|r| r.state == DROPPED)).await;
    f.until("copy gone", |_| !path.exists()).await;
    assert!(f.w.store.get_file_metadata(&orphan).unwrap().is_none(), "its files row went with it");
    assert_eq!(f.row(&orphan).and_then(|r| r.why), Some(WHY_UNBOUND.into()));
}

// ── Clear downloads (U20, F6) ───────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_clear_downloads_keeps_a_file_still_copying_to_our_node() {
    let f = Fix::new(MIB);
    let _l = crate::api::storage::store_test_lock();
    let path = super::super::file_transfer::final_file_path(&f.fid, "bin");
    let friend = Ident::new(10, 1).master();
    crate::api::storage::set_test_store(MessageStore::open(&f.db, &f.pass).unwrap());
    let kept = |ctx: Option<&str>| {
        crate::api::storage_node::storage_node_kept_files(ctx.map(|_| "dm".to_owned()), ctx.map(str::to_owned)).unwrap()
    };
    crate::api::storage::clear_file_bytes_for_context("dm".into(), friend.clone()).unwrap();
    assert!(path.exists(), "the only copy our node still needs stays");
    assert!(f.w.store.get_file_metadata(&f.fid).unwrap().unwrap().disk_path.is_some(), "and its card keeps it");
    assert_eq!(kept(Some(&friend)), 1, "the Storage Manager says why it stayed");
    assert_eq!(kept(Some("someone-else")), 0, "only in its own conversation");
    crate::api::storage::clear_all_file_bytes().unwrap();
    assert!(path.exists(), "Clear all keeps it too");
    assert_eq!(kept(None), 1);
    // Once placed, it is an ordinary download again.
    f.w.store.placement_set(&f.dev(), &f.fid, &PlacementSet { state: PLACED, why: None, next_at: None }, off::now()).unwrap();
    assert_eq!(kept(None), 0, "a placed file is no longer kept");
    crate::api::storage::clear_file_bytes_for_context("dm".into(), friend).unwrap();
    assert!(!path.exists());
    crate::api::storage::get_store().lock().unwrap_or_else(|e| e.into_inner()).take();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_clear_all_never_removes_an_in_flight_send_temp() {
    let f = Fix::new(MIB);
    let _l = crate::api::storage::store_test_lock();
    let dir = super::super::file_transfer::files_dir();
    let temp = dir.join(format!("{}0a1b2c.tmp", super::super::large_send::TEMP_PREFIX));
    std::fs::write(&temp, b"half a sealed pass").unwrap();
    let orphan = dir.join("orphan.bin");
    std::fs::write(&orphan, b"nobody's").unwrap();
    crate::api::storage::set_test_store(MessageStore::open(&f.db, &f.pass).unwrap());
    crate::api::storage::clear_all_file_bytes().unwrap();
    assert!(temp.exists(), "a large send's temp survives Clear all");
    assert!(!orphan.exists(), "a real orphan still goes");
    crate::api::storage::get_store().lock().unwrap_or_else(|e| e.into_inner()).take();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_a_failed_local_placement_rearms_when_the_bytes_return() {
    let f = Fix::new(MIB);
    f.w.store.placement_set(&f.dev(), &f.fid, &PlacementSet { state: FAILED, why: Some(WHY_LOCAL), next_at: None }, off::now()).unwrap();
    let path = super::super::file_transfer::final_file_path(&f.fid, "bin");
    f.w.store.mark_file_complete(&f.fid, &path.to_string_lossy()).unwrap();
    assert_eq!(f.state(), Some((QUEUED.into(), None)), "the bytes are back: it goes again");
    f.w.store.placement_set(&f.dev(), &f.fid, &PlacementSet { state: FAILED, why: Some(WHY_TOO_BIG), next_at: None }, off::now()).unwrap();
    f.w.store.mark_file_complete(&f.fid, &path.to_string_lossy()).unwrap();
    assert_eq!(f.state(), Some((FAILED.into(), Some(WHY_TOO_BIG.into()))), "only a failure for want of our bytes re-arms");
}

// ── health (U17) ────────────────────────────────────────────────────────────

/// D11: the owner verdict goes to friends whose answer to our live offer for THIS node is
/// an accept; a decline, no answer, a withdraw or an accept of an older node learns nothing.
#[test]
fn s7_health_goes_only_to_counted_devices_of_accepted_friends() {
    let _g = off::guard();
    let ids: Vec<Ident> = (40..45).map(|n| Ident::new(n, 1)).collect();
    let w = off::world(Ident::new(31, 1), &ids.iter().collect::<Vec<_>>());
    let me = w.me.master();
    let (node, old) = (off::addr(1), off::addr(2));
    let t = off::now();
    let own = node_offer::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false }, t);
    assert!(matches!(node_offer::ingest_own(&w.store, &me, &w.me.dev(0), &own, t), node_offer::Ingested::Stored { .. }));
    let grants = node_offer::sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None }, t + 1);
    assert!(matches!(node_offer::ingest_own(&w.store, &me, &w.me.dev(0), &grants, t), node_offer::Ingested::Stored { .. }));
    // (offered node, answer, withdrawn after the answer)
    let plan = [(&node, Some(true), false), (&node, Some(false), false), (&node, None, false), (&old, Some(true), false), (&node, Some(true), true)];
    for (f, (addr, answer, withdraw)) in ids.iter().zip(plan) {
        let offer = node_offer::sign_offer(&w.me.d[0], &me, &f.master(), t + 2, Some(addr.clone()));
        node_offer::record_sent_offer(&w.store, &offer);
        if let Some(accept) = answer {
            let c = node_offer::sign_choice(&f.d[0], &f.master(), &me, &offer, accept, t + 3);
            assert!(!matches!(node_offer::ingest_choice(&w.store, &me, &f.dev(0), &c, t + 3), node_offer::Ingested::Refused(_)));
        }
        if withdraw {
            node_offer::record_sent_offer(&w.store, &node_offer::sign_offer(&w.me.d[0], &me, &f.master(), t + 4, None));
        }
    }
    let got = super::super::node_offer_wire::health_audience(&w.store, &me, &node, None);
    assert_eq!(got, vec![ids[0].master()], "only the friend who accepted this node");
    for (i, f) in ids.iter().enumerate() {
        let one = super::super::node_offer_wire::health_audience(&w.store, &me, &node, Some(&f.master()));
        assert_eq!(one.len(), usize::from(i == 0), "asking for one friend widens nothing");
    }
    let moved = node_offer::NodeAddr { key: node.key.clone(), endpoint: "https://moved.example.com/".into() };
    assert!(super::super::node_offer_wire::health_audience(&w.store, &me, &moved, None).is_empty(), "nobody accepted this node there");
}

/// F9: one probe samples our bound blobs over every conversation, never one conversation's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_the_health_probe_never_groups_blobs_by_conversation() {
    let f = Fix::new(64 * 1024);
    let mut ids = vec![f.sealed.sealed.id.hex()];
    for (i, peer) in [Ident::new(15, 1).master(), Ident::new(16, 1).master()].iter().enumerate() {
        let data = bytes(8 * 1024, 40 + i as u8);
        let (sha, sealed) = blob_send::seal_for_send(&data, true);
        let sealed = sealed.unwrap();
        let (fid, mid) = (format!("{sha}f"), format!("{:032x}", i + 7));
        let s = &f.w.store;
        s.insert_file_metadata(&fid, "b.bin", "bin", "x", data.len() as u64, 0, false, None, None, Some(&mid), "dm", peer, &f.master(), true, 1, None, None, None).unwrap();
        let r = blob_send::blob_ref_for(&sealed, &f.node).unwrap();
        let json = serde_json::to_string(&r).unwrap();
        assert!(s.set_own_file_blob_job(&NewPlacement {
            fid: &fid, json: &json, node_id: &f.node.node_id().unwrap(), idx: sealed.sealed.index.as_bytes(), device: &f.dev(),
            lane: "small", size: data.len() as u64, node_only: false, now_ms: off::now(),
        }).unwrap());
        s.insert(peer, "[file:x]", true, 2, Some("sig"), Some("pk"), Some(&mid), None, Some(&fid), Some(2_000), None, RowV4::new(r.pin().as_deref(), None)).unwrap();
        ids.push(sealed.sealed.id.hex());
    }
    // Only blobs our node took are sampled (REVIEW 8).
    f.w.store.conn_for_test().execute("UPDATE blob_placements SET state = 'placed'", []).unwrap();
    for _ in 0..5 {
        let mut got: Vec<String> = health_sample(&f.w.store, &f.master(), &f.node.node_id().unwrap()).into_iter().map(|(id, _)| id.hex()).collect();
        got.sort();
        let mut want = ids.clone();
        want.sort();
        assert_eq!(got, want, "three conversations, one blob each: all three sampled");
    }
}

/// U24 (D16): while a call throttles us, the large lane starts no body while the small lane
/// works, so photos go first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_the_small_lane_goes_first_while_throttled() {
    let f = Fix::new(2 * MIB);
    let big = "c".repeat(64);
    f.post(&big, "cccccccccccccccccccccccccccccccc", "large", None);
    note_call(&f.dev(), true);
    note_call_load(CallLoad { out_bps: 2_000_000, avail_out_bps: Some(2_000_000), loss_out: Some(0.1), rtt_ms: Some(400) });
    assert!(current_cap(&f.dev()).is_some(), "premise: throttled");
    let (fake, seen) = (f.fake.clone(), Arc::new(AtomicUsize::new(0)));
    let s2 = seen.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        std::thread::sleep(Duration::from_millis(400));
        s2.store(fake.puts.load(Ordering::SeqCst), Ordering::SeqCst);
    })));
    f.start();
    f.until("both placed", |f| [f.fid.clone(), big.clone()].iter().all(|x| f.row(x).is_some_and(|r| r.state == PLACED))).await;
    assert_eq!(seen.load(Ordering::SeqCst), 1, "the large lane waited while the small one ran");
}


// ── REVIEW (S7 code review) ────────────────────────────────────────────────

/// R-SN-32: a post deleted for everyone after it reached our node leaves a tombstone. A
/// placed row is pruned at 90 days, so a later deletion finds no row and the blob stays.
#[test]
fn s7_rev_a_post_deleted_after_its_placed_row_aged_out_still_deletes_from_the_node() {
    let _g = off::guard();
    let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    let old = off::now() - 91 * 86_400_000;
    s.insert_file_metadata("fp", "a.bin", "bin", "x", 5, 0, false, None, None, Some(MID), "dm", "peer", "me", true, 1, None, None, None).unwrap();
    s.insert("peer", "[file:x]", true, 2, Some("sig"), Some("pk"), Some(MID), None, Some("fp"), Some(2_000), None, RowV4::new(None, None)).unwrap();
    // The ref through the store's own writer (only blob_ref.rs names its column), then
    // this test's own job row in place of the one it writes.
    assert!(s.set_own_file_blob("fp", &format!("{{\"id\":\"{}\"}}", "ab".repeat(32)), "n", b"").unwrap());
    s.conn_for_test().execute("DELETE FROM blob_placements", []).unwrap();
    s.conn_for_test()
        .execute(
            "INSERT INTO blob_placements (file_id, node_id, idx, state, device, kind, queued_at, placed_at) VALUES ('fp', 'n', X'00', 'placed', 'dev-me', 'place', ?1, ?1)",
            rusqlite::params![old],
        )
        .unwrap();
    s.prune_placements("dev-me", off::now()).unwrap();
    s.set_dm_message_hidden(MID, 9).unwrap();
    assert!(s.placement_tombstone("dev-me", "fp").is_some(), "the deletion must still reach our node");
}

/// R-SN-26: finished rows and tombstones age out at 30 days; this device's own tombstones
/// never do (only the 4,096 cap), so one a node keeps refusing is retried for ever.
#[test]
fn s7_rev_this_devices_tombstones_age_out_after_thirty_days() {
    let _g = off::guard();
    let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    let old = off::now() - 31 * 86_400_000;
    assert!(s.placement_add_tombstone("dev-me", "ft", "n", &"ab".repeat(32), old));
    s.prune_placements("dev-me", off::now()).unwrap();
    assert!(s.placement_tombstone("dev-me", "ft").is_none(), "a 31-day-old tombstone of ours is still kept");
}

/// REVIEW 3 (D16, Vitalik Q6): in a call the device runs ONE body at a time, so each body
/// keeps the node's body floor; a photo posted while a large body streams waits for that
/// body's end instead of splitting the bucket with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_rev_a_call_runs_one_body_at_a_time() {
    let f = Fix::new(2 * MIB);
    let big = "c".repeat(64);
    // Only the large post at first: the small one arrives while the large body streams.
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    f.post(&big, "cccccccccccccccccccccccccccccccc", "large", None);
    note_call(&f.dev(), true);
    note_call_load(CallLoad { out_bps: 2_000_000, avail_out_bps: Some(2_000_000), loss_out: Some(0.1), rtt_ms: Some(400) });
    assert!(current_cap(&f.dev()).is_some(), "premise: throttled");
    let (dev, small, smid) = (f.dev(), "d".repeat(64), "dddddddddddddddddddddddddddddddd");
    let (db, pass, master) = (f.db.clone(), f.pass.clone(), f.master());
    let (node, data) = (f.node.clone(), bytes(MIB / 2, 9));
    let s2 = small.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        let s = MessageStore::open(&db, &pass).unwrap();
        let sealed = blob_send::seal_for_send(&data, true).1.unwrap();
        post_with(&s, &master, &dev, &node, &data, &sealed, &s2, smid, "small");
        queued(&dev);
        std::thread::sleep(Duration::from_millis(600));
    })));
    f.start();
    f.until("both placed", |f| [small.clone(), big.clone()].iter().all(|x| f.row(x).is_some_and(|r| r.state == PLACED))).await;
    assert_eq!(f.fake.most.load(Ordering::SeqCst), 1, "two bodies streamed at once in a call");
}

/// REVIEW 3: a body the node cuts while a call throttles us waits on its own job; the node
/// is not parked for every other upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_rev_a_body_cut_in_a_call_waits_alone_and_parks_no_node() {
    let f = Fix::new(MIB);
    note_call(&f.dev(), true);
    note_call_load(CallLoad { out_bps: 2_000_000, avail_out_bps: Some(2_000_000), loss_out: Some(0.1), rtt_ms: Some(400) });
    f.fake.put.lock().unwrap().push_back(Err(HbpError::Unreachable("slow")));
    f.start();
    f.until("waiting", |f| f.row(&f.fid).is_some_and(|r| r.state == WAITING)).await;
    let row = f.row(&f.fid).unwrap();
    assert!(row.next_at.is_some_and(|t| t > off::now()), "the job waits on its own: {row:?}");
    assert_eq!(park_of(&f.dev(), &f.node.node_id().unwrap()), None, "the node is not parked");
}

/// REVIEW 6: a single PUT that landed but whose answer was lost leaves a waiting row with no
/// resume point; a deletion of the post still reaches the node.
#[test]
fn s7_rev_a_lost_single_put_answer_still_deletes_from_the_node() {
    let _g = off::guard();
    let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    s.insert_file_metadata("fp", "a.bin", "bin", "x", 5, 0, false, None, None, Some(MID), "dm", "peer", "me", true, 1, None, None, None).unwrap();
    s.insert("peer", "[file:x]", true, 2, Some("sig"), Some("pk"), Some(MID), None, Some("fp"), Some(2_000), None, RowV4::new(None, None)).unwrap();
    for (state, sent, kept) in [("waiting", 5, true), ("failed", 5, true), ("queued", 5, true), ("queued", 0, false), ("dropped", 5, false)] {
        s.conn_for_test().execute("UPDATE messages SET hidden_at = NULL", []).unwrap();
        assert!(s.set_own_file_blob("fp", &format!("{{\"id\":\"{}\"}}", "ab".repeat(32)), "n", b"").unwrap());
        s.conn_for_test().execute("DELETE FROM blob_placements", []).unwrap();
        s.conn_for_test()
            .execute(
                "INSERT INTO blob_placements (file_id, node_id, idx, state, device, kind, queued_at, sent) VALUES ('fp', 'n', X'00', ?1, 'dev-me', 'place', 1, ?2)",
                rusqlite::params![state, sent],
            )
            .unwrap();
        s.set_dm_message_hidden(MID, 9).unwrap();
        let t = s.placement_tombstone("dev-me", "fp");
        if kept {
            assert!(t.as_ref().is_some_and(|t| t.kind == "delete"), "{state}: the deletion must still reach our node: {t:?}");
        } else {
            assert!(t.is_none(), "{state} with {sent} bytes sent: nothing on the node to delete: {t:?}");
        }
    }
}

/// REVIEW 8: the health probe asks only for blobs our node took; a queued, failed or
/// still-uploading one would read as missing and tell every friend the node is not ok.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_rev_the_health_probe_samples_only_placed_blobs() {
    let f = Fix::new(64 * 1024);
    let node_id = f.node.node_id().unwrap();
    for state in ["queued", "uploading", "waiting", "failed", "dropped"] {
        f.w.store.conn_for_test().execute("UPDATE blob_placements SET state = ?1", rusqlite::params![state]).unwrap();
        assert!(health_sample(&f.w.store, &f.master(), &node_id).is_empty(), "a {state} blob is not sampled");
    }
    f.w.store.conn_for_test().execute("UPDATE blob_placements SET state = 'placed'", []).unwrap();
    assert_eq!(health_sample(&f.w.store, &f.master(), &node_id).len(), 1, "a placed blob is");
}

/// REVIEW 3: in a call a photo posted while a large upload runs goes at the large one's
/// next part boundary (the large part ends its turn there), and still no two bodies stream
/// at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_rev_a_photo_goes_at_the_large_parts_boundary() {
    let mut f = Fix::new(2 * MIB);
    let big = "c".repeat(64);
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    f.post(&big, "cccccccccccccccccccccccccccccccc", "large", None);
    *f.fake.parts.lock().unwrap() = Some(4);
    note_call(&f.dev(), true);
    // Throttled, but with room above the node's floor: no gaps to wait out.
    note_call_load(CallLoad { out_bps: 0, avail_out_bps: Some(1_000_000_000), loss_out: Some(0.0), rtt_ms: Some(10) });
    assert!(current_cap(&f.dev()).is_some_and(|c| c >= blob_pace::BODY_MIN), "premise: throttled, no gap");
    let (dev, small, smid) = (f.dev(), "d".repeat(64), "dddddddddddddddddddddddddddddddd");
    let (db, pass, master) = (f.db.clone(), f.pass.clone(), f.master());
    let (node, data) = (f.node.clone(), bytes(MIB / 4, 9));
    let s2 = small.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB / 4, Box::new(move || {
        let s = MessageStore::open(&db, &pass).unwrap();
        let sealed = blob_send::seal_for_send(&data, true).1.unwrap();
        post_with(&s, &master, &dev, &node, &data, &sealed, &s2, smid, "small");
        queued(&dev);
        std::thread::sleep(Duration::from_millis(300));
    })));
    f.start();
    f.until("both placed", |f| [small.clone(), big.clone()].iter().all(|x| f.row(x).is_some_and(|r| r.state == PLACED))).await;
    assert_eq!(f.fake.most.load(Ordering::SeqCst), 1, "two bodies streamed at once in a call");
    let mut placed = Vec::new();
    while let Ok(ev) = f.rx.try_recv() {
        if let NetworkEvent::FilePlacement { file_id, state, .. } = ev
            && state == PLACED
        {
            placed.push(file_id);
        }
    }
    assert_eq!(placed.first(), Some(&small), "the photo went at the large upload's next part: {placed:?}");
}

/// REVIEW 6: a placed row outlives the 90 days without its index while its card exists, and
/// goes with its card.
#[test]
fn s7_rev_a_placed_row_drops_its_index_and_goes_with_its_card() {
    let _g = off::guard();
    let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    let old = off::now() - 91 * 86_400_000;
    s.insert_file_metadata("fp", "a.bin", "bin", "x", 5, 0, false, None, None, Some(MID), "dm", "peer", "me", true, 1, None, None, None).unwrap();
    for fid in ["fp", "gone"] {
        s.conn_for_test()
            .execute(
                "INSERT INTO blob_placements (file_id, node_id, idx, state, device, kind, queued_at, placed_at) VALUES (?1, 'n', X'00', 'placed', 'dev-me', 'place', ?2, ?2)",
                rusqlite::params![fid, old],
            )
            .unwrap();
    }
    s.prune_placements("dev-me", off::now()).unwrap();
    let kept = s.placement_row("dev-me", "fp").expect("a placed row stays while its card does");
    assert!(kept.idx.is_empty(), "but drops its index");
    assert!(s.placement_row("dev-me", "gone").is_none(), "a row whose card is gone goes");
}

// e16ka-keepalive (A-S7-9 fix round)

/// The placement states the app was told for `fid`, in order, and whether each came after a
/// `LargePass` named `marker`.
fn told(rx: &mut mpsc::Receiver<NetworkEvent>, fid: &str) -> Vec<(String, bool)> {
    let (mut out, mut past) = (Vec::new(), false);
    while let Ok(ev) = rx.try_recv() {
        match ev {
            NetworkEvent::FilePlacement { file_id, state, .. } if file_id == fid => out.push((state, past)),
            NetworkEvent::LargePass { message_id, .. } if message_id == "marker" => past = true,
            _ => {}
        }
    }
    out
}

fn last_told(states: &[(String, bool)]) -> String {
    states.last().map(|s| s.0.clone()).unwrap_or_default()
}

/// F1 (review proof rev_ka_a): a post hidden mid-upload leaves the app a terminal `dropped`;
/// without it Android's hold for the upload never ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16ka_a_hide_mid_upload_ends_the_apps_hold() {
    let mut f = Fix::new(3 * MIB);
    let (db, pass) = (f.db.clone(), f.pass.clone());
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap();
    })));
    f.start();
    f.until("tombstone gone", |f| f.fake.count("put") == 1 && f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let fid = f.fid.clone();
    let states = told(&mut f.rx, &fid);
    assert!(states.iter().any(|s| s.0 == UPLOADING), "premise: the app was told it uploads: {states:?}");
    assert_eq!(last_told(&states), DROPPED, "events for the hidden file: {states:?}; the app is left holding");
}

/// F1: a post hidden after its body landed whole (the job's own tombstone, no `placed`)
/// ends the app's hold too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16ka_b_hide_after_the_body_landed_ends_the_apps_hold() {
    let mut f = Fix::new(MIB);
    let (db, pass) = (f.db.clone(), f.pass.clone());
    *f.fake.after_put.lock().unwrap() = Some(Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap();
    }));
    f.start();
    f.until("tombstone gone", |f| f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let fid = f.fid.clone();
    let states = told(&mut f.rx, &fid);
    assert!(states.iter().any(|s| s.0 == UPLOADING), "premise: the app was told it uploads: {states:?}");
    assert_eq!(last_told(&states), DROPPED, "events for the hidden file: {states:?}");
}

/// F1: an end rides a bounded wait, never the drop-prone `try_send`: a full event channel
/// that drains late still gets `placed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16ka_c_a_full_event_channel_still_gets_the_end() {
    let mut f = Fix::new(MIB);
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(NetworkEvent::LargePass { message_id: "fill".into(), name: String::new(), sent: 0, total: 0, done: false }).unwrap();
    f.tx = tx;
    f.start();
    f.until("placed in the store", |f| f.row(&f.fid).is_some_and(|r| r.state == PLACED)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut states = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            Ok(Some(NetworkEvent::FilePlacement { file_id, state, .. })) if file_id == f.fid => {
                let end = state == PLACED;
                states.push(state);
                if end {
                    break;
                }
            }
            Ok(None) => break,
            _ => {}
        }
    }
    assert_eq!(states.last().map(String::as_str), Some(PLACED), "the end was dropped on a full channel: {states:?}");
}

/// F1: a cancelled job reports no more progress: a late `uploading` after the cancel would
/// hold the app again with nothing after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16ka_d_no_progress_after_a_cancel() {
    let mut f = Fix::new(3 * MIB);
    f.fake.sent_after_hook.store(true, Ordering::SeqCst);
    let (db, pass, tx) = (f.db.clone(), f.pass.clone(), f.tx.clone());
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap();
        // Past the progress throttle, so only the cancel can hold the next report back.
        std::thread::sleep(Duration::from_millis(1_100));
        tx.try_send(NetworkEvent::LargePass { message_id: "marker".into(), name: String::new(), sent: 0, total: 0, done: false }).unwrap();
    })));
    f.start();
    f.until("tombstone gone", |f| f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let fid = f.fid.clone();
    let states = told(&mut f.rx, &fid);
    assert!(!states.iter().any(|s| s.1 && s.0 == UPLOADING), "progress after the cancel: {states:?}");
    assert_eq!(last_told(&states), DROPPED, "{states:?}");
}

/// F1/F2: after the wipe the app hears nothing more of an upload (its hold already ended for
/// good in the app; a late `waiting` would only be noise).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16ka_e_nothing_is_told_after_a_wipe() {
    let mut f = Fix::new(3 * MIB);
    let tx = f.tx.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        tx.try_send(NetworkEvent::LargePass { message_id: "marker".into(), name: String::new(), sent: 0, total: 0, done: false }).unwrap();
        stop_for_wipe();
    })));
    f.start();
    f.until("the put ended", |f| f.fake.count("put") == 1 && !is_running(&f.dev(), &f.fid)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let fid = f.fid.clone();
    let states = told(&mut f.rx, &fid);
    assert!(states.iter().any(|s| !s.1 && s.0 == UPLOADING), "premise: the app was told it uploads: {states:?}");
    assert!(!states.iter().any(|s| s.1), "told after the wipe: {states:?}");
}

// e16pr-prune-keep (R-SN-32)

/// The job whose post stopped binding under it ended: nothing was deleted or aborted on
/// the node, no tombstone stays, and the app still heard a terminal `dropped`.
async fn assert_kept_on_the_node(mut f: Fix) {
    f.until("the job ended", |f| f.fake.count("put") == 1 && !is_running(&f.dev(), &f.fid)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!f.fake.got.lock().unwrap().is_empty(), "premise: the body landed whole");
    let log = f.fake.log.lock().unwrap().clone();
    assert_eq!((f.fake.count("delete"), f.fake.count("abort")), (0, 0), "the node was told to drop the blob: {log:?}");
    assert!(f.row(&f.fid).is_none(), "no tombstone is left for later: {:?}", f.row(&f.fid));
    let fid = f.fid.clone();
    let states = told(&mut f.rx, &fid);
    assert!(states.iter().any(|s| s.0 == UPLOADING), "premise: the app was told it uploads: {states:?}");
    assert_eq!(last_told(&states), DROPPED, "the app is left holding: {states:?}");
}

/// A prune while the upload runs: the friend still reads the post, so what lands stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr_a_a_prune_mid_upload_never_deletes_from_the_node() {
    let f = Fix::new(3 * MIB);
    *f.fake.multipart.lock().unwrap() = Some("0a".repeat(16));
    let (db, pass, friend) = (f.db.clone(), f.pass.clone(), Ident::new(10, 1).master());
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().prune_dm_messages_before(&friend, 10).unwrap();
    })));
    f.start();
    assert_kept_on_the_node(f).await;
}

/// A ref stripped for good as its body lands: the row goes, the node keeps the bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr_b_a_ref_killed_as_its_upload_lands_never_deletes_from_the_node() {
    let f = Fix::new(MIB);
    let (db, pass, fid) = (f.db.clone(), f.pass.clone(), f.fid.clone());
    *f.fake.after_put.lock().unwrap() = Some(Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().kill_file_blob(&fid).unwrap();
    }));
    f.start();
    assert_kept_on_the_node(f).await;
}

/// A file that expires as its body lands: expiry is local retention, never a deletion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr_c_an_expiry_as_the_upload_lands_never_deletes_from_the_node() {
    let f = Fix::new(MIB);
    let (db, pass, fid, vault) = (f.db.clone(), f.pass.clone(), f.fid.clone(), f.w._tmp.path().join("vault"));
    *f.fake.after_put.lock().unwrap() = Some(Box::new(move || {
        let cs = crate::vault::content_store::ContentStore::open(&db, &pass, &vault).unwrap();
        assert!(cs.mark_file_expired(&fid, 5).unwrap());
    }));
    f.start();
    assert_kept_on_the_node(f).await;
}

/// The node already held the blob whole and the post was hidden before HEAD, while its job
/// had sent nothing (so the hide left no tombstone): the hidden row alone deletes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr_d_a_post_hidden_before_its_held_blob_is_found_is_deleted() {
    let f = Fix::new(MIB);
    *f.fake.head.lock().unwrap() = Some(Ok(Some(f.pinned().len() as u64)));
    let (db, pass) = (f.db.clone(), f.pass.clone());
    *f.fake.on_head.lock().unwrap() = Some(Box::new(move || {
        MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap();
    }));
    f.start();
    f.until("the held blob deleted", |f| f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("put"), 0, "premise: nothing was uploaded");
}

/// Hidden for everyone, then pruned, as its last part lands: the hide's tombstone outlives
/// the prune and still deletes the whole blob.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr_e_a_post_hidden_then_pruned_as_it_lands_is_still_deleted() {
    let f = Fix::new(MIB);
    *f.fake.multipart.lock().unwrap() = Some("0a".repeat(16));
    let (db, pass, friend) = (f.db.clone(), f.pass.clone(), Ident::new(10, 1).master());
    *f.fake.after_put.lock().unwrap() = Some(Box::new(move || {
        let s = MessageStore::open(&db, &pass).unwrap();
        s.set_dm_message_hidden(MID, 9).unwrap();
        s.prune_dm_messages_before(&friend, 10).unwrap();
    }));
    f.start();
    f.until("the landed blob deleted", |f| f.fake.count("delete") == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("abort"), 0, "a finished upload has nothing to abort");
}

/// A deletion's tombstone outlives a prune, an expiry and a stripped ref of the same file.
#[test]
fn e16pr_f_a_prune_an_expiry_or_a_kill_keeps_a_deletions_tombstone() {
    let _g = off::guard();
    let dir = crate::test_tmp::tempdir().unwrap();
    let db = dir.path().join("pr.db").to_string_lossy().to_string();
    let pass = "ab".repeat(32);
    let s = MessageStore::open(&db, &pass).unwrap();
    for (fid, mid, peer) in [("fa", "a".repeat(32), "pa"), ("fk", "b".repeat(32), "pb"), ("fe", "c".repeat(32), "pb")] {
        s.insert_file_metadata(fid, "a.bin", "bin", "x", 5, 0, false, None, None, Some(&mid), "dm", peer, "me", true, 1, None, None, None).unwrap();
        s.insert(peer, "[file:x]", true, 2, Some("sig"), Some("pk"), Some(&mid), None, Some(fid), Some(2_000), None, RowV4::new(None, None)).unwrap();
        assert!(s.placement_add_tombstone("dev-me", fid, "n", &"ee".repeat(32), off::now()));
    }
    s.prune_dm_messages_before("pa", 10).unwrap();
    s.kill_file_blob("fk").unwrap();
    let cs = crate::vault::content_store::ContentStore::open(&db, &pass, &dir.path().join("vault")).unwrap();
    cs.mark_file_expired("fe", 5).unwrap();
    for fid in ["fa", "fk", "fe"] {
        assert!(s.placement_tombstone("dev-me", fid).is_some(), "{fid}'s deletion lost its tombstone");
    }
}

// e16pr2-fix-round (review F1, F2)

/// F1 (a): the completion answer was lost, so the row waits with its resume point while the
/// node already committed the blob; a deletion for everyone then aborts "no such upload"
/// and must still delete the blob.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_a_a_lost_completion_answer_still_deletes_a_hidden_post_from_the_node() {
    let f = Fix::new(MIB);
    *f.fake.multipart.lock().unwrap() = Some("0a".repeat(16));
    f.fake.put.lock().unwrap().push_back(Err(HbpError::Unreachable("transport")));
    f.fake.abort_gone.store(true, Ordering::SeqCst);
    f.start();
    f.until("waiting with its resume point", |f| f.row(&f.fid).is_some_and(|r| r.state == WAITING && r.mp_json.is_some())).await;
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    let id = f.sealed.sealed.id.hex();
    f.until("deleted and forgotten", |f| f.fake.count(&format!("delete {id}")) == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("abort"), 1, "the abort went first");
}

/// F1 (b): the process stopped between the node's commit and `placed`; the row still says
/// uploading with its resume point when the post is deleted for everyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_b_a_stop_before_placed_still_deletes_a_hidden_post_from_the_node() {
    let f = Fix::new(MIB);
    f.fake.abort_gone.store(true, Ordering::SeqCst);
    let mp = mp_to_json(&Multipart { upload: "0a".repeat(16), part_size: MIB, parts: 1 });
    let s = &f.w.store;
    s.placement_set(&f.dev(), &f.fid, &PlacementSet { state: UPLOADING, why: None, next_at: None }, off::now()).unwrap();
    assert!(s.placement_set_mp(&f.dev(), &f.fid, Some(&mp)).unwrap());
    s.set_dm_message_hidden(MID, 9).unwrap();
    assert_eq!(f.row(&f.fid).map(|r| r.kind), Some("abort".into()), "premise: the hide queued an abort");
    f.start();
    let id = f.sealed.sealed.id.hex();
    f.until("deleted and forgotten", |f| f.fake.count(&format!("delete {id}")) == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("put"), 0);
}

/// An abort the node answers for a live upload ends there: nothing committed, nothing to delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_c_an_aborted_live_upload_needs_no_delete() {
    let f = Fix::new(MIB);
    let mp = mp_to_json(&Multipart { upload: "0a".repeat(16), part_size: MIB, parts: 1 });
    let s = &f.w.store;
    s.placement_set(&f.dev(), &f.fid, &PlacementSet { state: UPLOADING, why: None, next_at: None }, off::now()).unwrap();
    assert!(s.placement_set_mp(&f.dev(), &f.fid, Some(&mp)).unwrap());
    s.set_dm_message_hidden(MID, 9).unwrap();
    f.start();
    f.until("aborted and forgotten", |f| f.fake.count("abort") == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("delete"), 0);
}

/// F1 (c): a hide landing right after the placer saw the post bind waits for `placed`, so
/// it finds a placed row and deletes the blob, never an abort of an upload already whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_d_a_hide_racing_placed_deletes_the_whole_blob() {
    let f = Fix::new(MIB);
    *f.fake.multipart.lock().unwrap() = Some("0a".repeat(16));
    let (db, pass) = (f.db.clone(), f.pass.clone());
    *AFTER_BIND_CHECK.lock().unwrap() = Some(Box::new(move || {
        std::thread::spawn(move || MessageStore::open(&db, &pass).unwrap().set_dm_message_hidden(MID, 9).unwrap());
        std::thread::sleep(Duration::from_millis(300));
    }));
    f.start();
    let id = f.sealed.sealed.id.hex();
    f.until("deleted and forgotten", |f| f.fake.count(&format!("delete {id}")) == 1 && f.row(&f.fid).is_none()).await;
    assert_eq!(f.fake.count("abort"), 0, "an abort of a whole upload deletes nothing: {:?}", f.fake.log.lock().unwrap());
}

/// F2: the send writes the job before the DM row; a placer run in between waits for the
/// row instead of dropping the job, and places it once the row is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_e_a_job_seen_before_its_dm_row_waits_for_it() {
    let f = Fix::new(MIB);
    let (fid, mid) = (format!("{}e", &f.fid[..f.fid.len() - 1]), "fedcba9876543210fedcba9876543210");
    let s = &f.w.store;
    let friend = Ident::new(10, 1).master();
    s.insert_file_metadata(&fid, "a.bin", "bin", "x", f.data.len() as u64, 0, false, None, None, Some(mid), "dm", &friend, &f.master(), true, 1, None, None, None).unwrap();
    let r = blob_send::blob_ref_for(&f.sealed, &f.node).unwrap();
    s.set_own_file_blob_job(&NewPlacement {
        fid: &fid, json: &serde_json::to_string(&r).unwrap(), node_id: &f.node.node_id().unwrap(), idx: f.sealed.sealed.index.as_bytes(),
        device: &f.dev(), lane: "small", size: f.data.len() as u64, node_only: false, now_ms: off::now(),
    }).unwrap();
    let path = super::super::file_transfer::final_file_path(&fid, "bin");
    super::super::at_rest::write_all(&path, &f.data).unwrap();
    s.mark_file_complete(&fid, &path.to_string_lossy()).unwrap();
    f.start();
    f.until("the job looked and waits", |f| f.row(&fid).is_some_and(|r| r.next_at.is_some())).await;
    assert_eq!(f.row(&fid).map(|r| r.state), Some("queued".into()), "a job whose row is coming is never dropped");
    s.insert(&friend, "[file:x]", true, 2, Some("sig"), Some("pk"), Some(mid), None, Some(&fid), Some(2_000), None, RowV4::new(r.pin().as_deref(), None)).unwrap();
    queued(&f.dev());
    f.until("placed", |f| f.row(&fid).is_some_and(|r| r.state == PLACED)).await;
}

/// F2: a small job whose DM row never came is dropped once F13's bound has passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_f_a_job_whose_dm_row_never_came_is_dropped_after_the_bound() {
    let f = Fix::new(MIB);
    let (fid, mid) = (format!("{}e", &f.fid[..f.fid.len() - 1]), "fedcba9876543210fedcba9876543210");
    let s = &f.w.store;
    let friend = Ident::new(10, 1).master();
    s.insert_file_metadata(&fid, "a.bin", "bin", "x", f.data.len() as u64, 0, false, None, None, Some(mid), "dm", &friend, &f.master(), true, 1, None, None, None).unwrap();
    let r = blob_send::blob_ref_for(&f.sealed, &f.node).unwrap();
    s.set_own_file_blob_job(&NewPlacement {
        fid: &fid, json: &serde_json::to_string(&r).unwrap(), node_id: &f.node.node_id().unwrap(), idx: f.sealed.sealed.index.as_bytes(),
        device: &f.dev(), lane: "small", size: f.data.len() as u64, node_only: false, now_ms: off::now() - UNBOUND_LARGE_MS - 1,
    }).unwrap();
    f.start();
    f.until("dropped", |f| f.row(&fid).is_some_and(|r| r.state == DROPPED)).await;
    assert_eq!(f.row(&fid).and_then(|r| r.why), Some(WHY_UNBOUND.into()));
}

/// F2: a large job whose DM row never came, seen by a running placer past F13's bound,
/// loses its job, files row and copy as F13's start sweep would.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16pr2_g_a_running_placer_drops_a_large_send_whose_row_never_came() {
    let f = Fix::new(MIB);
    f.start();
    f.until("the first post placed", |f| f.state() == Some((PLACED.into(), None))).await;
    let orphan = "a".repeat(64);
    let s = &f.w.store;
    let friend = Ident::new(10, 1).master();
    s.insert_file_metadata(&orphan, "a.bin", "bin", "x", f.data.len() as u64, 0, false, None, None, Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"), "dm", &friend, &f.master(), true, 1, None, None, None).unwrap();
    // The copy and its path first, as the large send writes them: the placer is already running.
    let path = super::super::file_transfer::final_file_path(&orphan, "bin");
    super::super::at_rest::write_all(&path, &f.data).unwrap();
    s.mark_file_complete(&orphan, &path.to_string_lossy()).unwrap();
    let r = blob_send::blob_ref_for(&f.sealed, &f.node).unwrap();
    s.set_own_file_blob_job(&NewPlacement {
        fid: &orphan, json: &serde_json::to_string(&r).unwrap(), node_id: &f.node.node_id().unwrap(), idx: f.sealed.sealed.index.as_bytes(),
        device: &f.dev(), lane: "large", size: f.data.len() as u64, node_only: true, now_ms: off::now() - UNBOUND_LARGE_MS - 1,
    }).unwrap();
    queued(&f.dev());
    f.until("dropped", |f| f.row(&orphan).is_some_and(|r| r.state == DROPPED)).await;
    f.until("copy gone", |_| !path.exists()).await;
    assert!(f.w.store.get_file_metadata(&orphan).unwrap().is_none(), "its files row went with it");
}

// e16-s9fix: a verdict is kept for whoever was away for it.

fn found(n: u8, ok: bool, owner: Option<&str>) -> HealthSend {
    HealthSend { addr: off::addr(n), ok, owner: owner.map(str::to_string) }
}

const H: i64 = 3_600_000;

/// Each device hears a verdict once in six hours, and a change of the answer or of the
/// address at once; what one device heard says nothing of another.
#[test]
fn s9_each_device_hears_a_verdict_on_a_change_or_after_six_hours() {
    let me = "s9-told";
    forget_health_for_test(me);
    let (t, bad) = (1_900_000_000_000, found(1, false, Some("owner")));
    let due = |to: &str, v: &HealthSend, at: i64| health_unheard(me, to, v, at);
    assert!(due("o1", &bad, t) && due("o2", &bad, t));
    note_health_told(me, "o1", &bad, t);
    assert!(!due("o1", &bad, t) && !due("o1", &bad, t + 6 * H - 1), "o1 heard it");
    assert!(due("o2", &bad, t + 1), "o2 did not");
    assert!(due("o1", &bad, t + 6 * H));
    assert!(due("o1", &found(1, true, Some("owner")), t + 1), "it works now");
    let moved = HealthSend { addr: node_offer::NodeAddr { key: off::addr(1).key, endpoint: "https://moved.example.com/".into() }, ..bad.clone() };
    assert!(due("o1", &moved, t + 1), "the same answer about a new address is news");
    assert!(due("o1", &found(1, false, None), t + 1), "a look at our node is another matter");
    assert!(due("o1", &bad, t - H), "a clock set back never silences it");
}

/// One verdict per node is kept, the last; a look at our own node is told late only within
/// its hour, a download's for as long as it is the last. The books are bounded.
#[test]
fn s9_the_last_verdict_on_each_node_is_kept_with_its_age() {
    let (me, t) = ("s9-kept", 1_900_000_000_000);
    forget_health_for_test(me);
    forget_health_for_test("s9-other");
    keep_health(me, found(1, true, Some("x")), t);
    keep_health(me, found(1, false, Some("x")), t + 5);
    keep_health(me, found(2, true, Some("y")), t + 6);
    keep_health(me, found(3, true, None), t + 7);
    keep_health("s9-other", found(4, true, Some("x")), t);
    let kept = |friend: Option<&str>, at: i64| {
        let mut v = kept_health(me, friend, at);
        v.sort_by_key(|(send, age)| (*age, send.owner.clone()));
        v
    };
    let (own, y, x) = (found(3, true, None), found(2, true, Some("y")), found(1, false, Some("x")));
    assert_eq!(kept(None, t + 10), [(own.clone(), 3), (y.clone(), 4), (x.clone(), 5)]);
    assert_eq!(kept(Some("x"), t + 10), [(own.clone(), 3), (x.clone(), 5)], "y's node is not x's business");
    assert_eq!(kept(Some("z"), t + 7 + H - 1), [(own.clone(), (H - 1) as u64)]);
    assert_eq!(kept(Some("x"), t + 7 + H), [(x.clone(), (H + 2) as u64)], "an old look at our node waits for the next one");
    assert_eq!(kept(Some("y"), t), [(own, 0), (y, 0)], "a clock set back makes no age");

    for i in 0..2 * HEALTH_KEPT as i64 {
        keep_health(me, found(1, true, Some(&format!("friend-{i}"))), t + 100 + i);
        note_health_told(me, &format!("dev-{i}"), &x, t + i * H);
    }
    assert!(kept_health(me, None, t).len() <= HEALTH_KEPT && health_book().lock().unwrap().kept.len() <= HEALTH_KEPT);
    for i in [2 * HEALTH_KEPT - 1, 2 * HEALTH_KEPT - 2, HEALTH_KEPT + 1] {
        assert_eq!(kept(Some(&format!("friend-{i}")), t + 2 * H).len(), 1, "the newest stay: {i}");
    }
    assert!(health_book().lock().unwrap().told.len() <= HEALTH_KEPT, "stamps that ran out go");
    forget_health_for_test(me);
}

/// A call that starts inside the first large file finds the speed its finished parts
/// showed, not the guess for an uplink nobody measured.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s9_a_call_inside_the_first_upload_finds_its_speed_measured() {
    let mut f = Fix::new(MIB / 4);
    let big = "c".repeat(64);
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    f.data = bytes(12 * MIB, 5);
    f.sealed = blob_send::seal_for_send(&f.data, true).1.unwrap();
    f.post(&big, "cccccccccccccccccccccccccccccccc", "large", None);
    *f.fake.parts.lock().unwrap() = Some(2);
    // Known: this wire takes a part in half a second, so 12 MiB/s or a little more.
    let (dev, heard) = (f.dev(), Arc::new(Mutex::new(None)));
    let h = heard.clone();
    let fake = f.fake.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        std::thread::sleep(Duration::from_millis(500));
        *fake.mid_put.lock().unwrap() = Some((8 * MIB, Box::new(move || {
            note_call(&dev, true);
            *h.lock().unwrap() = current_cap(&dev);
            note_call(&dev, false);
        })));
    })));
    f.start();
    f.until("placed", |f| f.row(&big).is_some_and(|r| r.state == PLACED)).await;
    let cap = heard.lock().unwrap().expect("a cap in the call");
    assert!(cap > 100.0 * 1024.0, "{cap:.0} B/s: a quarter of the guess is 62,500, nothing was measured");
    assert!(cap < 16.0 * MIB as f64 / 4.0, "{cap:.0} B/s: a part's time runs from its start to the node's answer");
}

/// A body a call slowed teaches nothing, also when the call is over before it ends: the
/// next call would start from that crawl.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s9_a_body_a_call_slowed_teaches_no_speed() {
    for starts_in_the_call in [true, false] {
        let mut f = Fix::new(MIB / 4);
        let big = "c".repeat(64);
        f.w.store.set_dm_message_hidden(MID, 9).unwrap();
        f.data = bytes(8 * MIB, 5);
        f.sealed = blob_send::seal_for_send(&f.data, true).1.unwrap();
        f.post(&big, "cccccccccccccccccccccccccccccccc", "large", None);
        *f.fake.parts.lock().unwrap() = Some(1);
        let (dev, fake) = (f.dev(), f.fake.clone());
        if starts_in_the_call {
            note_call(&dev, true);
        }
        *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
            note_call(&dev, true);
            *fake.mid_put.lock().unwrap() = Some((2 * MIB, Box::new(move || note_call(&dev, false))));
        })));
        f.start();
        f.until("placed", |f| f.row(&big).is_some_and(|r| r.state == PLACED)).await;
        note_call(&f.dev(), true);
        assert_eq!(current_cap(&f.dev()), Some(2_000_000.0 / 8.0 / 4.0), "from the start {starts_in_the_call}: still the guess");
    }
}

/// The pieces of a running upload are what the throttle learns a slower line from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s9_an_upload_tells_the_throttle_what_it_sent() {
    let mut f = Fix::new(MIB / 4);
    let big = "c".repeat(64);
    f.w.store.set_dm_message_hidden(MID, 9).unwrap();
    f.data = bytes(8 * MIB, 5);
    f.sealed = blob_send::seal_for_send(&f.data, true).1.unwrap();
    f.post(&big, "cccccccccccccccccccccccccccccccc", "large", None);
    *f.fake.parts.lock().unwrap() = Some(1);
    let sample = |loss| CallLoad { out_bps: 0, avail_out_bps: Some(1_000_000_000), loss_out: Some(loss), rtt_ms: Some(10) };
    let (dev, fake, heard) = (f.dev(), f.fake.clone(), Arc::new(Mutex::new(None)));
    let h = heard.clone();
    *f.fake.mid_put.lock().unwrap() = Some((MIB, Box::new(move || {
        note_call(&dev, true);
        note_call_load(sample(0.0));
        *fake.mid_put.lock().unwrap() = Some((2 * MIB, Box::new(move || {
            std::thread::sleep(Duration::from_millis(100));
            note_call_load(sample(0.5));
            *h.lock().unwrap() = current_cap(&dev);
            note_call(&dev, false);
        })));
    })));
    f.start();
    f.until("placed", |f| f.row(&big).is_some_and(|r| r.state == PLACED)).await;
    let cap = heard.lock().unwrap().expect("a cap in the call");
    assert!(cap < MIB as f64, "{cap:.0} B/s after one piece in a tenth of a second and half the packets lost");
}

/// What the app shows of our box's space comes from its last status, and after an upload that
/// is the one from before it: the box is asked again, once for all that landed together, and
/// the app is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e16fix2_the_boxs_space_is_read_again_after_uploads_once_for_an_album() {
    let mut f = Fix::new(MIB);
    let fids: Vec<String> = (0..4u8).map(|i| format!("{i:0>64}")).collect();
    for (i, fid) in fids.iter().enumerate() {
        f.post(fid, &format!("{i:0>32}"), "small", None);
    }
    f.start();
    let placed = |f: &Fix, fid: &str| f.row(fid).is_some_and(|r| r.state == PLACED);
    f.until("all five placed", |f| placed(f, &f.fid) && fids.iter().all(|fid| placed(f, fid))).await;
    let asks = f.fake.count("status");
    f.until("the box asked again", |f| f.fake.count("status") > asks).await;
    let me = f.master();
    let told = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match f.rx.recv().await {
                Some(NetworkEvent::NodeLinkChanged { peer }) if peer == me => break,
                Some(_) => {}
                None => std::future::pending().await,
            }
        }
    });
    assert!(told.await.is_ok(), "an open page hears of the new number");
    // Absence: one ask for all of them, so nothing marks a second one missing.
    tokio::time::sleep(FIGURES_WAIT + Duration::from_secs(1)).await;
    assert_eq!(f.fake.count("status"), asks + 1);
    // The next upload is asked about as well.
    f.post(&"d".repeat(64), "dddddddddddddddddddddddddddddddd", "small", None);
    queued(&f.dev());
    f.until("placed", |f| placed(f, &"d".repeat(64))).await;
    let asks = f.fake.count("status");
    f.until("asked once more", |f| f.fake.count("status") > asks).await;
}
