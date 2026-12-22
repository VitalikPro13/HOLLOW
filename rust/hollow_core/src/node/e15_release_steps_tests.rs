//! T8 follow-up (HISTORY_SYNC_PLAN §9): a big prune or clear gives its pages back in
//! bounded steps, so another connection's write lands meanwhile.

use crate::storage::MessageStore;

/// 100k rows spread over 60 days in a database made INCREMENTAL as a started device's is,
/// `what` taking most of them on its own thread while another connection (as the node's
/// pool and the push fetch open it, `busy_timeout` 4 s) writes: every write lands, some
/// between two steps of the page release, and none waits for the whole release.
fn writes_land_during(what: fn(&MessageStore, i64) -> u64) {
    const DAY: i64 = 86_400_000;
    const ROWS: i64 = 100_000;
    let dir = crate::test_tmp::tempdir().expect("tmp");
    let path = dir.path().join("big.db").to_str().unwrap().to_string();
    let pass = "cd".repeat(32);
    let now = crate::node::types::now_ms();
    {
        let s = MessageStore::open(&path, &pass).expect("store");
        let filler = "x".repeat(400);
        s.conn_for_test()
            .execute(
                "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id)
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 - 1)
                 SELECT 'srv', 'ch', 'alice', ?2 || i, 0, ?3 + i * ?4, 'big-' || i FROM n",
                rusqlite::params![ROWS, filler, now - 60 * DAY, 60 * DAY / ROWS],
            )
            .expect("seed");
    }
    MessageStore::migrate_auto_vacuum_once(&path, &pass).expect("auto_vacuum");
    let store = MessageStore::open(&path, &pass).expect("store");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let taking = {
        let done = done.clone();
        std::thread::spawn(move || {
            let taken = what(&store, now);
            let left: i64 = store.conn_for_test().query_row("PRAGMA freelist_count", [], |r| r.get(0)).unwrap();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            (taken, left)
        })
    };
    let writer = MessageStore::open(&path, &pass).expect("writer");
    let (mut writes, mut failed, mut longest) = (0u32, Vec::new(), std::time::Duration::ZERO);
    // Free pages as each landed write saw them: a write between two steps of the release
    // sees fewer than the write before it, and still some.
    let (mut last_free, mut mid_release) = (0i64, 0u32);
    while !done.load(std::sync::atomic::Ordering::SeqCst) {
        let started = std::time::Instant::now();
        match writer.conn_for_test().execute("INSERT OR REPLACE INTO app_settings (key, value) VALUES ('a2-probe', ?1)", [writes.to_string()]) {
            Ok(_) => writes += 1,
            Err(e) => failed.push(e.to_string()),
        }
        longest = longest.max(started.elapsed());
        let free: i64 = writer.conn_for_test().query_row("PRAGMA freelist_count", [], |r| r.get(0)).unwrap_or(0);
        if free > 0 && free <= last_free - 32 {
            mid_release += 1;
        }
        last_free = free;
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let (taken, left) = taking.join().expect("the taking thread");
    assert!(taken > 80_000, "precondition: a big removal ({taken} rows)");
    assert_eq!(left, 0, "free pages were left behind");
    assert!(failed.is_empty(), "{} writes failed meanwhile: {:?}", failed.len(), failed.first());
    assert!(writes > 0, "no write landed meanwhile");
    assert!(mid_release > 0, "no write landed while the pages went back: the lock was held for the whole release");
    assert!(longest < std::time::Duration::from_millis(1_500), "a write waited {longest:?} for the lock");
}

/// T8 follow-up: the window prune of 100k rows frees its pages in bounded steps.
#[test]
fn a_write_lands_while_a_100k_prune_frees_its_pages() {
    writes_land_during(|store, now| {
        store.set_history_window(Some(7), now).expect("narrow to a week");
        store.prune_below_window_at(now, now).expect("prune").messages
    });
}

/// The clear's finish has the same release, and the same steps.
#[test]
fn a_write_lands_while_a_100k_clear_frees_its_pages() {
    writes_land_during(|store, now| store.clear_channel_history(now).expect("clear").messages);
}

