//! A large send across restarts, below the node loop: the row, its verdict, its path, and
//! everything that ends it. The loop's half is in the harness (`e16-s9` there).

use super::*;
use crate::node::large_send::{begin, is_running, reset_for_test, sealing};
use crate::node::node_offer::tests as off;
use crate::storage::messages::RowV4;

const ME: &str = "12D3KooWMe";
const DEV: &str = "12D3KooWMyDevice";
const ADA: &str = "12D3KooWAda";
const BOB: &str = "12D3KooWBob";
const DAY: i64 = 86_400_000;

struct Fix {
    tmp: crate::test_tmp::TestDir,
    store: MessageStore,
    _g: std::sync::MutexGuard<'static, ()>,
}

impl Fix {
    fn new() -> Fix {
        let g = off::guard();
        reset_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("root")).unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path().join("root")) };
        let store = MessageStore::open(tmp.path().join("root/m.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        for f in [ADA, BOB] {
            store.save_friend(f, "accepted", "", 1).unwrap();
        }
        Fix { tmp, store, _g: g }
    }

    fn source(&self, name: &str) -> PathBuf {
        let p = self.tmp.path().join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        // Once: a second write would be a change to every row that names it.
        if !p.exists() {
            std::fs::write(&p, b"the whole film").unwrap();
        }
        p
    }

    fn row(&self, mid: &str, peer: &str) -> LargeSendRow {
        let src = self.source("film.mkv");
        let now = super::super::types::now_ms() * 1000;
        new_row(DEV, peer, mid, "the caption", "film.mkv", "mkv", Some("al"), (Some(1920), Some(1080)), now, 14, &src).unwrap()
    }

    fn add(&self, mid: &str, peer: &str) {
        assert!(self.store.large_send_add(&self.row(mid, peer)).unwrap());
    }

    fn mids(&self) -> Vec<String> {
        self.store.large_sends().unwrap().into_iter().map(|r| r.mid).collect()
    }

    fn post(&self, mid: &str) -> Result<i64, String> {
        self.store.insert_dm(ME, ADA, "[file:f]", true, 5, None, None, Some(mid), None, Some("f"), Some(5_000), None, RowV4::default())
    }
}

impl Drop for Fix {
    fn drop(&mut self) {
        reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }
}

fn failed_of(told: &[NetworkEvent]) -> Vec<(String, String)> {
    told.iter()
        .filter_map(|e| match e {
            NetworkEvent::FileFailed { file_id, error } => Some((file_id.clone(), error.clone())),
            _ => None,
        })
        .collect()
}

