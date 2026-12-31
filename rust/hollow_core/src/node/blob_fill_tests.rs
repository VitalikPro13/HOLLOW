//! S6 fill tests: the plan, the fill against a scripted TLS node (honest or lying), the
//! completion gate, partials, space, slots and the ask-table rules. Every platform.

use std::sync::atomic::AtomicUsize;

use ed25519_dalek::SigningKey;

use super::*;
use crate::node::blob::BlobOpener;
use crate::node::file_asks::{self, FileAskContext, NodeAsk, NodeLeg, PendingFileAsk};
use crate::node::hbp_client::tests::{self as hbp, Evil};
use crate::node::node_offer::tests::{self as off, Ident};
use crate::node::node_offer::{self, NodeAddr, OwnBody};
use crate::node::types::Since;
use crate::storage::messages::{BlobBind, RowV4};

const MID: &str = "0123456789abcdef0123456789abcdef";
const MIB: u64 = 1 << 20;

fn bytes(size: u64, seed: u8) -> Vec<u8> {
    (0..size).map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed) ^ ((i >> 13) as u8)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    Ours,
    Friends,
}

struct Opts {
    size: u64,
    whose: Whose,
    mode: Evil,
    accept: bool,
    /// The blob seals other bytes than the file id names (a malicious author).
    other_bytes: bool,
    /// REV: a client whose idle timeout is long (10 s), so a stalled window stays open.
    slow: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { size: 5 * MIB + 1234, whose: Whose::Friends, mode: Evil::Honest, accept: true, other_bytes: false, slow: false }
    }
}

type RangeHook = Arc<Mutex<Option<Box<dyn FnMut(usize) + Send>>>>;
type Xform = Arc<Mutex<Option<Box<dyn FnMut(usize, hbp::Raw) -> hbp::Raw + Send>>>>;

struct Fix {
    w: off::World,
    friend: Ident,
    _t: hbp::TlsMat,
    raw: hbp::RawServer,
    addr: NodeAddr,
    ctx: FillCtx,
    events: mpsc::Receiver<NetworkEvent>,
    cmds: mpsc::Receiver<NodeCommand>,
    data: Vec<u8>,
    fid: String,
    author: String,
    on_range: RangeHook,
    xform: Xform,
    _g: std::sync::MutexGuard<'static, ()>,
}

impl Fix {
    #[allow(clippy::await_holding_lock)] // the guard serializes these tests for their whole life
    async fn new(o: Opts) -> Fix {
        let g = off::guard();
        let me = Ident::new(30, 1);
        let friend = Ident::new(10, 1);
        let w = off::world(me, &[&friend]);
        let root = w._tmp.path().to_path_buf();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &root) };
        let db = root.join("node_offer.db").to_string_lossy().to_string();
        let pass = "ab".repeat(32);
        super::super::at_rest::reset_for_test();
        super::super::at_rest::init(&db, &pass).expect("ring");
        reset_for_test();
        super::super::disk_space::set_free_for_test(None);
        crate::node::file_handler::set_auto_download_conf(169, Default::default());

        let data = bytes(o.size, 7);
        let blob_bytes = if o.other_bytes { bytes(o.size, 99) } else { data.clone() };
        let (_, sealed) = super::super::blob_send::seal_for_send(&blob_bytes, true);
        let sealed = sealed.expect("sealed");
        let opener = BlobOpener::new(
            &sealed.sealed.id,
            &sealed.sealed.key,
            &sealed.sealed.prefix,
            o.size,
            sealed.sealed.index.as_bytes().to_vec(),
        )
        .expect("opener");
        let mut ct = Vec::new();
        opener
            .reseal(&blob_bytes[..], |_, c| {
                ct.extend_from_slice(c);
                Ok(())
            })
            .expect("ciphertext");
        let s4 = hbp::Sealed {
            plain: blob_bytes.clone(),
            ct: Arc::new(ct),
            index: super::super::blob::BlobIndex::parse(sealed.sealed.index.as_bytes().to_vec()).expect("index"),
            m: BlobMaterial {
                id: BlobId::parse(&sealed.sealed.id.hex()).expect("id"),
                key: BlobKey::parse(&sealed.sealed.key.hex()).expect("key"),
                prefix: NoncePrefix::parse(&sealed.sealed.prefix.hex()).expect("prefix"),
                size: o.size,
            },
        };

        let t = hbp::tls();
        let lookup = Arc::new(hbp::MapLookup::default());
        let timeouts = if o.slow {
            crate::node::hbp_client::Timeouts { idle: Duration::from_secs(10), bulk_base: Duration::from_secs(30), ..hbp::quick() }
        } else {
            hbp::quick()
        };
        let client = hbp::client(&t, &lookup, timeouts);
        let key = SigningKey::from_bytes(&[0x31; 32]);
        let inner = hbp::evil(key.clone(), &s4, o.mode);
        let on_range: RangeHook = Arc::new(Mutex::new(None));
        let seen = Arc::new(AtomicUsize::new(0));
        let xform: Xform = Arc::new(Mutex::new(None));
        let (hook, count, xf) = (on_range.clone(), seen.clone(), xform.clone());
        let handler: hbp::Handler = Arc::new(move |head: &str| {
            let mut n = 0;
            if head.to_ascii_lowercase().contains("\r\nrange:") {
                n = count.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(f) = hook.lock().unwrap().as_mut() {
                    f(n);
                }
            }
            let out = inner(head);
            if n > 0 && let Some(x) = xf.lock().unwrap().as_mut() {
                return x(n, out);
            }
            out
        });
        let raw = hbp::raw_server(&t, Some(handler)).await;
        let host = if o.whose == Whose::Ours { "own.test" } else { "friend.test" };
        let addr = NodeAddr { key: hex::encode(key.verifying_key().to_bytes()), endpoint: format!("https://{host}:{}/", raw.port) };

        let r = super::super::blob_send::blob_ref_for(&sealed, &addr).expect("ref");
        let me = w.me.master();
        let author = if o.whose == Whose::Ours { me.clone() } else { friend.master() };
        let sha = super::super::file_commit::sha256_hex(&data);
        let fid = super::super::file_commit::file_id_for(&super::super::file_commit::FileCommit {
            author: &author, mid: MID, size: o.size, sha256: &sha, name: "clip.mp4", ext: "mp4", vthumb: None,
        });
        let mine = o.whose == Whose::Ours;
        w.store
            .insert_file_metadata(&fid, "clip.mp4", "mp4", "video/mp4", o.size, 0, false, None, None, Some(MID), "dm",
                &friend.master(), &author, mine, 1, None, None, Some(&sha))
            .expect("card");
        let pin = r.pin().expect("pin");
        w.store
            .insert(&friend.master(), "[file:x]", mine, 2, Some("sig"), Some("pk"), Some(MID), None, None, Some(2_000), None,
                RowV4::new(Some(&pin), None))
            .expect("row");
        let json = serde_json::to_string(&r).expect("json");
        let bound = w.store.set_file_blob(&BlobBind {
            fid: &fid, json: &json, size: o.size, mid: MID, author: &author, pin: &pin, local_master: &me, from_author: true, lender: None,
        });
        assert_eq!(bound, Ok(true), "the ref binds");
        assert!(super::super::blob_ref::bound_blob(&w.store, &me, &fid).is_some());

        let t0 = off::now();
        if o.whose == Whose::Ours {
            let s = node_offer::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr.endpoint.clone(), key: addr.key.clone(), removed: false }, t0);
            node_offer::ingest_own(&w.store, &me, &w.me.dev(0), &s, t0);
        } else {
            let offer = node_offer::sign_offer(&friend.d[0], &friend.master(), &me, t0, Some(addr.clone()));
            node_offer::ingest_offer(&w.store, &me, &friend.dev(0), &offer, t0);
            if o.accept {
                node_offer::record_own_choice(&w.store, &node_offer::sign_choice(&w.me.d[0], &me, &friend.master(), &offer, true, t0 + 1));
            }
        }
        let (event_tx, events) = mpsc::channel(1024);
        let (cmd_tx, cmds) = mpsc::channel(64);
        let ctx = FillCtx { local_master: me, device: w.me.dev(0), db_path: db, db_passphrase: pass, event_tx, cmd_tx };
        set_client(&ctx.device, Some(client));
        Fix { w, friend, _t: t, raw, addr, ctx, events, cmds, data, fid, author, on_range, xform, _g: g }
    }

    fn on_range(&self, f: impl FnMut(usize) + Send + 'static) {
        *self.on_range.lock().unwrap() = Some(Box::new(f));
    }

    fn plan(&self) -> Result<Plan, NoPlan> {
        plan(&self.w.store, &self.ctx.local_master, &self.fid)
    }

    fn partial(&self) -> PathBuf {
        let r = super::super::blob_ref::bound_blob(&self.w.store, &self.ctx.local_master, &self.fid).expect("bound");
        partial_path(&self.fid, &part_tag(&r), "mp4")
    }

    fn bound(&self) -> bool {
        super::super::blob_ref::bound_blob(&self.w.store, &self.ctx.local_master, &self.fid).is_some()
    }

    fn dead(&self) -> bool {
        self.w.store.file_blob_dead(&self.fid)
    }

    async fn fill(&mut self) -> Outcome {
        assert!(start(&self.ctx, &self.fid, false), "a slot is free");
        self.ended().await
    }

    async fn ended(&mut self) -> Outcome {
        loop {
            match tokio::time::timeout(Duration::from_secs(30), self.cmds.recv()).await {
                Ok(Some(NodeCommand::NodeFillEnded { file_id, outcome, .. })) if file_id == self.fid => return outcome,
                Ok(Some(_)) => {}
                other => panic!("no fill outcome: {}", other.is_ok()),
            }
        }
    }

    fn completed_event(&mut self) -> Option<String> {
        let mut out = None;
        while let Ok(e) = self.events.try_recv() {
            if let NetworkEvent::FileCompleted { file_id, disk_path } = e
                && file_id == self.fid
            {
                out = Some(disk_path);
            }
        }
        out
    }

    fn blob_gets(&self) -> usize {
        self.raw.requests.lock().unwrap().iter().filter(|l| l.contains("/b/") && !l.contains(".idx")).count()
    }
}

// ── pure rules ──────────────────────────────────────────────────────────────

#[test]
fn s6_verdicts_map_every_read_failure() {
    use super::super::blob::BlobError;
    let f = |tried: Vec<HbpError>| ReadFailure { tried, delivered: 0 };
    let cases: Vec<(Vec<HbpError>, Outcome)> = vec![
        (vec![HbpError::BadRef(BlobError::KeyMismatch)], Outcome::Ref),
        (vec![HbpError::Gone, HbpError::BadRef(BlobError::KeyMismatch)], Outcome::Ref),
        (vec![HbpError::KeyChanged, HbpError::Unreachable("x")], Outcome::Changed),
        (vec![HbpError::Gone], Outcome::Gone),
        (vec![HbpError::Gone, HbpError::Gone], Outcome::Gone),
        (vec![HbpError::Gone, HbpError::Unreachable("slow")], Outcome::Unreachable),
        (vec![HbpError::WrongBytes(BlobError::ChunkHash)], Outcome::Unreachable),
        (vec![HbpError::WrongBytes(BlobError::IdMismatch)], Outcome::Unreachable),
        (vec![HbpError::Denied { status: 403, code: "x".into() }], Outcome::Unreachable),
        (vec![HbpError::BadStatus], Outcome::Unreachable),
        (vec![HbpError::Refused("redirect")], Outcome::Unreachable),
        (vec![HbpError::Refused("address")], Outcome::Unreachable),
        (vec![HbpError::Refused(crate::node::hbp_client::HOME)], Outcome::HomeNetwork),
        (vec![HbpError::BadAnswer("x")], Outcome::Unreachable),
        (vec![], Outcome::Unreachable),
        (vec![HbpError::Local("disk".into())], Outcome::Local),
        (vec![HbpError::Local(NO_SPACE.into())], Outcome::NoSpace),
    ];
    for (tried, want) in cases {
        let label = format!("{tried:?}");
        assert_eq!(verdict(&f(tried)), want, "{label}");
    }
}