/// Every step but the last is followed by a pause longer than SQLite's busy handler ever
/// sleeps between tries (100 ms), so a waiting writer always gets in, however fast the
/// steps run.
#[test]
fn every_step_of_the_release_is_followed_by_a_writers_pause() {
    let dir = crate::test_tmp::tempdir().expect("tmp");
    let path = dir.path().join("paced.db").to_str().unwrap().to_string();
    let pass = "ef".repeat(32);
    {
        let s = MessageStore::open(&path, &pass).expect("store");
        s.conn_for_test()
            .execute(
                "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id)
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 19999)
                 SELECT 'srv', 'ch', 'alice', ?1 || i, 0, i, 'paced-' || i FROM n",
                ["y".repeat(400)],
            )
            .expect("seed");
    }
    MessageStore::migrate_auto_vacuum_once(&path, &pass).expect("auto_vacuum");
    let store = MessageStore::open(&path, &pass).expect("store");
    store.conn_for_test().execute("DELETE FROM channel_messages", []).expect("delete");
    let free = |s: &MessageStore| s.conn_for_test().query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0)).unwrap();
    assert!(free(&store) > 1_000, "precondition: many free pages");
    let mut pauses = Vec::new();
    crate::storage::messages::release_free_pages_paced(store.conn_for_test(), &mut |d| pauses.push(d));
    assert_eq!(free(&store), 0, "pages were left behind");
    assert!(!pauses.is_empty(), "the release ran as one step");
    assert!(pauses.iter().all(|d| *d > std::time::Duration::from_millis(100)), "a pause a waiting writer can miss: {pauses:?}");
}

/// A slow device takes smaller steps: one that held the lock too long halves the next,
/// a quick one doubles it, within bounds.
#[test]
fn a_step_that_held_the_lock_too_long_halves_the_next() {
    use crate::storage::messages::next_free_step;
    use std::time::Duration;
    assert_eq!(next_free_step(1_024, Duration::from_millis(400)), 512);
    assert_eq!(next_free_step(16, Duration::from_secs(2)), 16, "never below 16 pages");
    assert_eq!(next_free_step(64, Duration::from_millis(5)), 128);
    assert_eq!(next_free_step(16_384, Duration::from_millis(1)), 16_384, "never above 16,384 pages");
    assert_eq!(next_free_step(300, Duration::from_millis(100)), 300, "a step near the target keeps its size");
}

/// R-REL-1: a clear from Settings gives its pages back without the app's store lock held
/// across the steps and their pauses: a read of the open chat or a list through that lock
/// gets in between two steps, never only after the whole release.
#[test]
fn the_apps_store_is_free_between_two_steps_of_a_clears_release() {
    let _g = crate::node::resolver::test_lock();
    let _s = crate::api::storage::store_test_lock();
    let tmp = crate::test_tmp::tempdir().expect("tmp");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // SAFETY: serialized by the locks above.
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", &data) };
    let path = data.join("messages.db").to_str().unwrap().to_string();
    let pass = "ab".repeat(32);
    {
        let s = MessageStore::open(&path, &pass).expect("store");
        s.conn_for_test()
            .execute(
                "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id)
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 19999)
                 SELECT 'srv', 'ch', 'alice', ?1 || i, 0, 1000 + i, 'ffi-' || i FROM n",
                ["z".repeat(400)],
            )
            .expect("seed");
    }
    MessageStore::migrate_auto_vacuum_once(&path, &pass).expect("auto_vacuum");
    crate::api::storage::set_test_store(MessageStore::open(&path, &pass).expect("store"));
    let free = |s: &MessageStore| s.conn_for_test().query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0)).unwrap();
    let store = crate::api::storage::get_store();
    let clearing = std::thread::spawn(|| crate::api::storage::clear_server_messages(None).map(|c| c.messages));
    let mut between = 0u32;
    while !clearing.is_finished() {
        if store.lock().unwrap().as_ref().is_some_and(|ms| free(ms) > 0) {
            between += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let cleared = clearing.join().expect("the clearing thread");
    let left = store.lock().unwrap().take().map(|ms| free(&ms));
    unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    assert_eq!(cleared, Ok(20_000), "precondition: the clear took every row");
    assert_eq!(left, Some(0), "free pages were left behind");
    assert!(between > 0, "no read through the app's store got in while the pages went back: its lock was held for the whole release");
}

/// A start paces a cut-short clear's release only while something else may write: the
/// app's own store once Dart opened it, or a phone's push process; else one statement.
#[test]
fn a_start_paces_the_release_only_while_something_else_may_write() {
    let _s = crate::api::storage::store_test_lock();
    let phone = cfg!(any(target_os = "ios", target_os = "android"));
    assert_eq!(crate::api::storage::others_write_at_start(), phone, "with the app's store closed");
    crate::api::storage::set_test_store(MessageStore::open(":memory:", &"ab".repeat(32)).expect("store"));
    let open = crate::api::storage::others_write_at_start();
    crate::api::storage::get_store().lock().unwrap().take();
    assert!(open, "the app's open store may write meanwhile");
}

/// `rows` channel rows a second apart from `t0`, in a database made INCREMENTAL.
fn seeded_store(path: &str, rows: i64, t0: i64) -> MessageStore {
    let pass = "9a".repeat(32);
    {
        let s = MessageStore::open(path, &pass).expect("store");
        s.conn_for_test()
            .execute(
                "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id)
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 - 1)
                 SELECT 'srv', 'ch', 'alice', ?2 || i, 0, ?3 + i * 1000, 'turn-' || i FROM n",
                rusqlite::params![rows, "w".repeat(400), t0],
            )
            .expect("seed");
    }
    MessageStore::migrate_auto_vacuum_once(path, &pass).expect("auto_vacuum");
    MessageStore::open(path, &pass).expect("store")
}