fn over_of(told: &[NetworkEvent]) -> Vec<String> {
    told.iter()
        .filter_map(|e| match e {
            NetworkEvent::LargePass { message_id, done: true, .. } => Some(message_id.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn e16s9_a_row_keeps_everything_the_send_needs() {
    let f = Fix::new();
    let row = f.row("m1", ADA);
    assert!(f.store.large_send_add(&row).unwrap());
    assert!(f.store.large_sends().unwrap() == vec![row.clone()], "the row reads back as it was written");
    assert_eq!((row.tries, row.text.as_str(), row.album.as_deref()), (1, "the caption", Some("al")), "its own pass is counted");
    assert!(!f.store.large_send_add(&row).unwrap(), "one row per message id");
}

/// The table is new: a database of an earlier build opens with its rows and takes sends.
#[test]
fn e16s9_an_existing_database_gets_the_table() {
    let f = Fix::new();
    f.post("old").unwrap();
    f.store.conn_for_test().execute_batch("DROP TABLE large_sends").unwrap();
    // The schema runs once per path per process: run it as an upgrade would.
    MessageStore::init_schema(f.store.conn_for_test()).unwrap();
    MessageStore::init_schema(f.store.conn_for_test()).unwrap();
    assert!(f.store.dm_message_exists("old"), "its messages stay");
    f.add("m1", ADA);
    assert_eq!(f.mids(), ["m1"]);
}

#[test]
fn e16s9_the_post_and_the_end_of_its_row_are_one_commit() {
    let f = Fix::new();
    f.add("m1", ADA);
    // The post fails after the row went: both come back.
    let err = f.store.large_send_post(DEV, "m1", |_| Err("disk full".into()));
    assert!(err.is_err());
    assert_eq!(f.mids(), ["m1"], "a post that was not stored keeps its send");
    // The store took no row (a duplicate): the same.
    assert!(f.store.large_send_post(DEV, "m1", |_| Ok(0)).is_err());
    assert_eq!(f.mids(), ["m1"]);
    assert!(!f.store.large_send_post("another device", "m1", |_| f.post("m1")).unwrap(), "another device's send is not ours to post");
    assert!(!f.store.dm_message_exists("m1"));
    assert_eq!(f.store.large_send_post(DEV, "m1", |_| f.post("m1")), Ok(true));
    assert!(f.store.dm_message_exists("m1") && f.mids().is_empty());
    // Ended, or failed: nothing is written.
    assert_eq!(f.store.large_send_post(DEV, "gone", |_| f.post("gone")), Ok(false));
    f.add("m2", ADA);
    assert!(f.store.large_send_fail(DEV, "m2", "why", 1).unwrap());
    assert_eq!(f.store.large_send_post(DEV, "m2", |_| f.post("m2")), Ok(false));
    assert!(!f.store.dm_message_exists("gone") && !f.store.dm_message_exists("m2"));
}

#[test]
fn e16s9_the_verdict_on_an_interrupted_send() {
    let f = Fix::new();
    let row = f.row("m1", ADA);
    let sent = row.order_us / 1000;
    let at = |r: &LargeSendRow, ms: i64| judge(&f.store, ME, r, sent + ms).unwrap();
    assert_eq!(at(&row, 0), Verdict::Go);
    assert_eq!(at(&row, DAY - 1), Verdict::Go);
    assert_eq!(at(&row, DAY), Verdict::Fail(ERR_TOO_OLD));
    assert_eq!(at(&row, -5 * 60_000), Verdict::Go, "a send stamp may run five minutes ahead of our clock");
    assert_eq!(at(&row, -DAY), Verdict::Wait, "a clock that is behind tells no age");

    let tries = |tries| LargeSendRow { tries, ..row.clone() };
    assert_eq!(at(&tries(2), 0), Verdict::Go, "one interrupted restart");
    assert_eq!(at(&tries(3), 0), Verdict::Fail(ERR_INTERRUPTED), "two are enough");

    let was = |s: SourceStamp| LargeSendRow { source: s, ..row.clone() };
    let s = row.source.clone();
    for changed in [
        SourceStamp { len: s.len + 1, ..s.clone() },
        SourceStamp { modified_ns: s.modified_ns.map(|t| t - 1), ..s.clone() },
        SourceStamp { modified_ns: None, ..s.clone() },
    ] {
        assert_eq!(at(&was(changed), 0), Verdict::Fail(ERR_SOURCE_CHANGED));
    }
    #[cfg(unix)]
    {
        let ino = s.ino.map(|i| i + 1);
        assert_eq!(at(&was(SourceStamp { ino, ..s.clone() }), 0), Verdict::Fail(ERR_SOURCE_CHANGED), "another file under its name");
        // A reboot renumbers devices, and some file systems their files with them.
        assert_eq!(at(&was(SourceStamp { ino, dev: s.dev.map(|d| d + 1), ..s.clone() }), 0), Verdict::Go);
    }
    std::fs::remove_file(f.tmp.path().join("film.mkv")).unwrap();
    assert_eq!(at(&row, 0), Verdict::Fail(ERR_SOURCE_GONE));
}

#[test]
fn e16s9_a_stored_post_or_a_lost_friend_ends_the_send() {
    let f = Fix::new();
    let now = super::super::types::now_ms();
    let judged = |peer: &str, mid: &str| judge(&f.store, ME, &f.row(mid, peer), now).unwrap();
    assert_eq!(judged(ADA, "m1"), Verdict::Go);
    assert_eq!(judged(ME, "m1"), Verdict::Go, "Saved messages need no friend");
    f.post("posted").unwrap();
    assert_eq!(judged(ADA, "posted"), Verdict::End);
    assert_eq!(judged("12D3KooWStranger", "m1"), Verdict::End);
    f.store.save_friend(ADA, "removed", "outgoing", 0).unwrap();
    assert_eq!(judged(ADA, "m1"), Verdict::End);
    crate::node::blocklist::block(BOB);
    assert_eq!(judged(BOB, "m1"), Verdict::End);
}

/// What a start says of each row: gone, failed once and told once, or the oldest one to go on.
#[test]
fn e16s9_a_start_settles_every_row_and_takes_up_one() {
    let f = Fix::new();
    let now = super::super::types::now_ms();
    let add = |mid: &str, change: &dyn Fn(&mut LargeSendRow)| {
        let mut r = f.row(mid, ADA);
        change(&mut r);
        assert!(f.store.large_send_add(&r).unwrap());
    };
    add("later", &|_| {});
    add("first", &|r| r.order_us -= 5_000_000);
    add("old", &|r| r.order_us -= 2 * DAY * 1000);
    add("sibling", &|r| r.device = "another device".into());
    add("stranger", &|r| r.peer = "12D3KooWStranger".into());
    add("told", &|_| {});
    add("forgotten", &|_| {});
    f.store.large_send_fail(DEV, "told", "why", now - 6 * DAY).unwrap();
    f.store.large_send_fail(DEV, "forgotten", "why", now - 8 * DAY).unwrap();
    add("running", &|r| r.order_us -= 9_000_000);
    let guard = begin("running", DEV, 1, false).unwrap();

    let (told, next) = settle(&f.store, ME, DEV).unwrap();
    assert_eq!(next.map(|r| r.mid).as_deref(), Some("first"), "the oldest that may go, never one whose pass runs");
    assert_eq!(failed_of(&told), [("old".to_string(), ERR_TOO_OLD.to_string())]);
    assert_eq!(over_of(&told), ["stranger"]);
    let mut left = f.mids();
    left.sort();
    assert_eq!(left, ["first", "later", "old", "running", "told"], "another device's row and a week-old failure go");
    let (told, _) = settle(&f.store, ME, DEV).unwrap();
    assert!(told.is_empty(), "a failure is told once");
    drop(guard);
    assert_eq!(settle(&f.store, ME, DEV).unwrap().1.unwrap().mid, "running", "its pass over, it is taken up");
}

#[test]
fn e16s9_no_send_ever_has_two_passes() {
    let f = Fix::new();
    let first = begin("m1", DEV, 1, false).expect("free");
    assert!(begin("m1", DEV, 1, false).is_none() && begin("m1", DEV, 2, true).is_none());
    let auto = begin("m2", DEV, 2, true).expect("one restarted send");
    assert!(begin("m3", DEV, 2, true).is_none(), "restarted sends go one at a time");
    assert!(begin("m3", "another device", 2, true).is_some());
    let own = begin("m3", DEV, 1, false).expect("a new send never waits for them");
    assert_eq!(sealing(), (3, 0, 0));
    drop((auto, own));
    let last = begin("m4", DEV, MAX_TRIES, true).expect("free again");
    assert_eq!(sealing(), (2, 1, 0), "a quit loses only the last try");
    drop((first, last));
    assert!(!is_running("m1") && sealing() == (0, 0, 0));
    // A pass counts before it starts, and no more than allowed.
    f.add("m1", ADA);
    assert!(f.store.large_send_try(DEV, "m1", MAX_TRIES).unwrap() && f.store.large_send_try(DEV, "m1", MAX_TRIES).unwrap());
    assert!(!f.store.large_send_try(DEV, "m1", MAX_TRIES).unwrap());
    assert_eq!(f.store.large_sends().unwrap()[0].tries, 3);
    f.add("m2", ADA);
    f.store.large_send_fail(DEV, "m2", "why", 1).unwrap();
    assert!(!f.store.large_send_try(DEV, "m2", MAX_TRIES).unwrap(), "a failed send is not started again");
}

/// Deleting the card, removing or blocking the friend, clearing the conversation: the row
/// goes and a running pass is told, for that friend alone.
#[test]
fn e16s9_what_ends_a_pending_send() {
    type End = fn(&MessageStore);
    let ends: [(&str, End); 5] = [
        ("deleted", |s| assert!(s.large_send_end("m1").unwrap())),
        ("friend removed", |s| s.remove_friend(ADA).unwrap()),
        ("blocked", |s| s.block_peer(ADA).unwrap()),
        ("blocked on another device", |s| s.block_peer_at(ADA, 5).unwrap()),
        ("cleared", |s| assert_eq!(s.prune_dm_messages_before(ADA, i64::MAX), Ok(0))),
    ];
    for (why, end) in ends {
        let f = Fix::new();
        f.add("m1", ADA);
        f.add("m2", BOB);
        let (ada, bob) = (begin("m1", DEV, 1, false).unwrap(), begin("m2", DEV, 1, false).unwrap());
        end(&f.store);
        assert_eq!(f.mids(), ["m2"], "{why}");
        assert!(ada.ended() && !bob.ended(), "{why}: only that send's pass stops");
    }
    let f = Fix::new();
    f.add("m1", ADA);
    f.store.prune_dm_messages_before(ADA, super::super::types::now_ms() - DAY).unwrap();
    assert_eq!(f.mids(), ["m1"], "a send newer than what is cleared stays");
    assert!(!f.store.large_send_end("nothing").unwrap());
}

/// A send that waits with no pass is ended by its friend's removal or block: its card has
/// nobody else to hear it from. A running pass says so itself.
#[test]
fn e16s9_an_ended_send_without_a_pass_is_told() {
    type End = fn(&MessageStore);
    let ends: [(&str, End); 3] = [
        ("friend removed", |s| s.remove_friend(ADA).unwrap()),
        ("blocked", |s| s.block_peer(ADA).unwrap()),
        ("blocked on another device", |s| s.block_peer_at(ADA, 5).unwrap()),
    ];
    for (why, end) in ends {
        let f = Fix::new();
        let ((cmd, _cmd_rx), (ev, mut told)) = (mpsc::channel(1), mpsc::channel(8));
        node_started(DEV, &cmd, &ev);
        f.add("waits", ADA);
        f.add("runs", ADA);
        f.add("bob", BOB);
        let _pass = begin("runs", DEV, 1, false).unwrap();
        end(&f.store);
        let got: Vec<NetworkEvent> = std::iter::from_fn(|| told.try_recv().ok()).collect();
        assert_eq!(over_of(&got), ["waits"], "{why}");
    }
}

/// A computer that starts before it knows the time: the send's age cannot be told, so it
/// waits, and goes on once the clock is right.
#[test]
fn e16s9_a_clock_behind_at_the_start_only_waits() {
    let f = Fix::new();
    let mut r = f.row("m1", ADA);
    r.order_us += 3 * DAY * 1000;
    assert!(f.store.large_send_add(&r).unwrap());
    let (told, next) = settle(&f.store, ME, DEV).unwrap();
    assert!(told.is_empty(), "told {:?}", failed_of(&told));
    assert!(next.is_none(), "nor does it go out with a stamp from the future");
    assert_eq!(f.store.large_sends().unwrap()[0].failed, None);
    f.store.conn_for_test().execute("UPDATE large_sends SET order_us = order_us - 259200000000", []).unwrap();
    assert_eq!(settle(&f.store, ME, DEV).unwrap().1.map(|r| r.mid).as_deref(), Some("m1"));
}

/// A backup, a link snapshot, a landing and a phrase restore all run one of these two.
#[test]
fn e16s9_no_copy_and_no_new_device_holds_a_pending_send() {
    for leave in [MessageStore::scrub_device_secrets as fn(&MessageStore) -> _, MessageStore::forget_device_secrets] {
        let f = Fix::new();
        f.add("m1", ADA);
        leave(&f.store).unwrap();
        assert!(f.mids().is_empty());
    }
}

/// An iPhone update moves the app's container and a portable copy its data root: a source
/// inside either is found again, and one of the person's own stays where they have it.
#[test]
fn e16s9_a_source_in_our_folders_is_found_after_they_move() {
    let f = Fix::new();
    let (docs, temp) = (f.tmp.path().join("c1/Documents"), f.tmp.path().join("c1/tmp"));
    // Not the fixture's root: Windows moves no folder that holds an open database.
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", f.tmp.path().join("c1/data")) };
    set_pick_folders(Some(docs.clone()), Some(temp.clone()));
    let cases = [
        ("c1/Documents/picked_images/a.mov", ROOT_DOCUMENTS),
        ("c1/tmp/pick_1/b.mov", ROOT_TEMP),
        ("c1/data/files/c.bin", ROOT_DATA),
    ];
    let rows: Vec<LargeSendRow> = cases
        .iter()
        .map(|(rel, root)| {
            let r = new_row(DEV, ADA, rel, "", "a", "mov", None, (None, None), 1, 14, &f.source(rel)).unwrap();
            assert_eq!(&r.root, root);
            assert!(!Path::new(&r.path).is_absolute() && !r.path.contains("c1"), "{} names no folder of ours", r.path);
            r
        })
        .collect();
    std::fs::rename(f.tmp.path().join("c1"), f.tmp.path().join("c2")).unwrap();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", f.tmp.path().join("c2/data")) };
    set_pick_folders(Some(f.tmp.path().join("c2/Documents")), Some(f.tmp.path().join("c2/tmp")));
    for r in &rows {
        assert!(source_path(r).is_some_and(|p| p.is_file()), "{} was not found again", r.path);
        assert_eq!(judge_source(r, 0), Verdict::Go, "the same file after the move");
    }
    set_pick_folders(None, None);
    assert_eq!(source_path(&rows[0]), None, "a folder this run does not know names nothing");

    let own = f.source("Movies/film.mkv");
    let r = new_row(DEV, ADA, "own", "", "film", "mkv", None, (None, None), 1, 14, &own).unwrap();
    assert_eq!((r.root.as_str(), source_path(&r)), ("", Some(own)));
    let out = LargeSendRow { root: ROOT_DATA.into(), path: "../c2/secret".into(), ..r };
    assert_eq!(source_path(&out), None, "a stored path never climbs out of its folder");
}

/// Clear downloads keeps one of our own files a pending send still reads.
#[test]
fn e16s9_clear_downloads_keeps_a_pending_sends_source() {
    let f = Fix::new();
    for (fid, name) in [("keep", "keep.bin"), ("clear", "clear.bin")] {
        let path = f.source(&format!("root/files/{name}"));
        f.store
            .insert_file_metadata(fid, name, "bin", "", 14, 0, false, None, None, None, "dm", BOB, BOB, false, 1, None, None, None)
            .unwrap();
        f.store.mark_file_complete(fid, path.to_str().unwrap()).unwrap();
    }
    let src = f.tmp.path().join("root/files/keep.bin");
    f.store.large_send_add(&new_row(DEV, ADA, "m1", "", "keep.bin", "bin", None, (None, None), 1, 14, &src).unwrap()).unwrap();
    let cleared = || f.store.all_on_disk_paths().unwrap().iter().map(|p| p.rsplit('/').next().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(cleared(), ["clear.bin"]);
    f.store.large_send_end("m1").unwrap();
    assert_eq!(cleared().len(), 2);
}

/// What a crash between the files row and the post leaves goes before the next pass of the
/// same id, whose file id is the same; a stored post is never touched.
#[test]
fn e16s9_the_rows_of_a_pass_that_never_posted_go() {
    let f = Fix::new();
    let file = |fid: &str, mid: &str| {
        f.store
            .insert_file_metadata(fid, "a", "bin", "", 14, 0, false, None, None, Some(mid), "dm", ADA, ME, true, 1, None, None, None)
            .unwrap();
        f.store.mark_file_complete(fid, &format!("/x/{fid}")).unwrap();
        let job = crate::storage::messages::NewPlacement {
            fid, json: "{}", node_id: "n", idx: b"i", device: DEV, lane: "large", size: 14, node_only: true, now_ms: 1,
        };
        assert!(f.store.set_own_file_blob_job(&job).unwrap());
    };
    file("f1", "m1");
    file("f2", "m2");
    f.post("m2").unwrap();
    f.add("m1", ADA);
    assert!(f.store.placements_unbound_large(DEV, i64::MAX).is_empty(), "the placer leaves a pending send's rows to it");
    assert_eq!(f.store.drop_unposted_large("m1").unwrap(), ["/x/f1"]);
    assert!(f.store.get_file_metadata("f1").unwrap().is_none() && f.store.placement_row(DEV, "f1").is_none());
    assert!(f.store.drop_unposted_large("m2").unwrap().is_empty(), "a stored post keeps its file");
    assert!(f.store.placement_row(DEV, "f2").is_some());
}

/// A result finds the loop that runs when it is ready, not the one its pass began under.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn e16s9_a_finished_pass_goes_to_the_loop_that_runs_now() {
    let _g = off::guard();
    let cmd = || NodeCommand::ReadvertiseAutoDlPref;
    let (ev, _ev_rx) = mpsc::channel(1);
    let (old, old_rx) = mpsc::channel(1);
    node_started("dev-loop", &old, &ev);
    drop(old_rx);
    hand_over("dev-loop", cmd()).await;
    let (new, mut new_rx) = mpsc::channel(1);
    node_started("dev-loop", &new, &ev);
    hand_over("dev-loop", cmd()).await;
    assert!(new_rx.try_recv().is_ok());
    drop(new);
    assert!(new_rx.recv().await.is_none(), "the registry keeps no loop's channel open");
    hand_over("dev-loop", cmd()).await;
}

/// The preview comes after the row stands: once, and only while it is awaited.
#[test]
fn e16s9_a_movies_row_waits_for_its_preview_once() {
    let f = Fix::new();
    let row = |mid: &str, ext: &str, dims| new_row(DEV, ADA, mid, "", "film", ext, None, dims, 1, 14, &f.source("film.mkv")).unwrap();
    for ext in PREVIEWED {
        assert!(row("m", ext, (None, None)).preview_due, "{ext}");
    }
    assert!(!row("m", "zip", (None, None)).preview_due && !row("m", "mp4", (Some(16), Some(9))).preview_due);
    f.store.large_send_add(&row("m1", "mp4", (None, None))).unwrap();
    assert!(f.store.large_send_preview("m1", (Some(1920), Some(1080)), Some("still")).unwrap());
    assert!(!f.store.large_send_preview("m1", (None, None), None).unwrap(), "a second answer changes nothing");
    let kept = f.store.large_send_pending(DEV, "m1").unwrap().unwrap();
    assert_eq!((kept.width, kept.height, kept.thumb.as_deref(), kept.preview_due), (Some(1920), Some(1080), Some("still"), false));
    f.store.large_send_add(&row("m2", "mp4", (None, None))).unwrap();
    assert!(f.store.large_send_preview("m2", (None, None), None).unwrap(), "a movie without one says so");
    assert!(!f.store.large_send_pending(DEV, "m2").unwrap().unwrap().preview_due);
    assert!(!f.store.large_send_preview("gone", (None, None), None).unwrap());
}

/// The app's list of the movies it cuts and ours are one: a pass waits for no other file.
#[test]
fn e16s9_the_app_cuts_the_movies_a_pass_waits_for() {
    let dart = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/src/core/providers/file_transfer_provider.dart")).unwrap();
    let list = dart.split("_videoExtensions = {").nth(1).and_then(|s| s.split('}').next()).expect("the app's list");
    let mut theirs: Vec<&str> = list.split(',').map(|e| e.trim().trim_matches('\'')).filter(|e| !e.is_empty()).collect();
    let mut ours = PREVIEWED.to_vec();
    theirs.sort_unstable();
    ours.sort_unstable();
    assert_eq!(ours, theirs);
}

/// Waiting is no try and no work: neither the quit question nor the card says otherwise.
#[test]
fn e16s9_a_waiting_send_spends_no_try() {
    let f = Fix::new();
    f.add("m1", ADA);
    let _guard = begin("m1", DEV, MAX_TRIES, true).unwrap();
    assert!(crate::node::large_send::is_working("m1") && sealing() == (1, 1, 0));
    assert!(crate::node::large_send::begin_wait("m1") && !crate::node::large_send::begin_wait("m1"), "counted once");
    assert!(!crate::node::large_send::is_working("m1") && is_running("m1"), "held, so no second pass");
    assert_eq!(sealing(), (0, 0, 1), "it is not being prepared, and a quit starts it over, last try or not");
    f.store.large_send_uncount(DEV, "m1").unwrap();
    f.store.large_send_uncount(DEV, "m1").unwrap();
    assert_eq!(f.store.large_sends().unwrap()[0].tries, 0);
    f.store.large_send_try(DEV, "m1", MAX_TRIES).unwrap();
    f.store.large_send_uncount("another device", "m1").unwrap();
    assert_eq!(f.store.large_sends().unwrap()[0].tries, 1);
}