#[test]
fn s6_windows_start_at_the_wanted_chunk_and_stop_at_the_next_present_one() {
    let p = |have: &[u32], n: u32| (0..n).map(|i| have.contains(&i)).collect::<Vec<_>>();
    let w = |v: &[u32]| v.iter().copied().collect::<std::collections::BTreeSet<u32>>();
    assert_eq!(pick_window(&p(&[], 10), &w(&[]), 0), Some((0, WINDOW_CHUNKS - 1)));
    assert_eq!(pick_window(&p(&[0, 1, 2], 10), &w(&[]), 0), Some((3, 3 + WINDOW_CHUNKS - 1)));
    // A want goes first and the window stops before the next present chunk.
    assert_eq!(pick_window(&p(&[6], 10), &w(&[5]), 0), Some((5, 5)));
    // After the last want playback goes forward, then wraps to the start.
    assert_eq!(pick_window(&p(&[0, 1, 8], 10), &w(&[]), 7), Some((7, 7)));
    assert_eq!(pick_window(&p(&[7, 8, 9], 10), &w(&[]), 7), Some((0, WINDOW_CHUNKS - 1)));
    // A want already present is skipped.
    assert_eq!(pick_window(&p(&[3], 10), &w(&[3]), 9), Some((9, 9)));
    assert_eq!(pick_window(&p(&[0, 1, 2], 3), &w(&[]), 0), None);
}

#[test]
fn s6_a_swept_pull_over_the_threshold_gets_no_node_leg() {
    let _g = crate::node::resolver::test_lock();
    crate::node::file_handler::set_auto_download_conf(169, Default::default());
    let big = 200 * MIB;
    assert!(!leg_allowed(false, big, "clip.mp4", "mp4", "m"), "a sweep never starts a fill above the threshold");
    assert!(leg_allowed(true, big, "clip.mp4", "mp4", "m"), "a tap does");
    assert!(leg_allowed(false, 50 * MIB, "clip.mp4", "mp4", "m"), "a size the setting takes may fill from a sweep");
    crate::node::file_handler::set_auto_download_conf(0, Default::default());
    assert!(!leg_allowed(false, MIB, "clip.mp4", "mp4", "m"), "auto-download off: sweeps fill nothing");
    assert!(leg_allowed(false, 90_000, "voice_1.ogg", "ogg", "m"), "but a genuine voice note");
    crate::node::file_handler::set_auto_download_conf(169, Default::default());
}