/// The rows left at each writers' pause of `run`, and the pause.
type Turns = Vec<(i64, std::time::Duration)>;

fn turns_of(store: &MessageStore, run: impl FnOnce(&mut dyn FnMut(std::time::Duration)) -> u64) -> (u64, Turns) {
    let rows = |s: &MessageStore| s.conn_for_test().query_row("SELECT COUNT(*) FROM channel_messages", [], |r| r.get::<_, i64>(0)).unwrap();
    let mut turns = Vec::new();
    let taken = run(&mut |d| turns.push((rows(store), d)));
    (taken, turns)
}

/// The batches paused while rows remained, each pause lets a waiting writer in (longer
/// than the busy handler's 100 ms sleep), and every pause sits between two batches. How
/// long a turn holds the lock is `LockTurns`' to bound (its own test); the wall time
/// between two pauses is not that hold on a loaded machine (a starved thread, a slow
/// checkpoint), so it is no bound here, and `writes_land_during` measures what a writer
/// waits.
fn assert_paced(taken: u64, total: i64, turns: &Turns) {
    assert_eq!(taken, total as u64, "precondition: every row went");
    assert!(turns.iter().any(|t| t.0 > 0), "the batches ran back to back: a writer waiting in its busy handler missed every gap ({turns:?})");
    assert!(turns.iter().all(|t| t.1 > std::time::Duration::from_millis(100)), "a pause a waiting writer can miss: {turns:?}");
    assert!(turns.windows(2).all(|w| w[1].0 <= w[0].0) && turns[0].0 < total, "a pause before any row went: {turns:?}");
}

/// p152-clear: a big clear's batches leave the write lock to other connections a turn at
/// a time. Back to back, a writer sleeping in its busy handler missed every gap between
/// two batches and waited for the whole clear (CI under coverage: 2.9 s, and "database
/// is locked" past its 4 s timeout).
#[test]
fn a_clears_batches_take_turns_with_other_writers() {
    const ROWS: i64 = 60_000;
    let dir = crate::test_tmp::tempdir().expect("tmp");
    let path = dir.path().join("turns.db").to_str().unwrap().to_string();
    let store = seeded_store(&path, ROWS, 1_000);
    store.mark_cleared_history(None, &[], 10_000_000_000).expect("mark");
    let (taken, turns) = turns_of(&store, |pause| store.finish_cleared_history_paced(pause).expect("finish").messages);
    assert_paced(taken, ROWS, &turns);
}

/// p152-clear: the window prune's batches take the same turns, across its channels.
#[test]
fn a_prunes_batches_take_turns_with_other_writers() {
    const ROWS: i64 = 100_000;
    let now = crate::node::types::now_ms();
    let dir = crate::test_tmp::tempdir().expect("tmp");
    let path = dir.path().join("turns.db").to_str().unwrap().to_string();
    let store = seeded_store(&path, ROWS, now - 60 * 86_400_000);
    store.set_history_window(Some(7), now).expect("narrow to a week");
    let (taken, turns) = turns_of(&store, |pause| store.prune_below_window_paced(now, now, pause).expect("prune").messages);
    assert_paced(taken, ROWS, &turns);
}

/// A batch that held the lock too long halves the next, a quick one doubles it, within
/// 128 and 2,000 rows; the writers' pause comes due once the batches since the last one
/// held the lock 150 ms in all.
#[test]
fn a_clears_batches_size_and_pace_to_the_lock_they_hold() {
    use crate::storage::messages::{clear_batch_after, LockTurns};
    use std::time::Duration;
    assert_eq!(clear_batch_after(2_000, Duration::from_millis(400)), 1_000);
    assert_eq!(clear_batch_after(128, Duration::from_secs(2)), 128, "never below 128 rows");
    assert_eq!(clear_batch_after(500, Duration::from_millis(5)), 1_000);
    assert_eq!(clear_batch_after(2_000, Duration::from_millis(1)), 2_000, "never above 2,000 rows");
    let mut turns = LockTurns::new();
    turns.charge(Duration::from_millis(149));
    assert!(!turns.pause_due(), "a pause before the turn was used");
    turns.charge(Duration::from_millis(1));
    assert!(turns.pause_due(), "no pause once the turn was used");
    assert!(!turns.pause_due(), "the pause starts a new turn");
}

