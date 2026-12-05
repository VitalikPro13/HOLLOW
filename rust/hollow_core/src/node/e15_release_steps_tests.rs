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