// ── the plan ────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_the_plan_uses_only_the_authors_hinted_node() {
    // A friend's file, offer accepted: their node.
    let f = Fix::new(Opts::default()).await;
    let p = f.plan().expect("plan");
    assert!(!p.target.own);
    assert_eq!(p.target.addr, f.addr);
    assert_eq!(p.author, f.friend.master());
    // Our own node set too, and hinted: a friend's file still never uses it.
    let me = f.ctx.local_master.clone();
    let s = node_offer::sign_own(&f.w.me.d[0], &me, OwnBody::Node { endpoint: f.addr.endpoint.clone(), key: "22".repeat(32), removed: false }, off::now());
    node_offer::ingest_own(&f.w.store, &me, &f.w.me.dev(0), &s, off::now());
    assert!(!f.plan().expect("plan").target.own);
    drop(f);

    // No accept: the offer is there, the node is not ours to use.
    let f = Fix::new(Opts { accept: false, ..Opts::default() }).await;
    assert_eq!(f.plan().err(), Some(NoPlan::NeedsAccept));
    // A local "Not now" after an accept stops it too.
    drop(f);
    let f = Fix::new(Opts::default()).await;
    f.w.store.node_in_set_local_decline(&f.friend.master(), off::now()).unwrap();
    assert_eq!(f.plan().err(), Some(NoPlan::NeedsAccept));
    drop(f);

    // Our own post: our own node only, and only when the hint names it.
    let f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    assert!(f.plan().expect("plan").target.own);
    let me = f.ctx.local_master.clone();
    let other = node_offer::sign_own(&f.w.me.d[0], &me, OwnBody::Node { endpoint: "https://own.test:1/".into(), key: "33".repeat(32), removed: false }, off::now() + 5);
    node_offer::ingest_own(&f.w.store, &me, &f.w.me.dev(0), &other, off::now() + 5);
    assert_eq!(f.plan().err(), Some(NoPlan::NoNode), "a node the hint does not name is never used");
    drop(f);

    // A node whose key changed is not asked.
    let f = Fix::new(Opts::default()).await;
    let t = f.plan().expect("plan").target;
    crate::node::hbp_client::tests::mark_key_changed_for_test(&t);
    assert_eq!(f.plan().err(), Some(NoPlan::Changed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_channel_card_never_gets_a_node_leg() {
    let f = Fix::new(Opts::default()).await;
    f.w.store.conn_for_test().execute("UPDATE files SET context_type = 'channel' WHERE file_id = ?1", [&f.fid]).unwrap();
    assert_eq!(f.plan().err(), Some(NoPlan::NotDm));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_partial_is_named_by_file_and_key() {
    let f = Fix::new(Opts::default()).await;
    let p = f.plan().expect("plan");
    let name = p.partial.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with(&format!(".blob_part_{}_", f.fid)) && name.ends_with(".mp4"), "{name}");
    let r = super::super::blob_ref::bound_blob(&f.w.store, &f.ctx.local_master, &f.fid).unwrap();
    assert!(!name.contains(&r.id) && !name.contains(r.key.as_str()), "no blob id or key on disk");
    let mut other = r.clone();
    other.key = Zeroed::hex_other(&r.key);
    assert_ne!(part_tag(&r), part_tag(&other), "another key is another partial");
}

struct Zeroed;
impl Zeroed {
    fn hex_other(k: &str) -> zeroize::Zeroizing<String> {
        let mut s = k.to_string();
        let last = if s.ends_with('0') { "1" } else { "0" };
        s.replace_range(s.len() - 1.., last);
        zeroize::Zeroizing::new(s)
    }
}

// ── fills ───────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_fill_completes_from_the_authors_node() {
    let mut f = Fix::new(Opts::default()).await;
    assert_eq!(f.fill().await, Outcome::Complete);
    let path = f.completed_event().expect("FileCompleted");
    assert_eq!(super::super::at_rest::read_all(Path::new(&path)).unwrap(), f.data);
    assert!(super::super::file_handler::file_bytes_on_disk(&f.w.store, &f.fid));
    assert!(!f.partial().exists(), "the partial became the file");
    let windows = requests_for_test().iter().filter(|r| r.contains("window")).count();
    assert_eq!(windows, 3, "6 chunks in windows of 2, none fetched twice: {:?}", requests_for_test());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_our_own_post_fills_from_our_own_node() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    assert_eq!(f.fill().await, Outcome::Complete);
    assert!(f.completed_event().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_wrong_index_never_strips() {
    for mode in [Evil::BigIndex, Evil::BadSig, Evil::KeySwap] {
        let mut f = Fix::new(Opts { mode, ..Opts::default() }).await;
        let o = f.fill().await;
        assert!(matches!(o, Outcome::Unreachable | Outcome::Changed), "a lying node is its own fault: {o:?}");
        assert!(f.bound() && !f.dead(), "the ref stays");
        assert!(!f.partial().exists(), "a node that cannot serve the index leaves no partial");
        assert!(author_down(&f.author).is_some(), "the node is marked down for its other files");
        let next = if mode == Evil::KeySwap { NoPlan::Changed } else { NoPlan::Down };
        assert_eq!(f.plan().err(), Some(next), "the next ask goes to peers without a request");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_tampered_chunk_falls_to_peers_and_keeps_the_ref() {
    let mut f = Fix::new(Opts { mode: Evil::Tamper(3), ..Opts::default() }).await;
    assert_eq!(f.fill().await, Outcome::Unreachable);
    assert!(f.bound() && !f.dead());
    let mut w = super::super::at_rest::Writer::open_existing(&f.partial(), f.data.len() as u64).expect("partial kept");
    assert_eq!(w.present_chunks().unwrap(), vec![true, true, true, false, false, false], "only verified chunks before the bad one");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_blob_that_is_another_file_is_stripped_at_completion() {
    let mut f = Fix::new(Opts { other_bytes: true, ..Opts::default() }).await;
    assert_eq!(f.fill().await, Outcome::Ref);
    assert!(f.dead() && !f.bound(), "stripped for good");
    assert!(!f.partial_any(), "the partial is gone");
    assert!(f.completed_event().is_none());
    assert!(!super::super::file_handler::file_bytes_on_disk(&f.w.store, &f.fid));
}

impl Fix {
    fn partial_any(&self) -> bool {
        partials_of(&self.fid).iter().any(|p| p.exists())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_gate_refusal_with_the_committed_hash_never_strips() {
    let mut f = Fix::new(Opts::default()).await;
    // Our own row changed after ingest: the bytes hash right, the card no longer matches.
    f.w.store.conn_for_test().execute("UPDATE files SET file_name = 'renamed.mp4' WHERE file_id = ?1", [&f.fid]).unwrap();
    assert_eq!(f.fill().await, Outcome::Local);
    assert!(!f.dead() && f.bound(), "our own slip strips nothing");
    assert!(f.completed_event().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_no_space_refuses_before_any_partial_exists() {
    let mut f = Fix::new(Opts::default()).await;
    super::super::disk_space::set_free_for_test(Some(MARGIN));
    assert_eq!(f.fill().await, Outcome::NoSpace);
    assert!(!f.partial().exists());
    super::super::disk_space::set_free_for_test(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_two_fills_reserve_each_others_missing_bytes() {
    let f = Fix::new(Opts::default()).await;
    let other = crate::vault::pipeline::files_dir().join(".blob_part_x_y.bin");
    drop(super::super::at_rest::Writer::create(&other, CHUNK_PLAIN as u32, 64 * MIB).unwrap());
    note_partial_for_test(&other);
    let grow = super::super::disk_space::may_grow(&other);
    let own = f.plan().unwrap().partial;
    super::super::disk_space::set_free_for_test(Some(MIB + MARGIN + grow));
    assert!(space_ok(&own, MIB), "room for both");
    super::super::disk_space::set_free_for_test(Some(MIB + MARGIN + grow - 1));
    assert!(!space_ok(&own, MIB), "the other partial's missing bytes count");
    super::super::disk_space::set_free_for_test(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_window_stops_when_space_runs_out() {
    let mut f = Fix::new(Opts::default()).await;
    f.on_range(|n| {
        if n == 1 {
            super::super::disk_space::set_free_for_test(Some(0));
        }
    });
    assert_eq!(f.fill().await, Outcome::NoSpace);
    super::super::disk_space::set_free_for_test(None);
    assert_eq!(f.blob_gets(), 1, "no window after the space ran out");
    assert!(f.partial().exists(), "the partial stays for later");
}

/// Fix round 2 (F1): a full disk while a chunk is written ends the fill as no space, in the
/// at-rest writer's words as in the OS's: the card keeps its no-space state and the author's
/// node is not backed off for our own disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7c_f1_a_full_disk_mid_fill_is_no_space_and_never_backs_off_the_node() {
    let mut f = Fix::new(Opts::default()).await;
    fail_fill_write_for_test(Some((1, std::io::ErrorKind::StorageFull)));
    let o = f.fill().await;
    fail_fill_write_for_test(None);
    assert_eq!(o, Outcome::NoSpace, "a full disk reads as no space");
    assert!(f.partial().exists(), "the partial stays for later");
    let target = f.plan().expect("plan").target;
    mark_down(&target, &f.author, Duration::from_millis(1));
    std::thread::sleep(Duration::from_millis(5));
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, true);
    t.fill_ended(&f, o).await;
    assert!(matches!(t.leg(&f), NodeLeg::Failed { no_space: true, .. }), "{:?}", t.leg(&f));
    assert!(author_down(&f.author).is_none(), "our own disk backed off the author's node");
}

/// F1: the OS's disk-full text from any other source still reads as no space.
#[test]
fn s7c_f1_every_disk_full_wording_reads_as_full() {
    let writer = super::super::at_rest::write_error("Failed to write chunk", std::io::Error::from(std::io::ErrorKind::StorageFull));
    assert!(disk_full(&writer), "{writer}");
    assert!(disk_full("Failed to write chunk: No space left on device (os error 28)"));
    assert!(disk_full("Failed to size file: There is not enough space on the disk. (os error 112)"));
    assert!(!disk_full("Failed to write chunk: Permission denied (os error 13)"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_withdrawn_offer_stops_at_the_next_window() {
    let mut f = Fix::new(Opts::default()).await;
    let (db, pass, friend) = (f.ctx.db_path.clone(), f.ctx.db_passphrase.clone(), f.friend.master());
    f.on_range(move |n| {
        if n == 1 {
            let s = crate::storage::MessageStore::open(&db, &pass).unwrap();
            s.node_in_set_local_decline(&friend, off::now()).unwrap();
        }
    });
    assert_eq!(f.fill().await, Outcome::Stopped);
    assert_eq!(f.blob_gets(), 1, "the friend's node sees no window after the accept ended");
    assert!(f.partial().exists(), "a paused fill keeps its partial for a resume");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_blocked_author_after_the_last_window_never_completes() {
    let mut f = Fix::new(Opts::default()).await;
    let author = f.author.clone();
    f.on_range(move |n| {
        if n == 3 {
            crate::node::blocklist::block(&author);
        }
    });
    assert_eq!(f.fill().await, Outcome::Stopped);
    assert!(f.completed_event().is_none());
    assert!(!super::super::file_handler::file_bytes_on_disk(&f.w.store, &f.fid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_hide_during_completion_leaves_no_bytes() {
    let mut f = Fix::new(Opts::default()).await;
    let mid = MID.to_string();
    set_after_mark_hook(Some(Box::new(move |s| {
        s.set_dm_message_hidden(&mid, 5).unwrap();
    })));
    assert_eq!(f.fill().await, Outcome::Stopped);
    assert!(f.completed_event().is_none());
    let row = f.w.store.get_file_metadata(&f.fid).unwrap().unwrap();
    assert!(row.disk_path.is_none() && row.completed_at.is_none(), "the hidden post keeps no bytes");
    let final_path = super::super::file_transfer::final_file_path(&f.fid, "mp4");
    assert!(!final_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_restart_resumes_the_partial_and_fetches_nothing_twice() {
    let mut f = Fix::new(Opts::default()).await;
    let (dev, fid) = (f.ctx.device.clone(), f.fid.clone());
    f.on_range(move |n| {
        if n == 1 {
            cancel(&dev, &fid);
        }
    });
    assert_eq!(f.fill().await, Outcome::Cancelled);
    assert!(f.partial().exists(), "a cancel keeps the partial");
    *f.on_range.lock().unwrap() = None;
    let before = requests_for_test().len();
    assert_eq!(f.fill().await, Outcome::Complete);
    let after: Vec<String> = requests_for_test()[before..].iter().filter(|r| r.contains("window")).cloned().collect();
    assert!(after.first().is_some_and(|r| r.ends_with("window 2-3")), "the resume starts at the first missing chunk: {after:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_partial_without_its_key_is_replaced() {
    let mut f = Fix::new(Opts::default()).await;
    let p = f.partial();
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, b"not an at-rest file").unwrap();
    assert_eq!(f.fill().await, Outcome::Complete);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_present_chunks_survive_a_torn_write() {
    let f = Fix::new(Opts::default()).await;
    let p = f.partial();
    let size = f.data.len() as u64;
    let mut w = super::super::at_rest::Writer::create(&p, CHUNK_PLAIN as u32, size).unwrap();
    for i in [0u32, 1, 2] {
        let a = (i as u64 * MIB) as usize;
        w.write_chunk(i, &f.data[a..a + MIB as usize]).unwrap();
    }
    drop(w);
    let mut raw = std::fs::read(&p).unwrap();
    let slot = |i: u64| (super::super::at_rest::HEADER_LEN + i * (MIB + 16)) as usize;
    raw[slot(1) + 5] ^= 1; // a flipped byte
    for b in &mut raw[slot(2) + MIB as usize..slot(2) + MIB as usize + 16] {
        *b = 0; // a tag never written
    }
    std::fs::write(&p, &raw).unwrap();
    let mut w = super::super::at_rest::Writer::open_existing(&p, size).unwrap();
    assert_eq!(w.present_chunks().unwrap(), vec![true, false, false, false, false, false]);
    w.write_chunk(1, &f.data[MIB as usize..2 * MIB as usize]).expect("a torn chunk is written again with its bytes");
    assert!(w.present_chunks().unwrap()[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_file_finished_elsewhere_discards_the_partial() {
    let mut f = Fix::new(Opts::default()).await;
    let fid = f.fid.clone();
    let (db, pass, data) = (f.ctx.db_path.clone(), f.ctx.db_passphrase.clone(), f.data.clone());
    f.on_range(move |n| {
        if n == 1 {
            let done = super::super::file_transfer::final_file_path(&fid, "mp4");
            super::super::at_rest::write_all(&done, &data).unwrap();
            let s = crate::storage::MessageStore::open(&db, &pass).unwrap();
            s.mark_file_complete(&fid, &done.to_string_lossy()).unwrap();
        }
    });
    assert_eq!(f.fill().await, Outcome::DoneElsewhere);
    assert!(!f.partial().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_the_boot_sweep_keeps_only_live_partials() {
    let f = Fix::new(Opts::default()).await;
    let dir = crate::vault::pipeline::files_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let live = f.partial();
    let other_tag = partial_path(&f.fid, "0000000000000000", "mp4");
    let no_row = partial_path(&"e".repeat(64), "1111111111111111", "mp4");
    for p in [&live, &other_tag, &no_row] {
        super::super::at_rest::write_all(p, b"x").unwrap();
    }
    let keep = std::fs::read_dir(&dir).unwrap().count();
    assert_eq!(sweep_partials(&f.w.store, &f.ctx.local_master), 2);
    assert!(live.exists() && !other_tag.exists() && !no_row.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), keep - 2);
    // Unbound (the post hidden) or older than the keep window: gone.
    f.w.store.set_dm_message_hidden(MID, 5).unwrap();
    super::super::at_rest::write_all(&live, b"x").unwrap();
    assert_eq!(sweep_partials(&f.w.store, &f.ctx.local_master), 1);
    assert!(!live.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_remote_delete_by_sync_unlinks_the_partial() {
    let f = Fix::new(Opts::default()).await;
    let p = f.partial();
    super::super::at_rest::write_all(&p, b"partial").unwrap();
    let s = super::super::blob_stream::open(&f.ctx.device, &f.fid, "mp4", 10, &p).unwrap();
    // The sync ingest's hide path (storage) reaches the partial and the stream at once.
    f.w.store.set_dm_message_hidden(MID, 5).unwrap();
    for _ in 0..50 {
        if !p.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!p.exists(), "the partial of a deleted post goes at once");
    assert_eq!(s.state(), super::super::blob_stream::State::Revoked);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_the_fill_reports_an_outcome_even_when_it_panics() {
    let (tx, mut rx) = mpsc::channel(4);
    let g = EndGuard { cmd_tx: tx, device: "d".into(), fid: "f".into(), generation: 9, outcome: None };
    let h = tokio::spawn(async move {
        let _g = g;
        panic!("a fill bug");
    });
    assert!(h.await.is_err());
    match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
        Ok(Some(NodeCommand::NodeFillEnded { file_id, outcome, .. })) => {
            assert_eq!(file_id, "f");
            assert_eq!(outcome, Outcome::Local);
        }
        _ => panic!("no outcome after a panic"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_fills_are_two_per_device_and_the_rest_queue() {
    let f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let dev = f.ctx.device.clone();
    let _a = occupy_slot_for_test(&dev, "a");
    let _b = occupy_slot_for_test(&dev, "b");
    assert!(!has_slot(&dev, false) && !start(&f.ctx, &f.fid, false), "a third background fill waits");
    assert!(has_slot(&dev, true), "a played file takes the extra slot");
    let _c = occupy_slot_for_test(&dev, "c");
    assert!(!has_slot(&dev, true));
    assert!(has_slot("another-device", false), "devices do not share a slot book");
}

// ── the ask table (file_asks) ───────────────────────────────────────────────

struct Table {
    ws_tx: mpsc::UnboundedSender<crate::node::ws_client::WsCommand>,
    _ws_rx: mpsc::UnboundedReceiver<crate::node::ws_client::WsCommand>,
    peers: HashMap<String, HashSet<String>>,
    servers: HashMap<String, crate::crdt::server_state::ServerState>,
    pending: HashMap<String, PendingFileAsk>,
    receipts: file_asks::FileReceipts,
    declined: crate::node::file_handler::DeclinedFiles,
}

const FRIEND_DEV: &str = "12D3KooWFriendDevice";

impl Table {
    fn new(f: &Fix) -> Table {
        crate::node::resolver::update(FRIEND_DEV, &f.friend.master());
        let (ws_tx, ws_rx) = mpsc::unbounded_channel();
        let mut peers = HashMap::new();
        peers.insert("dm-room".to_string(), HashSet::from([FRIEND_DEV.to_string()]));
        Table { ws_tx, _ws_rx: ws_rx, peers, servers: HashMap::new(), pending: HashMap::new(), receipts: HashMap::new(), declined: Default::default() }
    }

    fn ask(&mut self, f: &Fix, leg: NodeLeg, node_only: bool) {
        let now = Instant::now();
        self.pending.insert(
            f.fid.clone(),
            PendingFileAsk {
                context: FileAskContext::Dm { peer: f.friend.master() },
                sender: f.author.clone(),
                asked: HashSet::new(),
                in_flight: None,
                negatives: Vec::new(),
                first_asked_at: now,
                last_asked_at: Since::At(now),
                node: NodeAsk { leg, node_only, explicit: true, own: false, waits_slot: false, fill: Some(f.ctx.clone()), tries: 0, fill_gen: 0, young_until: 0, large: false, unset: None, probed: None },
                tapped: false,
            },
        );
    }

    fn leg(&self, f: &Fix) -> NodeLeg {
        self.pending[&f.fid].node.leg.clone()
    }

    fn peer_asked(&self, f: &Fix) -> bool {
        self.pending.get(&f.fid).is_some_and(|a| a.in_flight.is_some())
    }

    async fn upsert(&mut self, f: &Fix, explicit: bool) {
        let pull = file_asks::NodePull { leg: true, node_only: false, explicit, own: false, fill: f.ctx.clone(), young_until: 0, large: false, unset: None };
        file_asks::upsert_and_advance(
            &self.ws_tx, &self.peers, &self.servers, &f.ctx.event_tx, &mut self.pending, &mut self.receipts, &mut self.declined,
            &f.fid, FileAskContext::Dm { peer: f.friend.master() }, f.author.clone(), None, &f.ctx.local_master, &f.ctx.device, Some(pull), explicit,
        )
        .await;
    }

    async fn retries(&mut self, f: &Fix) {
        file_asks::retry_asks_for_peer(
            &self.ws_tx, &self.peers, &self.servers, &f.ctx.event_tx, &mut self.pending, &mut self.receipts, &mut self.declined,
            "dm-room", FRIEND_DEV, &f.ctx.local_master, &f.ctx.device,
        )
        .await;
        file_asks::retry_asks_in_room(
            &self.ws_tx, &self.peers, &self.servers, &f.ctx.event_tx, &mut self.pending, &mut self.receipts, &mut self.declined,
            "dm-room", &f.ctx.local_master, &f.ctx.device,
        )
        .await;
        file_asks::retry_stale_asks(
            &self.ws_tx, &self.peers, &self.servers, &f.ctx.event_tx, &mut self.pending, &mut self.receipts, &mut self.declined,
            &f.ctx.local_master, &f.ctx.device, &f.ctx.db_path, &f.ctx.db_passphrase,
        )
        .await;
    }

    /// The end of the fill this ask's leg runs (the leg is Running, as `node_step` leaves it).
    async fn fill_ended(&mut self, f: &Fix, o: Outcome) {
        let n = &mut self.pending.get_mut(&f.fid).expect("ask").node;
        n.tries = match n.leg {
            NodeLeg::Failed { tries, .. } => tries,
            _ => 0,
        };
        n.leg = NodeLeg::Running;
        n.fill_gen = 77;
        self.ended_gen(f, o, 77).await;
    }

    /// The end of an EARLIER fill (generation 0 is never a started one).
    async fn ended(&mut self, f: &Fix, o: Outcome) {
        self.ended_gen(f, o, 0).await;
    }

    async fn ended_gen(&mut self, f: &Fix, o: Outcome, generation: u64) {
        file_asks::node_fill_ended(
            &self.ws_tx, &self.peers, &self.servers, &f.ctx.event_tx, &mut self.pending, &mut self.receipts, &mut self.declined,
            &f.fid, o, generation, &f.ctx.local_master, &f.ctx.device,
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_running_node_leg_holds_every_peer_retry() {
    let f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.ask(&f, NodeLeg::Running, false);
    t.retries(&f).await;
    t.upsert(&f, true).await;
    assert!(!t.peer_asked(&f), "one holder at a time: no peer while the node leg runs");
    assert_eq!(t.leg(&f), NodeLeg::Running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_node_only_asks_never_pick_a_peer() {
    let f = Fix::new(Opts::default()).await;
    let soon = Instant::now() + Duration::from_secs(60);
    for leg in [
        NodeLeg::Off, NodeLeg::NoPlan(None), NodeLeg::Queued, NodeLeg::Gone, NodeLeg::Dead, NodeLeg::Changed { generation: 0 },
        NodeLeg::Failed { tries: 1, due: soon, no_space: false }, NodeLeg::Failed { tries: 3, due: soon, no_space: false },
    ] {
        let mut t = Table::new(&f);
        t.ask(&f, leg.clone(), true);
        t.retries(&f).await;
        assert!(!t.peer_asked(&f), "{leg:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_dead_end_states_name_the_node() {
    let f = Fix::new(Opts::default()).await;
    let soon = Instant::now() + Duration::from_secs(60);
    let mut t = Table::new(&f);
    let cases: Vec<(NodeLeg, bool, bool, bool, &str)> = vec![
        // (leg, node_only, own, peers said gone, state)
        (NodeLeg::Gone, true, false, false, "node_gone"),
        (NodeLeg::Gone, true, true, false, "own_node_gone"),
        (NodeLeg::Gone, false, false, true, "node_gone"),
        (NodeLeg::Gone, false, false, false, "waiting"),
        (NodeLeg::Failed { tries: 1, due: soon, no_space: false }, false, false, false, "node_waiting"),
        (NodeLeg::Failed { tries: 1, due: soon, no_space: false }, true, true, false, "own_node_waiting"),
        (NodeLeg::Failed { tries: 3, due: soon, no_space: false }, true, false, false, "node_unreachable"),
        (NodeLeg::Failed { tries: 3, due: soon, no_space: false }, true, true, false, "own_node_unreachable"),
        (NodeLeg::Failed { tries: 1, due: soon, no_space: true }, true, false, false, "no_space"),
        (NodeLeg::Changed { generation: 0 }, true, true, false, "own_node_changed"),
        (NodeLeg::Changed { generation: 0 }, true, false, false, "node_changed"),
        (NodeLeg::Dead, true, false, false, "broken"),
        (NodeLeg::NoPlan(Some("node_offer")), true, false, false, "node_offer"),
        (NodeLeg::Off, false, false, true, "gone"),
    ];
    for (leg, node_only, own, gone, want) in cases {
        t.ask(&f, leg.clone(), node_only);
        let a = t.pending.get_mut(&f.fid).unwrap();
        a.node.own = own;
        if gone {
            a.negatives.push((FRIEND_DEV.to_string(), "gone".into()));
        }
        assert_eq!(a.dead_end_for_test().0, want, "{leg:?} node_only={node_only} own={own} gone={gone}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_queued_leg_never_holds_an_online_peer() {
    let f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let _a = occupy_slot_for_test(&f.ctx.device, "a");
    let _b = occupy_slot_for_test(&f.ctx.device, "b");
    let mut t = Table::new(&f);
    t.upsert(&f, true).await;
    assert!(t.peer_asked(&f), "no free slot: the online friend is asked now");
    assert_eq!(t.leg(&f), NodeLeg::Ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_due_leg_waits_for_the_peer_in_flight() {
    let f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.ask(&f, NodeLeg::Failed { tries: 1, due: Instant::now(), no_space: false }, false);
    t.pending.get_mut(&f.fid).unwrap().in_flight = Some((FRIEND_DEV.to_string(), Instant::now()));
    t.retries(&f).await;
    assert!(!is_running(&f.ctx.device, &f.fid), "no fill while a peer request is in flight");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_sweep_does_not_reset_a_backed_off_leg() {
    let f = Fix::new(Opts::default()).await;
    let later = Instant::now() + Duration::from_secs(600);
    for leg in [NodeLeg::Failed { tries: 2, due: later, no_space: false }, NodeLeg::Gone, NodeLeg::NoPlan(None)] {
        let mut t = Table::new(&f);
        t.peers.clear();
        t.ask(&f, leg.clone(), false);
        t.upsert(&f, false).await;
        assert_eq!(t.leg(&f), leg, "a sweep leaves it");
    }
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Dead, false);
    t.upsert(&f, true).await;
    assert_eq!(t.leg(&f), NodeLeg::Dead, "a stripped ref never restarts");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_the_last_failed_try_offers_retry() {
    let mut f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, true);
    // The test backoff is 200 ms, and a machine that stalls longer would start the next try
    // here. A node down for an hour holds it off (`own`, so the failures below, which set the
    // friend's node's backoff, leave it alone).
    let down = NodeTarget { own: true, ..f.plan().expect("plan").target };
    mark_down(&down, &f.author, Duration::from_secs(3600));
    for want in 1..=MAX_TRIES {
        t.fill_ended(&f, Outcome::Unreachable).await;
        assert!(matches!(t.leg(&f), NodeLeg::Failed { tries, .. } if tries == want));
    }
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "node_unreachable");
    note_node_changed(&f.author); // the node is up again
    // Nothing retries it by itself; a tap does.
    if let NodeLeg::Failed { due, .. } = &mut t.pending.get_mut(&f.fid).unwrap().node.leg {
        *due = Instant::now();
    }
    t.retries(&f).await;
    assert!(!is_running(&f.ctx.device, &f.fid));
    t.pending.get_mut(&f.fid).unwrap().node.node_only = false;
    t.upsert(&f, true).await;
    assert!(is_running(&f.ctx.device, &f.fid), "Try again starts it");
    cancel(&f.ctx.device, &f.fid);
    let _ = f.ended().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_failed_legs_back_off_and_stop_after_three_tries() {
    let f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, true);
    let mut dues = Vec::new();
    for _ in 0..MAX_TRIES {
        let before = Instant::now();
        t.fill_ended(&f, Outcome::Unreachable).await;
        if let NodeLeg::Failed { due, .. } = t.leg(&f) {
            dues.push(due.duration_since(before));
        }
    }
    assert_eq!(dues.len(), 3);
    assert!(dues[0] < dues[1] && dues[1] < dues[2], "1, 5, 30 minutes: {dues:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_new_offer_rearms_a_changed_leg() {
    let f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, true);
    t.fill_ended(&f, Outcome::Changed).await;
    assert!(matches!(t.leg(&f), NodeLeg::Changed { .. }));
    t.retries(&f).await;
    assert!(matches!(t.leg(&f), NodeLeg::Changed { .. }), "nothing re-arms it by itself");
    note_node_changed(&f.author);
    t.pending.get_mut(&f.fid).unwrap().node.node_only = true;
    file_asks::retry_asks_in_room(
        &t.ws_tx, &t.peers, &t.servers, &f.ctx.event_tx, &mut t.pending, &mut t.receipts, &mut t.declined,
        "dm-room", &f.ctx.local_master, &f.ctx.device,
    )
    .await;
    // retry_asks_in_room skips an ask with no candidate; the ask's own advance re-arms it.
    t.upsert(&f, false).await;
    assert!(!matches!(t.leg(&f), NodeLeg::Changed { .. }), "a new offer re-arms the leg");
    cancel(&f.ctx.device, &f.fid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_stop_waiting_cancels_the_fill_and_keeps_the_partial() {
    let mut f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    let pending = Arc::new(Mutex::new(false));
    let flag = pending.clone();
    f.on_range(move |n| {
        if n == 1 {
            *flag.lock().unwrap() = true;
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    t.upsert(&f, true).await;
    assert_eq!(t.leg(&f), NodeLeg::Running);
    for _ in 0..100 {
        if *pending.lock().unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    file_asks::cancel(&mut t.pending, &mut t.receipts, &f.fid);
    assert_eq!(f.ended().await, Outcome::Cancelled);
    assert!(f.partial().exists(), "Stop waiting keeps the partial for a resume");
}

// ── Play ────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_play_fetches_the_head_and_the_tail_first() {
    let mut f = Fix::new(Opts::default()).await;
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = want_stream(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    assert!(start(&f.ctx, &f.fid, true));
    assert_eq!(s.wait_ready(READY_WAIT).await, super::super::blob_stream::Wait::Ready);
    assert_eq!(f.ended().await, Outcome::Complete);
    let windows: Vec<String> = requests_for_test().into_iter().filter(|r| r.contains("window")).collect();
    assert!(windows[0].ends_with("window 0-1"), "the head first: {windows:?}");
    assert!(windows[1].ends_with("window 5-5"), "the tail second: {windows:?}");
    assert_eq!(s.state(), super::super::blob_stream::State::Complete, "the stream reads the final file now");
    assert!(play_shape(&f.w.store, &f.ctx.local_master, &f.fid).err() == Some(NoPlan::DoneAlready));
}

// ── source guards ───────────────────────────────────────────────────────────

fn src(rel: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(rel);
    std::fs::read_to_string(p).expect("source").replace("\r\n", "\n")
}

#[test]
fn s6_only_bound_blob_feeds_a_fill() {
    let fill = src("node/blob_fill.rs");
    let prod = fill.split("#[cfg(test)]\n#[path").next().unwrap();
    let (column, candidate) = (concat!("blob", "_json"), concat!("blob", "_candidate"));
    assert!(!prod.contains(column) && !prod.contains(candidate), "a fill reads refs only through bound_blob");
    for f in ["fn plan(", "fn still_ours(", "fn play_shape(", "fn sweep_partials("] {
        let body = prod.split(f).nth(1).expect(f).split("\n}\n").next().unwrap();
        assert!(body.contains("bound_blob("), "{f} judges the ref through bound_blob");
    }
}

#[test]
fn s6_the_push_fetch_never_fills_from_a_node() {
    for f in ["node/fetch.rs", "node/fetch_keep.rs", "api/push.rs"] {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(f);
        if let Ok(text) = std::fs::read_to_string(p) {
            assert!(!text.contains("blob_fill") && !text.contains("node_stream_url"), "{f} starts no node fill");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_dead_node_is_probed_once_for_all_its_files() {
    let f = Fix::new(Opts::default()).await;
    let target = f.plan().expect("plan").target;
    mark_down(&target, &f.author, Duration::from_secs(60));
    let mut t = Table::new(&f);
    t.upsert(&f, true).await;
    assert!(!is_running(&f.ctx.device, &f.fid), "a node known down gets no request");
    assert!(matches!(t.leg(&f), NodeLeg::Failed { .. }));
    assert!(t.peer_asked(&f), "the online friend is asked at once instead");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_wipe_stops_every_fill_and_serves_nothing() {
    let f = Fix::new(Opts::default()).await;
    let p = f.partial();
    let s = super::super::blob_stream::open(&f.ctx.device, &f.fid, "mp4", 10, &p).expect("stream");
    stop_for_wipe();
    assert!(!start(&f.ctx, &f.fid, true), "no fill starts after a wipe");
    assert!(lease(&f.ctx).is_none(), "no fill leases the store after a wipe");
    assert_eq!(s.state(), super::super::blob_stream::State::Revoked);
    reset_for_test();
}

#[test]
fn s6_the_wipe_stops_the_fills() {
    let wipe = src("api/wipe.rs");
    let stop = wipe.find("overlay_server::stop_for_wipe();").expect("the overlay stop");
    let next = &wipe[stop..stop + 300];
    assert!(next.contains("blob_fill::stop_for_wipe();"), "the destroy path stops every storage-node fill");
}

/// A seek outside the window in flight cuts it (a player waits on that chunk, so it comes
/// next); a seek inside it lets the window finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_seek_outside_the_window_cancels_it_and_one_inside_does_not() {
    for (seek, want) in [(4u32, ["0-1", "4-5", "0-1", "2-3"].as_slice()), (1, ["0-1", "2-3", "4-5"].as_slice())] {
        let mut f = Fix::new(Opts::default()).await;
        let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
        let s = super::super::blob_stream::open(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
        f.on_range(move |n| {
            if n == 1 {
                s.want(seek);
                // The want reaches the fill before this window's answer does.
                tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(300)));
            }
        });
        assert!(start(&f.ctx, &f.fid, true));
        assert_eq!(f.ended().await, Outcome::Complete);
        let windows: Vec<String> = requests_for_test()
            .into_iter()
            .filter_map(|r| r.split_once(" window ").map(|(_, w)| w.to_string()))
            .collect();
        assert_eq!(windows, want, "a seek to chunk {seek} during window 0-1");
    }
}

/// What re-arms a Changed leg is wired: a NEW offer from the author moves its generation (a
/// copy of the held one does not), and so does a change of our own node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s6_a_new_offer_or_our_own_node_change_moves_the_generation() {
    let f = Fix::new(Opts::default()).await;
    let (me, friend) = (f.ctx.local_master.clone(), f.friend.master());
    let g0 = node_gen(&friend);
    let t = off::now() + 5;
    let addr = NodeAddr { key: f.addr.key.clone(), endpoint: "https://friend.test:1/".into() };
    let offer = node_offer::sign_offer(&f.friend.d[0], &friend, &me, t, Some(addr));
    let got = node_offer::ingest_offer(&f.w.store, &me, &f.friend.dev(0), &offer, t);
    assert!(matches!(got, node_offer::Ingested::Stored { .. }), "{got:?}");
    assert_eq!(node_gen(&friend), g0 + 1, "a new offer re-arms the author's Changed legs");
    node_offer::ingest_offer(&f.w.store, &me, &f.friend.dev(0), &offer, t);
    assert_eq!(node_gen(&friend), g0 + 1, "the held offer again moves nothing");
    let g1 = node_gen(&me);
    let own = node_offer::sign_own(&f.w.me.d[0], &me, OwnBody::Node { endpoint: "https://own.test:2/".into(), key: f.addr.key.clone(), removed: false }, t + 1);
    let got = node_offer::ingest_own(&f.w.store, &me, &f.w.me.dev(0), &own, t + 1);
    assert!(matches!(got, node_offer::Ingested::Stored { .. }), "{got:?}");
    assert_eq!(node_gen(&me), g1 + 1, "our own node's change re-arms our Changed legs");
}


// ── REV (hostile code review of S6) ─────────────────────────────────────────

/// REV-1: the end of a fill that was cancelled reaches the ask table after a NEW tap made a new
/// ask for the same file (the old fill still held the slot, so the new leg queued). The old
/// fill's outcome must not decide the new ask's leg.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_a_late_end_of_a_cancelled_fill_keeps_the_new_tap() {
    let mut f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    // The cancelled fill still runs: it reads its flag only at its next window.
    let _old = occupy_slot_for_test(&f.ctx.device, &f.fid);
    t.ask(&f, NodeLeg::Ready, true);
    t.upsert(&f, true).await;
    assert_eq!(t.leg(&f), NodeLeg::Queued, "premise: the new tap waits for the old fill's slot");
    // The old fill ends now (its EndGuard freed the slot, then sent its outcome).
    with(|b| b.running.remove(&(f.ctx.device.clone(), f.fid.clone())));
    t.ended(&f, Outcome::Cancelled).await;
    let leg = t.leg(&f);
    cancel(&f.ctx.device, &f.fid);
    if is_running(&f.ctx.device, &f.fid) {
        let _ = f.ended().await;
    }
    assert!(
        matches!(leg, NodeLeg::Running | NodeLeg::Queued | NodeLeg::Ready),
        "the new tap's leg was overwritten by the old fill's end: {leg:?} (a node-only card then sits silent)"
    );
}

/// REV-2: a chunk the fill verified and wrote is playable at once, not only after the rest of
/// its request window lands (production windows are 16 MiB; the loopback waits 19 s a chunk).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_a_verified_chunk_is_playable_before_its_window_ends() {
    let mut f = Fix::new(Opts { slow: true, ..Opts::default() }).await;
    *f.xform.lock().unwrap() = Some(Box::new(|n, out| match (n, out) {
        (1, hbp::Raw::Answer(bytes)) => {
            // All of chunk 0, half of chunk 1, then nothing for a minute.
            let keep = bytes.len() - (super::super::blob::CHUNK_CIPHER as usize / 2);
            hbp::Raw::Stall(bytes[..keep].to_vec())
        }
        (_, o) => o,
    }));
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = super::super::blob_stream::open(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    assert!(start(&f.ctx, &f.fid, true));
    let got = s.wait_present(0, Duration::from_secs(4)).await;
    cancel(&f.ctx.device, &f.fid);
    let _ = f.ended().await;
    assert_eq!(got, super::super::blob_stream::Wait::Ready, "chunk 0 was verified and written 4 s ago but the loopback may not serve it");
}

/// REV-5: the bytes landed another way mid-fill: the stream a player reads moves to the final
/// file, never left Live on a partial that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_done_elsewhere_moves_the_stream_to_the_final_file() {
    let mut f = Fix::new(Opts::default()).await;
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = want_stream(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    let fid = f.fid.clone();
    let done = super::super::file_transfer::final_file_path(&fid, "mp4");
    let (db, pass, data, d2) = (f.ctx.db_path.clone(), f.ctx.db_passphrase.clone(), f.data.clone(), done.clone());
    f.on_range(move |n| {
        if n == 1 {
            super::super::at_rest::write_all(&d2, &data).unwrap();
            let s = crate::storage::MessageStore::open(&db, &pass).unwrap();
            s.mark_file_complete(&fid, &d2.to_string_lossy()).unwrap();
        }
    });
    assert_eq!(f.fill().await, Outcome::DoneElsewhere);
    assert_eq!(s.state(), super::super::blob_stream::State::Complete, "the stream outlived the partial");
    assert_eq!(s.path(), done, "the stream reads the final file");
}

/// REV-5: Play on a file whose bytes landed before its fill planned: the stream reads them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_a_stream_of_a_file_already_here_reads_the_final_file() {
    let mut f = Fix::new(Opts::default()).await;
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = want_stream(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    let done = super::super::file_transfer::final_file_path(&f.fid, "mp4");
    super::super::at_rest::write_all(&done, &f.data).unwrap();
    f.w.store.mark_file_complete(&f.fid, &done.to_string_lossy()).unwrap();
    assert_eq!(f.fill().await, Outcome::NoPlan(NoPlan::DoneAlready));
    assert_eq!(s.state(), super::super::blob_stream::State::Complete);
    assert_eq!(s.path(), done);
}

/// REV-5: any landing (a peer's, a push's) moves a live stream to the final file in files/;
/// a path outside files/ is never aliased, the stream ends.
#[test]
fn rev_a_landed_file_ends_its_live_stream() {
    let _g = off::guard();
    let dir = crate::test_tmp::tempdir().expect("tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
    super::super::blob_stream::revoke_all();
    let files = crate::vault::pipeline::files_dir();
    let part = files.join(".blob_part_aa_bb.mp4");
    let a = super::super::blob_stream::open("dev", "fa", "mp4", 10, &part).expect("a");
    super::super::blob_stream::file_landed("fa", &files.join("fa.mp4"));
    assert_eq!(a.state(), super::super::blob_stream::State::Complete);
    assert_eq!(a.path(), files.join("fa.mp4"));
    let b = super::super::blob_stream::open("dev", "fb", "mp4", 10, &part).expect("b");
    super::super::blob_stream::file_landed("fb", &dir.path().join("elsewhere").join("fb.mp4"));
    assert_eq!(b.state(), super::super::blob_stream::State::Revoked, "no alias outside files/");
}

/// REV-6: a post pruned (or cleared) mid-fill: its ref binds no more, so the partial goes at
/// the next window, not at the next boot or daily sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_a_pruned_post_unlinks_its_partial_at_the_next_window() {
    let mut f = Fix::new(Opts::default()).await;
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = want_stream(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    let (db, pass, peer) = (f.ctx.db_path.clone(), f.ctx.db_passphrase.clone(), f.friend.master());
    f.on_range(move |n| {
        if n == 1 {
            let s = crate::storage::MessageStore::open(&db, &pass).unwrap();
            s.prune_dm_messages_before(&peer, 1_000_000).unwrap();
        }
    });
    let part = f.partial();
    assert_eq!(f.fill().await, Outcome::Stopped);
    assert!(!part.exists(), "the partial of a pruned post went with its ref");
    assert_eq!(s.state(), super::super::blob_stream::State::Revoked, "and nothing serves it");
}

/// REV-9: a full book of hidden fids forgets the oldest marker only.
#[test]
fn rev_a_full_forgotten_book_drops_only_the_oldest_marker() {
    let _g = off::guard();
    reset_for_test();
    for i in 0..=FORGOTTEN_CAP {
        note_forgotten(&format!("f{i}"));
    }
    assert!(!forgotten("f0"), "the oldest marker made room");
    assert!(forgotten("f1") && forgotten(&format!("f{FORGOTTEN_CAP}")), "every later one stays");
    reset_for_test();
}

/// O1: "Clear downloads" ends every pending ask, its node fill and its receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_clear_downloads_ends_every_pending_ask() {
    let mut f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.upsert(&f, true).await;
    assert_eq!(t.leg(&f), NodeLeg::Running);
    t.receipts.insert("other".into(), file_asks::FileReceipt::now(false));
    file_asks::forget(&mut t.pending, &mut t.receipts, None);
    assert!(t.pending.is_empty() && t.receipts.is_empty(), "nothing cleared is asked again");
    assert_eq!(f.ended().await, Outcome::Cancelled, "the node fill stops too");
}

/// O1: both Clear downloads paths end the asks of what they clear, through the swarm.
#[test]
fn rev_clear_downloads_end_the_pending_asks_first() {
    let storage = src("api/storage.rs");
    for f in ["pub fn clear_file_bytes_for_context(", "pub fn clear_all_file_bytes("] {
        let body = storage.split(f).nth(1).expect(f).split("\n}\n").next().unwrap();
        assert!(body.contains("forget_file_asks("), "{f} ends the pending asks");
    }
    let helper = storage.split("fn forget_file_asks(").nth(1).expect("helper").split("\n}\n").next().unwrap();
    assert!(helper.contains("NodeCommand::ForgetFileAsks"), "the helper reaches the ask table");
    let swarm = src("node/swarm.rs");
    let arm = swarm.split("NodeCommand::ForgetFileAsks {").nth(1).expect("the swarm arm");
    assert!(arm[..arm.find("}\n").unwrap()].contains("file_asks::forget("), "the arm ends the asks");
}

/// REV-1b, the gap: the old fill frees its slot, a new tap starts a NEW fill of the same file
/// (Running), and only then the old fill's end arrives. It must not decide the new leg.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_the_end_of_an_old_fill_never_decides_a_new_running_one() {
    let mut f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.upsert(&f, true).await;
    assert_eq!(t.leg(&f), NodeLeg::Running, "premise: the first tap's fill runs");
    let old = t.pending[&f.fid].node.fill_gen;
    // Stop waiting, then the old fill's guard frees its slot before its end is processed.
    file_asks::cancel(&mut t.pending, &mut t.receipts, &f.fid);
    with(|b| b.running.remove(&(f.ctx.device.clone(), f.fid.clone())));
    t.upsert(&f, true).await;
    assert_eq!(t.leg(&f), NodeLeg::Running, "premise: the new tap started its own fill");
    let new = t.pending[&f.fid].node.fill_gen;
    assert_ne!(old, new);
    t.ended_gen(&f, Outcome::Cancelled, old).await;
    let leg = t.leg(&f);
    t.ended_gen(&f, Outcome::Unreachable, new).await;
    let own_end = t.leg(&f);
    cancel(&f.ctx.device, &f.fid);
    for _ in 0..2 {
        let _ = f.ended().await;
    }
    assert_eq!(leg, NodeLeg::Running, "the old fill's end decided the new fill's leg");
    assert!(matches!(own_end, NodeLeg::Failed { tries: 1, .. }), "the new fill's own end still counts: {own_end:?}");
}

/// REV-1b: an old fill's guard frees only its OWN slot, never a newer fill's of the same file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // the guard serializes these tests for their whole life
async fn rev_an_old_fills_guard_leaves_the_new_fills_slot() {
    let _g = off::guard();
    reset_for_test();
    let (tx, mut rx) = mpsc::channel(4);
    let newer = Arc::new(AtomicBool::new(false));
    with(|b| b.running.insert(("d".into(), "f".into()), (5, newer.clone())));
    drop(EndGuard { cmd_tx: tx, device: "d".into(), fid: "f".into(), generation: 4, outcome: Some(Outcome::Cancelled) });
    match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
        Ok(Some(NodeCommand::NodeFillEnded { generation, .. })) => assert_eq!(generation, 4, "the end names its own fill"),
        _ => panic!("no end"),
    }
    assert!(is_running("d", "f"), "the newer fill's slot survived the old guard");
    reset_for_test();
}

/// A-S6-4: the wipe only signals. With a fill in flight and stalled mid-chunk (chunk 0 written,
/// chunk 1 half read, the node silent), `stop_for_wipe` returns at once, never waiting on the
/// fill, its node read, a lease or a lock the fill holds; the fill then ends on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wipe_returns_at_once_while_a_fill_is_mid_chunk() {
    let mut f = Fix::new(Opts { slow: true, ..Opts::default() }).await;
    *f.xform.lock().unwrap() = Some(Box::new(|n, out| match (n, out) {
        (1, hbp::Raw::Answer(bytes)) => {
            let keep = bytes.len() - (super::super::blob::CHUNK_CIPHER as usize / 2);
            hbp::Raw::Stall(bytes[..keep].to_vec())
        }
        (_, o) => o,
    }));
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = super::super::blob_stream::open(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    assert!(start(&f.ctx, &f.fid, true));
    assert_eq!(s.wait_present(0, Duration::from_secs(4)).await, super::super::blob_stream::Wait::Ready, "premise: mid-chunk");
    assert!(is_running(&f.ctx.device, &f.fid), "premise: the fill is in flight");
    let t0 = Instant::now();
    stop_for_wipe();
    let took = t0.elapsed();
    assert!(took < Duration::from_millis(50), "the wipe waited {took:?} on a fill");
    assert_eq!(s.state(), super::super::blob_stream::State::Revoked, "nothing serves after the wipe");
    let _ = f.ended().await;
    reset_for_test();
}

// ── S7 (D10): a young post's 404 is "not there yet" ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_young_404_is_pending_old_404_is_gone() {
    let f = Fix::new(Opts::default()).await;
    file_asks::forget_pending_for_test();
    let now = crate::node::types::now_ms();
    let mut t = Table::new(&f);
    t.ask(&f, NodeLeg::Ready, true);
    t.pending.get_mut(&f.fid).unwrap().node.young_until = now + 60_000;
    t.fill_ended(&f, Outcome::Gone).await;
    assert_eq!(t.leg(&f), NodeLeg::Pending, "a 404 on a young post waits");
    assert!(t.pending[&f.fid].node.probed.is_some(), "and has had its turn");
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "node_pending");
    t.pending.get_mut(&f.fid).unwrap().node.own = true;
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "own_node_pending");
    t.pending.get_mut(&f.fid).unwrap().node.own = false;
    // Past seven days a 404 is gone, as before.
    t.pending.get_mut(&f.fid).unwrap().node.young_until = now - 1;
    t.fill_ended(&f, Outcome::Gone).await;
    assert_eq!(t.leg(&f), NodeLeg::Gone);
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "node_gone");
    file_asks::forget_pending_for_test();
}

#[test]
fn s7_an_old_post_stored_today_reads_gone_not_pending() {
    let now = 1_800_000_000_000i64;
    let day = 86_400_000;
    assert!(file_asks::young_until(now, Some(now - 30 * day), now) < now, "a month-old post stored today is not young");
    assert!(file_asks::young_until(now - 30 * day, Some(now), now) < now, "nor a card stored a month ago with a fresh stamp");
    assert_eq!(file_asks::young_until(now, Some(now + 5 * day), now), now + file_asks::YOUNG_MS, "a stamp in the future never extends the wait");
    assert_eq!(file_asks::young_until(now - day, None, now), now - day + file_asks::YOUNG_MS);
    assert!(file_asks::young_until((now - day) / 1000, Some(now), now) > now, "a seconds stamp is read as seconds");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_pending_retries_to_one_node_are_coalesced() {
    let f = Fix::new(Opts::default()).await;
    file_asks::forget_pending_for_test();
    let now = crate::node::types::now_ms();
    let mut t = Table::new(&f);
    t.ask(&f, NodeLeg::Ready, true);
    t.pending.get_mut(&f.fid).unwrap().node.young_until = now + 60_000;
    t.fill_ended(&f, Outcome::Gone).await;
    // Seven more young asks of the same author, all waiting.
    for i in 0..7u64 {
        let later = Instant::now() + Duration::from_millis(10 + i);
        t.pending.insert(
            format!("{:0>64}", i),
            PendingFileAsk {
                context: FileAskContext::Dm { peer: f.friend.master() },
                sender: f.author.clone(),
                asked: HashSet::new(),
                in_flight: None,
                negatives: Vec::new(),
                first_asked_at: later,
                last_asked_at: Since::At(later),
                node: NodeAsk { leg: NodeLeg::Pending, node_only: true, explicit: true, own: false, waits_slot: false, fill: Some(f.ctx.clone()), tries: 0, fill_gen: 0, young_until: now + 60_000, large: false, unset: None, probed: Some(later) },
                tapped: false,
            },
        );
    }
    file_asks::pending_due_now_for_test(&f.author);
    t.retries(&f).await;
    let probed = t.pending.values().filter(|a| a.node.leg != NodeLeg::Pending).count();
    assert_eq!(probed, 2, "as many as can load at once, not every young ask of the author");
    assert!(t.pending[&f.fid].node.leg != NodeLeg::Pending, "the one asked about longest ago goes first");
    t.retries(&f).await;
    assert_eq!(t.pending.values().filter(|a| a.node.leg != NodeLeg::Pending).count(), 2, "no other while they run");
    file_asks::forget_pending_for_test();
}

// e16-s9fix: BUG B, a friend's node whose name resolves into a home network.

/// A fill refused because the author's node name resolves into a home network ends with
/// its own honest state at once: no backoff, no automatic retry, peers still asked for an
/// ordinary card; a tap or a new offer tries again (the owner may fix the name).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s9_a_home_network_node_says_so_and_is_not_retried_by_itself() {
    let mut f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, true);
    t.fill_ended(&f, Outcome::HomeNetwork).await;
    assert!(matches!(t.leg(&f), NodeLeg::Home { .. }), "{:?}", t.leg(&f));
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "node_home");
    assert!(author_down(&f.author).is_none(), "nothing was contacted: no breaker");
    t.retries(&f).await;
    assert!(!is_running(&f.ctx.device, &f.fid), "nothing retries it by itself");
    assert!(matches!(t.leg(&f), NodeLeg::Home { .. }));
    t.upsert(&f, false).await;
    assert!(matches!(t.leg(&f), NodeLeg::Home { .. }), "a sweep leaves it");
    t.upsert(&f, true).await;
    assert!(is_running(&f.ctx.device, &f.fid), "a tap tries again");
    cancel(&f.ctx.device, &f.fid);
    let _ = f.ended().await;

    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, true);
    t.fill_ended(&f, Outcome::HomeNetwork).await;
    note_node_changed(&f.author);
    t.upsert(&f, false).await;
    assert!(!matches!(t.leg(&f), NodeLeg::Home { .. }), "a new offer re-arms the leg");
    cancel(&f.ctx.device, &f.fid);
}

/// An ordinary card whose author's node is on a home network still asks the peers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s9_a_home_network_node_leaves_an_ordinary_card_to_the_peers() {
    let f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    t.ask(&f, NodeLeg::Home { generation: node_gen(&f.author) }, false);
    t.upsert(&f, false).await;
    assert!(t.peer_asked(&f), "the online friend is asked");
}

// ── a post's ref handed back by the friend it went to (e16-refback, R-SN-27) ──

impl Fix {
    fn held_ref(&self) -> BlobRef {
        super::super::blob_ref::bound_blob(&self.w.store, &self.ctx.local_master, &self.fid).expect("bound")
    }

    /// `r` arrives for our own post by catch-up from the device `from`; the slot is emptied
    /// first when `fresh`, as on a device that never held one.
    fn hand_back(&self, from: &str, r: &BlobRef, fresh: bool) {
        if fresh {
            super::super::blob_ref::tests::empty_slot(&self.w.store, &self.fid);
        }
        let sha = super::super::file_commit::sha256_hex(&self.data);
        let card = crate::node::types::SyncFileMetaItem {
            dev: None, vm: None, blob: Some(Box::new(r.clone())), fid: self.fid.clone(), name: "clip.mp4".into(), ext: "mp4".into(),
            mime: "video/mp4".into(), size: r.size, img: false, w: None, h: None, mid: Some(MID.into()), ts: 1,
            sender: self.ctx.local_master.clone(), vthumb: None, thumb: None, sha256: Some(sha),
        };
        super::super::blob_ref::ingest_synced(&self.w.store, &self.ctx.local_master, from, &card);
    }

    fn lent(&self) -> bool {
        self.w.store.file_blob_lent(&self.fid)
    }

    fn index_gets(&self) -> usize {
        self.raw.requests.lock().unwrap().iter().filter(|l| l.contains(".idx")).count()
    }
}

/// A true ref from the friend fills from our own node, and its bytes make it ours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16rb_a_handed_back_ref_fills_from_our_own_node_and_is_proven_by_its_bytes() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    let good = f.held_ref();
    f.hand_back(&f.friend.dev(0), &good, true);
    assert!(f.bound() && f.lent(), "premise: held on the friend's word");
    assert!(f.plan().expect("a plan").target.own, "our own node");
    assert_eq!(f.fill().await, Outcome::Complete);
    let path = f.completed_event().expect("completed");
    assert!(super::super::at_rest::read_all(Path::new(&path)).unwrap() == f.data);
    assert!(f.bound() && !f.lent(), "the bytes proved it");
}

/// A false ref (another key or nonce prefix under the same blob id, which our post's pin
/// cannot tell apart) costs one look at the index: no byte of a file, no card shown broken, and
/// neither the friend's next try nor our own device's true ref is confused by it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16rb_a_false_handed_back_ref_costs_one_fetch_and_no_more() {
    for nonce in [false, true] {
        let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
        let good = f.held_ref();
        let mut bad = good.clone();
        if nonce {
            bad.nonce = "77".repeat(8);
        } else {
            bad.key = zeroize::Zeroizing::new("77".repeat(32));
        }
        f.hand_back(&f.friend.dev(0), &bad, true);
        assert!(f.lent(), "premise: it binds until it is tried");
        assert_eq!(f.fill().await, Outcome::NoPlan(NoPlan::NoRef), "a friend's lie is no broken file");
        assert!(!f.dead() && !f.bound() && !f.partial_any());
        assert_eq!((f.blob_gets(), f.index_gets()), (0, 1), "one look at the index");
        assert!(f.completed_event().is_none());
        for r in [&bad, &good] {
            f.hand_back(&f.friend.dev(0), r, false);
            assert!(!f.bound(), "the friend is not heard again for this file");
        }
        f.hand_back(&f.w.me.dev(0), &good, false);
        assert!(!f.lent(), "our own device's word");
        assert_eq!(f.fill().await, Outcome::Complete, "and the file opens");
    }
}

/// Bytes that are another file than our post names are never shown, whoever's ref led there;
/// on a friend's word the file is not dead for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16rb_a_handed_back_ref_to_other_bytes_never_completes() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, other_bytes: true, ..Opts::default() }).await;
    let r = f.held_ref();
    f.hand_back(&f.friend.dev(0), &r, true);
    assert_eq!(f.fill().await, Outcome::NoPlan(NoPlan::NoRef));
    assert!(f.completed_event().is_none() && !f.partial_any());
    assert!(!super::super::file_handler::file_bytes_on_disk(&f.w.store, &f.fid));
    assert!(!f.dead() && !f.bound());
}

/// Our own device's ref lands while the fill of a friend's false one runs: the end of that
/// fill leaves it alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16rb_a_late_failure_of_a_lent_ref_never_strips_ours() {
    let f = Fix::new(Opts { whose: Whose::Ours, other_bytes: true, ..Opts::default() }).await;
    let r = f.held_ref();
    f.hand_back(&f.friend.dev(0), &r, true);
    let (fid, tag) = (f.fid.clone(), part_tag(&r));
    let part = partial_path(&fid, &tag, "mp4");
    let other_key = BlobRef { key: zeroize::Zeroizing::new("55".repeat(32)), ..r.clone() };
    let other_nonce = BlobRef { nonce: "55".repeat(8), ..r.clone() };
    for ours in [other_key, other_nonce] {
        f.hand_back(&f.w.me.dev(0), &ours, true);
        assert_eq!(f.held_ref(), ours, "premise: ours took its place");
        assert_eq!(strip(&f.ctx, &fid, &tag, &part, "late"), Outcome::NoPlan(NoPlan::NoRef));
        assert_eq!(f.held_ref(), ours);
    }
}

/// The ref names a node the friend runs, one we even accepted for the friend's own files: our
/// post is still only ever asked of the node OUR settings name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16rb_a_handed_back_ref_never_leads_to_another_node() {
    let f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    let me = f.ctx.local_master.clone();
    let theirs = off::addr(7);
    let t = off::now();
    let offer = node_offer::sign_offer(&f.friend.d[0], &f.friend.master(), &me, t, Some(theirs.clone()));
    node_offer::ingest_offer(&f.w.store, &me, &f.friend.dev(0), &offer, t);
    node_offer::record_own_choice(&f.w.store, &node_offer::sign_choice(&f.w.me.d[0], &me, &f.friend.master(), &offer, true, t + 1));
    let id = theirs.node_id().unwrap();
    assert!(node_offer::usable(&f.w.store, &me, &f.friend.master(), &id).is_some(), "premise: we do use the friend's node for its files");
    let good = f.held_ref();
    let named = BlobRef { nodes: vec![id.clone()], ..good.clone() };
    f.hand_back(&f.friend.dev(0), &named, true);
    assert!(f.lent(), "premise: it binds");
    assert_eq!(f.plan().err(), Some(NoPlan::NoNode), "the friend's node was planned for our own post");
    // Naming both leads to ours.
    let both = BlobRef { nodes: vec![id, f.addr.node_id().unwrap()], ..good };
    f.hand_back(&f.w.me.dev(0), &both, false);
    assert_eq!(f.plan().expect("a plan").target.addr, f.addr);
}

/// The completion and the proof of a lent ref are one write: whatever sees the file complete
/// (a restart after a crash right there) sees the ref proven.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_lent_ref_is_proven_in_the_write_that_completes_its_file() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    let good = f.held_ref();
    f.hand_back(&f.friend.dev(0), &good, true);
    assert!(f.lent(), "premise");
    let seen = Arc::new(Mutex::new(None));
    let (at_mark, fid) = (seen.clone(), f.fid.clone());
    set_after_mark_hook(Some(Box::new(move |s| {
        let complete = s.get_file_metadata(&fid).unwrap().unwrap().completed_at.is_some();
        *at_mark.lock().unwrap() = Some((complete, s.file_blob_lent(&fid)));
    })));
    assert_eq!(f.fill().await, Outcome::Complete);
    assert_eq!(*seen.lock().unwrap(), Some((true, false)), "(complete, still lent) in the first state after the write");
}

impl Fix {
    /// The state of this file's card once a real pull of it has nobody left to ask, and
    /// again after the friend answered that it has no such file.
    async fn pulled(&mut self, t: &mut Table, explicit: bool) {
        while self.events.try_recv().is_ok() {}
        crate::node::file_handler::handle_request_file(
            self.fid.clone(), self.friend.master(), Vec::new(), &t.ws_tx, &t.peers, &t.servers, &self.ctx.event_tx, &mut t.pending,
            &mut t.receipts, &mut t.declined, &self.ctx.local_master, &self.ctx.device, &self.ctx.db_path, &self.ctx.db_passphrase,
            explicit, &self.ctx.cmd_tx,
        )
        .await;
    }

    fn state(&mut self) -> Option<String> {
        let mut out = None;
        while let Ok(e) = self.events.try_recv() {
            if let NetworkEvent::FileAvailability { file_id, state, .. } = e
                && file_id == self.fid
            {
                out = Some(state);
            }
        }
        out
    }

    fn set_own_node(&self, removed: bool) {
        let (me, t) = (self.ctx.local_master.clone(), off::now() + 1);
        let body = OwnBody::Node { endpoint: self.addr.endpoint.clone(), key: self.addr.key.clone(), removed };
        let s = node_offer::sign_own(&self.w.me.d[0], &me, body, t);
        node_offer::ingest_own(&self.w.store, &me, &self.w.me.dev(0), &s, t);
        assert_eq!(node_offer::own_node(&self.w.store, &me).is_none(), removed, "premise");
    }

    fn resize(&self, size: u64) {
        self.w.store.conn_for_test().execute("UPDATE files SET size_bytes = ?2 WHERE file_id = ?1", rusqlite::params![self.fid, size as i64]).unwrap();
    }
}

const OVER: u64 = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;

/// A large file of ours whose node is not set on this identity (a phrase restore) says so, with
/// a ref in hand or none; once the node is set the card stops asking for it by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_our_large_file_without_our_node_asks_for_the_node() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    f.set_own_node(true);
    f.resize(OVER);
    super::super::blob_ref::tests::empty_slot(&f.w.store, &f.fid);
    let mut t = Table::new(&f);
    t.peers.clear();
    f.pulled(&mut t, true).await;
    assert_eq!(f.state().as_deref(), Some("own_node_unset"), "no ref held, nobody online");
    t.retries(&f).await;
    assert_eq!(f.state(), None, "nothing changed: nothing said");
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(false);
    t.retries(&f).await;
    assert_eq!(f.state().as_deref(), Some("waiting"), "the node is set: the card asks for it no more");
    t.retries(&f).await;
    assert_eq!(f.state(), None, "said once");
}

/// The same with the ref in hand: a tap learns there is no node, and the file comes by itself
/// once the node is set.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_setting_our_node_starts_the_file_that_waited_for_it() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    f.set_own_node(true);
    let mut t = Table::new(&f);
    t.peers.clear();
    f.pulled(&mut t, true).await;
    let o = f.ended().await;
    assert_eq!(o, Outcome::NoPlan(NoPlan::NoOwnNode));
    t.pending.get_mut(&f.fid).unwrap().node.large = true;
    let generation = t.pending[&f.fid].node.fill_gen;
    t.ended_gen(&f, o, generation).await;
    assert_eq!(f.state().as_deref(), Some("own_node_unset"));
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(false);
    t.retries(&f).await;
    assert_eq!(f.ended().await, Outcome::Complete, "the file waited for the node, and it is here");
}

/// Only when the missing node is the cause: our own post, pinned to a node blob, no node set,
/// and nobody else who could bring it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_card_asks_for_our_node_only_when_that_is_the_cause() {
    // (ours, node unset, pinned, over the limit, the friend denied it, state)
    let cases = [
        (true, true, true, true, false, "own_node_unset"),
        (true, true, true, false, true, "own_node_unset"),
        (true, true, true, false, false, "waiting"),
        (true, false, true, true, false, "waiting"),
        (true, true, false, true, false, "waiting"),
        (false, true, true, true, false, "waiting"),
        (true, true, false, false, true, "gone"),
    ];
    for case @ (ours, unset, pinned, large, denied, want) in cases {
        let mut f = Fix::new(Opts { whose: if ours { Whose::Ours } else { Whose::Friends }, ..Opts::default() }).await;
        if ours {
            f.set_own_node(unset);
        }
        if large {
            f.resize(OVER);
        }
        super::super::blob_ref::tests::empty_slot(&f.w.store, &f.fid);
        if !pinned {
            f.w.store.conn_for_test().execute("UPDATE messages SET blob_pin = NULL WHERE message_id = ?1", [MID]).unwrap();
        }
        let row = f.w.store.get_file_metadata(&f.fid).unwrap().unwrap();
        let wants = super::super::blob_ref::wants_own_node(&f.w.store, &f.ctx.local_master, &row);
        assert_eq!(wants, ours && unset && pinned, "{case:?}");
        let mut t = Table::new(&f);
        t.peers.clear();
        f.pulled(&mut t, true).await;
        let mut state = f.state();
        if denied {
            let a = t.pending.get_mut(&f.fid).unwrap();
            a.negatives.push((FRIEND_DEV.to_string(), "gone".into()));
            state = Some(a.dead_end_for_test().0.to_string());
        }
        assert_eq!(state.as_deref(), Some(want), "{case:?}");
    }
}

/// The node was there when the file was asked for and gone when its fill began: the end of
/// that fill says so too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_node_taken_away_after_the_tap_is_asked_for_too() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Ready, false);
    t.pending.get_mut(&f.fid).unwrap().node.large = true;
    t.fill_ended(&f, Outcome::NoPlan(NoPlan::NoOwnNode)).await;
    assert_eq!(f.state().as_deref(), Some("own_node_unset"));
}

/// The node is set while both fill slots are busy: the file waits its turn, and the card says a
/// request is under way instead of asking for the node still.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_card_behind_busy_slots_stops_asking_for_the_node_once_set() {
    for node_only in [false, true] {
        let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
        f.set_own_node(true);
        let mut t = Table::new(&f);
        t.peers.clear();
        f.pulled(&mut t, true).await;
        let o = f.ended().await;
        let n = &mut t.pending.get_mut(&f.fid).unwrap().node;
        n.large = true;
        n.node_only = node_only;
        let generation = n.fill_gen;
        t.ended_gen(&f, o, generation).await;
        assert_eq!(f.state().as_deref(), Some("own_node_unset"), "premise");
        let dev = f.ctx.device.clone();
        let _a = occupy_slot_for_test(&dev, "a");
        let _b = occupy_slot_for_test(&dev, "b");
        tokio::time::sleep(Duration::from_millis(3)).await;
        f.set_own_node(false);
        t.retries(&f).await;
        assert_eq!(t.leg(&f), NodeLeg::Queued, "premise: node_only={node_only}");
        assert_eq!(f.state().as_deref(), Some("requesting"), "node_only={node_only}: the node is set and the card still asks for it");
        t.retries(&f).await;
        assert_eq!(f.state(), None, "said once");
    }
}

/// A node-only card no tap asked for starts nothing once the node is set, and still stops
/// asking for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_an_untapped_node_only_card_stops_asking_for_the_node_too() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    f.set_own_node(true);
    let mut t = Table::new(&f);
    t.peers.clear();
    t.ask(&f, NodeLeg::Off, true);
    let n = &mut t.pending.get_mut(&f.fid).unwrap().node;
    (n.explicit, n.own, n.large, n.unset) = (false, true, true, Some(node_gen(&f.author)));
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "own_node_unset", "premise");
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(false);
    t.retries(&f).await;
    assert_eq!(f.state().as_deref(), Some("waiting"));
    assert_eq!(t.leg(&f), NodeLeg::Off, "nobody tapped for it");
}

/// Another statement that leaves us without a node changes nothing on the card, not even when
/// the friend's answer comes before our next look; a node set after it still does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_second_removal_does_not_change_the_cause() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    f.set_own_node(true);
    f.resize(OVER);
    super::super::blob_ref::tests::empty_slot(&f.w.store, &f.fid);
    let mut t = Table::new(&f);
    t.peers.clear();
    f.pulled(&mut t, true).await;
    assert_eq!(f.state().as_deref(), Some("own_node_unset"), "premise");
    let before = node_gen(&f.author);
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(true);
    assert_ne!(node_gen(&f.author), before, "premise: a removal moves the generation too");
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "own_node_unset", "before our next look");
    t.retries(&f).await;
    assert_eq!(f.state(), None, "still no node set: nothing to say");
    assert_eq!(t.pending[&f.fid].dead_end_for_test().0, "own_node_unset", "after it");
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(false);
    t.retries(&f).await;
    assert_eq!(f.state().as_deref(), Some("waiting"), "now it is set");
}

/// A friend's catch-up hands the ref back after the tap: the waiting file starts by itself, and
/// one nobody tapped for does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_ref_that_lands_after_the_tap_starts_the_file() {
    for tapped in [true, false] {
        let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
        let good = f.held_ref();
        super::super::blob_ref::tests::empty_slot(&f.w.store, &f.fid);
        let mut t = Table::new(&f);
        t.peers.clear();
        f.pulled(&mut t, tapped).await;
        assert_eq!((t.leg(&f), f.state().as_deref()), (NodeLeg::Off, Some("waiting")), "premise");
        t.retries(&f).await;
        assert_eq!(t.leg(&f), NodeLeg::Off, "no ref yet: nothing starts");
        f.hand_back(&f.friend.dev(0), &good, true);
        assert!(f.lent(), "premise");
        t.retries(&f).await;
        if tapped {
            assert_eq!(t.leg(&f), NodeLeg::Running, "the ref is here and the card still waits");
            assert_eq!(f.ended().await, Outcome::Complete);
        } else {
            assert_eq!(t.leg(&f), NodeLeg::Off, "a look by itself starts no fill nobody tapped for");
        }
    }
}

/// A ref that lands starts nothing while it could not lead anywhere or a peer is already
/// answering: with no node of ours set the card goes on asking for it, and the file comes once
/// the node is set.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2_a_landed_ref_starts_only_what_can_run() {
    let mut f = Fix::new(Opts { whose: Whose::Ours, ..Opts::default() }).await;
    let good = f.held_ref();
    super::super::blob_ref::tests::empty_slot(&f.w.store, &f.fid);
    let mut t = Table::new(&f);
    t.peers.clear();
    f.pulled(&mut t, true).await;
    f.hand_back(&f.friend.dev(0), &good, true);
    assert!(f.bound(), "premise");
    // A peer was asked and may still answer.
    t.pending.get_mut(&f.fid).unwrap().in_flight = Some((FRIEND_DEV.to_string(), Instant::now()));
    t.retries(&f).await;
    assert_eq!(t.leg(&f), NodeLeg::Off, "a peer is asked: one holder at a time");
    // This device has no node client: nothing to start, nothing to say at every look.
    t.pending.get_mut(&f.fid).unwrap().in_flight = None;
    let _ = f.state();
    let device = f.ctx.device.clone();
    let client = client_for(&device);
    set_client(&device, None);
    t.retries(&f).await;
    assert_eq!((t.leg(&f), f.state()), (NodeLeg::Off, None));
    set_client(&device, client);

    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(true);
    super::super::blob_ref::tests::empty_slot(&f.w.store, &f.fid);
    f.w.store.conn_for_test().execute("UPDATE files SET blob_lent = NULL WHERE file_id = ?1", [&f.fid]).unwrap();
    f.resize(OVER);
    f.pulled(&mut t, true).await;
    assert_eq!(f.state().as_deref(), Some("own_node_unset"), "premise");
    f.resize(good.size);
    f.hand_back(&f.friend.dev(0), &good, false);
    assert!(f.bound() && f.lent(), "premise");
    t.retries(&f).await;
    assert_eq!((t.leg(&f), f.state()), (NodeLeg::Off, None), "no node to ask: the card stands");
    tokio::time::sleep(Duration::from_millis(3)).await;
    f.set_own_node(false);
    t.retries(&f).await;
    assert_eq!(f.ended().await, Outcome::Complete, "the node is set and the ref is here");
}

// ── e16-merge2: a peer's stream beside the node's fill ──────────────────────

fn held_header(size: u64, tapped: bool) -> crate::node::types::PendingFileStream {
    crate::node::types::PendingFileStream {
        aes_key: String::new(), aes_nonce: String::new(), file_name: "a.bin".into(), ext: "bin".into(), sender: FRIEND_DEV.into(),
        server_id: String::new(), channel_id: String::new(), message_id: String::new(), is_image: false, width: None, height: None,
        retry_count: 0, size, pushed: false, tapped, stale_push: None, stopped: false, reasks: 0, since: Instant::now() - Duration::from_secs(1),
        lost: false, soon: false, old_keys: Vec::new(),
    }
}

type Held = HashMap<String, crate::node::types::PendingFileStream>;

impl Table {
    /// The friend came back after its stream to us was cut.
    async fn friend_returned(&mut self, f: &Fix, held: &mut Held) {
        crate::node::file_handler::reask_dead_file_streams(
            |_| false, Some((FRIEND_DEV, Instant::now())), &HashSet::new(), &mut HashMap::new(), held,
            &self.ws_tx, &self.peers, &self.servers, &f.ctx.event_tx, &mut self.pending, &mut self.receipts, &mut self.declined,
            &f.ctx.local_master, &f.ctx.device, &f.ctx.db_path, &f.ctx.db_passphrase, &f.ctx.cmd_tx,
        )
        .await;
    }
}

/// A file cut on its way from a friend is asked of its storage node first, and while the
/// node fills it no friend is asked, however often one returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16mg2_a_cut_stream_is_asked_of_the_node_and_of_nobody_beside_it() {
    let f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
    let mut t = Table::new(&f);
    let mut held = Held::from([(f.fid.clone(), held_header(5 * MIB + 1234, true))]);
    t.friend_returned(&f, &mut held).await;
    assert_eq!((t.leg(&f), t.peer_asked(&f), held[&f.fid].reasks), (NodeLeg::Running, false, 1), "leg, friend asked, re-asks");
    for ask_left in [true, false] {
        if !ask_left {
            t.pending.clear();
        }
        held.get_mut(&f.fid).unwrap().since = Instant::now() - Duration::from_secs(1);
        t.friend_returned(&f, &mut held).await;
        assert!(!t.peer_asked(&f) && held[&f.fid].reasks == 1, "asked again beside the node, ask left: {ask_left}");
    }
}

/// The node leg of such an ask keeps the size rule: past the auto-download size only a file
/// somebody tapped for (R-SN-22).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16mg2_a_cut_stream_starts_a_node_fill_by_the_pulls_own_rule() {
    for tapped in [false, true] {
        let f = Fix::new(Opts { mode: Evil::StallHead, ..Opts::default() }).await;
        let mut t = Table::new(&f);
        crate::node::file_handler::set_auto_download_conf(0, Default::default());
        let mut held = Held::from([(f.fid.clone(), held_header(5 * MIB + 1234, tapped))]);
        t.friend_returned(&f, &mut held).await;
        crate::node::file_handler::set_auto_download_conf(169, Default::default());
        assert_eq!((t.leg(&f) == NodeLeg::Running, t.peer_asked(&f)), (tapped, !tapped), "tapped {tapped}: the node fills it, the friend is asked");
    }
}

/// A fill gives way to a peer's bytes, never to its header alone, and never while played.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16mg2_a_fill_gives_way_only_to_bytes_and_never_while_played() {
    use crate::node::ws_stream_transfer::{StreamKind, WsTransferState, STREAM_TAKEOVER_IDLE};
    let f = Fix::new(Opts::default()).await;
    let held = Held::from([(f.fid.clone(), held_header(5 * MIB + 1234, true))]);
    let id = crate::node::file_handler::file_stream_id(&f.fid, FRIEND_DEV, &f.ctx.device);
    let temp = f.w._tmp.path().join("arriving.tmp");
    let stream = |sender: &str, quiet: Duration| {
        HashMap::from([(id.clone(), WsTransferState {
            kind: StreamKind::File, id: id.clone(), total_size: 10, bytes_received: 1, temp_file: std::fs::File::create(&temp).unwrap(),
            temp_path: temp.clone(), progress: None, sender: sender.into(), last_frame_at: Instant::now() - quiet,
        })])
    };
    let stops = |streams: &HashMap<String, WsTransferState>| {
        let flag = occupy_slot_for_test(&f.ctx.device, &f.fid);
        crate::node::file_handler::fills_give_way(streams, &held, &f.ctx.device);
        assert_eq!(fills(&f.ctx.device, &f.fid), !flag.load(Ordering::SeqCst));
        flag.load(Ordering::SeqCst)
    };
    assert!(!stops(&HashMap::new()), "a header alone stopped the fill");
    assert!(!stops(&stream("another device", Duration::ZERO)), "another device's stream stopped it");
    assert!(!stops(&stream(FRIEND_DEV, STREAM_TAKEOVER_IDLE)), "a stream that stalled stopped it");
    assert!(stops(&stream(FRIEND_DEV, Duration::ZERO)), "the file comes twice at once");
    let (ext, size, partial) = play_shape(&f.w.store, &f.ctx.local_master, &f.fid).expect("node-backed");
    let s = super::super::blob_stream::open(&f.ctx.device, &f.fid, &ext, size, &partial).expect("stream");
    s.touch();
    assert!(s.playing(), "SETUP somebody plays it");
    assert!(!stops(&stream(FRIEND_DEV, Duration::ZERO)), "a file being played lost its fill");
}

// ── e16-merge3: the repair of cut files beside the node's fill ──────────────

/// While the node fills a file, the peer's copy we hold a header of is neither asked for again
/// nor called cut, however it was lost; once the fill ended without the file it is both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16mg3_a_file_its_node_fills_is_neither_repaired_nor_called_cut() {
    use crate::node::file_handler::{ask_after_fill, ask_cut_files, handle_webrtc_transfer_failed, tell_cut};
    let mut f = Fix::new(Opts::default()).await;
    let mut t = Table::new(&f);
    let (device, fid) = (f.ctx.device.clone(), f.fid.clone());
    let due = |held: &Held| {
        let none = HashMap::<String, ()>::new();
        crate::node::push_repair::PushRepair::default().due(held, &none, &device, |_| false, |_| false, |_| false, Instant::now()).len()
    };
    let filling = occupy_slot_for_test(&device, &fid);
    let mut held = Held::from([(fid.clone(), held_header(5 * MIB + 1234, false))]);
    handle_webrtc_transfer_failed(
        crate::node::file_handler::file_stream_id(&fid, FRIEND_DEV, &device), FRIEND_DEV.into(), "closed".into(), &device,
        &mut HashSet::new(), &mut Default::default(), &mut held, &mut Default::default(), &t.ws_tx, &t.peers, &f.ctx.event_tx, &mut Default::default(),
        &t.servers, &f.ctx.local_master, &f.ctx.db_path, &f.ctx.db_passphrase,
    )
    .await;
    assert!(held[&fid].lost, "SETUP its data channel died");
    assert_eq!(due(&held), 0, "a peer is asked beside the node");
    ask_cut_files(
        vec![(fid.clone(), FRIEND_DEV.into())], &mut held, &t.ws_tx, &t.peers, &t.servers, &f.ctx.event_tx, &mut t.pending, &mut t.receipts,
        &mut t.declined, &f.ctx.local_master, &device, &f.ctx.db_path, &f.ctx.db_passphrase, &f.ctx.cmd_tx,
    )
    .await;
    assert_eq!((f.state(), t.pending.len(), held[&fid].lost), (None, 0, true), "told, asked, still known to be lost");
    held.get_mut(&fid).unwrap().stopped = true;
    assert!(ask_after_fill(&mut held, &fid, true) && !ask_after_fill(&mut held, "another", true));
    let p = &held[&fid];
    assert_eq!((p.soon, p.tapped, p.stopped), (true, true, false), "the tap waits for the fill's end");

    filling.store(true, Ordering::SeqCst);
    assert_eq!(due(&held), 1, "the fill ended without the file and nobody asks");
    tell_cut(&f.ctx.event_tx, &device, &fid).await;
    assert_eq!(f.state().as_deref(), Some("cut"));
}

/// A fill that ends without the file, its ask long ended by a peer's header: the peer is
/// asked, or the card is told. A copy on its way is neither asked for nor called cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16mg3_a_fill_without_an_ask_hands_over_to_the_header() {
    use crate::node::file_handler::fill_left_header;
    let mut f = Fix::new(Opts::default()).await;
    let (device, fid) = (f.ctx.device.clone(), f.fid.clone());
    let used_up = || {
        let mut p = held_header(5 * MIB + 1234, false);
        p.reasks = u8::MAX;
        p
    };
    let stopped = || {
        let mut p = held_header(5 * MIB + 1234, false);
        p.stopped = true;
        p
    };
    // (header, called off, a copy arrives) -> (asked for soon, what the card is told)
    for (what, p, gave_way, running, soon, told) in [
        ("failed", held_header(5 * MIB + 1234, false), false, false, true, None),
        ("gave way to the peer", held_header(5 * MIB + 1234, false), true, false, false, None),
        ("asked too often", used_up(), false, false, false, Some("cut")),
        ("asked too often, but it arrives", used_up(), false, true, false, None),
        ("stopped by the person", stopped(), true, false, false, Some("cut")),
    ] {
        let mut held = Held::from([(fid.clone(), p)]);
        fill_left_header(&mut held, &f.ctx.event_tx, &device, &fid, gave_way, running).await;
        assert_eq!((held[&fid].soon, f.state().as_deref()), (soon, told), "{what}");
    }
}

/// A file its node brought ends the header held for it, and a peer's copy still on its way is
/// dropped; a fill that brought nothing leaves the header alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16mg3_a_file_the_node_brought_waits_for_no_peer() {
    use crate::node::file_handler::{note_landed_elsewhere, EarlyStreams};
    let mut f = Fix::new(Opts::default()).await;
    let mut held = Held::from([(f.fid.clone(), held_header(5 * MIB + 1234, false))]);
    let mut early = EarlyStreams::default();
    let ended = |held: &mut Held, early: &mut EarlyStreams, f: &Fix| note_landed_elsewhere(held, early, &f.fid, &f.ctx.device, &f.ctx.db_path, &f.ctx.db_passphrase);
    ended(&mut held, &mut early, &f);
    assert_eq!(held.len(), 1, "the file is not here, and its header is forgotten");
    assert_eq!(f.fill().await, Outcome::Complete);
    ended(&mut held, &mut early, &f);
    assert!(held.is_empty(), "a landed file still waits for a peer");
    let copy = f.w._tmp.path().join("copy.tmp");
    std::fs::write(&copy, b"a second copy").unwrap();
    let request = crate::node::ws_stream_transfer::StreamRequest {
        kind: crate::node::ws_stream_transfer::StreamKind::File,
        id: crate::node::file_handler::file_stream_id(&f.fid, FRIEND_DEV, &f.ctx.device),
        size: 13,
        temp_path: copy.clone(),
    };
    let t = Table::new(&f);
    crate::node::file_handler::handle_completed_stream(
        request, FRIEND_DEV, &f.ctx.device, &mut held, &mut HashMap::new(), &mut HashMap::new(), &mut early, &mut HashMap::new(),
        &crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[9; 32]), &f.ctx.event_tx, &t.ws_tx, &t.peers,
        &f.ctx.db_path, &f.ctx.db_passphrase,
    )
    .await;
    assert!(early.is_empty() && !copy.exists(), "the peer's copy is parked for a header nobody waits for");
}