/// p152-clear: a clear from Settings deletes its rows without the app's store lock held
/// across the batches and the writers' pauses: a read through that lock gets in while
/// some rows are gone and some are not.
#[test]
fn the_apps_store_is_free_between_two_batches_of_a_clear() {
    const ROWS: i64 = 40_000;
    let _g = crate::node::resolver::test_lock();
    let _s = crate::api::storage::store_test_lock();
    let tmp = crate::test_tmp::tempdir().expect("tmp");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // SAFETY: serialized by the locks above.
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", &data) };
    let path = data.join("messages.db").to_str().unwrap().to_string();
    crate::api::storage::set_test_store(seeded_store(&path, ROWS, 1_000));
    let rows = |s: &MessageStore| s.conn_for_test().query_row("SELECT COUNT(*) FROM channel_messages", [], |r| r.get::<_, i64>(0)).unwrap();
    let store = crate::api::storage::get_store();
    let clearing = std::thread::spawn(|| crate::api::storage::clear_server_messages(None).map(|c| c.messages));
    let mut midway = 0u32;
    while !clearing.is_finished() {
        if store.lock().unwrap().as_ref().is_some_and(|ms| (1..ROWS).contains(&rows(ms))) {
            midway += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let cleared = clearing.join().expect("the clearing thread");
    let left = store.lock().unwrap().take().map(|ms| rows(&ms));
    unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    assert_eq!(cleared, Ok(ROWS as u64), "precondition: the clear took every row");
    assert_eq!(left, Some(0), "rows were left behind");
    assert!(midway > 0, "no read through the app's store got in between two batches: its lock was held for the whole clear");
}


/// p152-clear review: one keep pass (each server's retention, then the window) takes the
/// write lock in ONE set of turns. A turn per prune let many small servers, each under
/// the 150 ms budget, run back to back with no writers' pause between them; here the
/// servers before have used 149 ms of the turn, and a pause comes due within the pass.
#[test]
fn a_keep_pass_takes_its_turns_across_servers() {
    const SERVERS: usize = 4;
    let dir = crate::test_tmp::tempdir().expect("tmp");
    let path = dir.path().join("keep.db").to_str().unwrap().to_string();
    let pass = "7b".repeat(32);
    let now = crate::node::types::now_ms();
    crate::storage::messages::trust_clock_for_test(now);
    let servers: Vec<(String, Option<(i64, u32)>)> = (0..SERVERS).map(|i| (format!("keep{i}"), Some((0, 30)))).collect();
    {
        let s = MessageStore::open(&path, &pass).expect("store");
        for (sid, _) in &servers {
            s.note_retention_seen(sid, now).expect("first sight");
            s.conn_for_test()
                .execute(
                    "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id)
                     WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 49)
                     SELECT ?1, ?1 || '-ch', 'alice', 'old ' || i, 0, ?2 + i, ?1 || '-m' || i FROM n",
                    rusqlite::params![sid, now - 60 * 86_400_000],
                )
                .expect("seed");
        }
    }
    let mut pauses = Vec::new();
    let mut record = |d: std::time::Duration| pauses.push(d);
    let mut turns = crate::storage::messages::PacedTurns::new(&mut record);
    turns.charge(std::time::Duration::from_millis(149));
    let channels = crate::node::sync_handler::keep_prune_once_in(&servers, &path, &pass, &mut turns);
    let left: i64 = MessageStore::open(&path, &pass)
        .expect("store")
        .conn_for_test()
        .query_row("SELECT COUNT(*) FROM channel_messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!((channels.len(), left), (SERVERS, 0), "precondition: every server's retention took its rows");
    assert!(!pauses.is_empty(), "the pass's prunes each took a fresh turn: no writers' pause came due across them");
    assert!(pauses.iter().all(|d| *d > std::time::Duration::from_millis(100)), "a pause a waiting writer can miss: {pauses:?}");
}

/// p152-clear review: two Settings clears at once run one after the other, so each
/// reports the rows it took (the first all of them, the second none), never a share of
/// interleaved batches.
#[test]
fn two_settings_clears_at_once_each_report_what_they_took() {
    const ROWS: i64 = 40_000;
    let _g = crate::node::resolver::test_lock();
    let _s = crate::api::storage::store_test_lock();
    let tmp = crate::test_tmp::tempdir().expect("tmp");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // SAFETY: serialized by the locks above.
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", &data) };
    let path = data.join("messages.db").to_str().unwrap().to_string();
    crate::api::storage::set_test_store(seeded_store(&path, ROWS, 1_000));
    let clear = || std::thread::spawn(|| crate::api::storage::clear_server_messages(None).map(|c| c.messages));
    let (a, b) = (clear(), clear());
    let mut took = [a.join().expect("first clear"), b.join().expect("second clear")];
    crate::api::storage::get_store().lock().unwrap().take();
    unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    took.sort();
    assert_eq!(took, [Ok(0), Ok(ROWS as u64)], "the two clears interleaved their batches");
}
