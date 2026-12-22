//! Local user block list (MASTER-keyed), enforced at ingest.
//!
//! Process-global mirror of the SQLCipher `blocked_peers` table so the DM,
//! friend-request and call hot paths do a lock-read instead of a DB open.
//! Blocking is receiver-side: the traffic still arrives, and these checks drop
//! it before store and emit. Always ask `is_blocked(sender_device_id)`, which
//! collapses device to master, so a block survives a move to a second device.

use std::collections::HashSet;
use std::sync::{OnceLock, PoisonError, RwLock, RwLockWriteGuard};

static BLOCKED: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();

fn blocked() -> &'static RwLock<HashSet<String>> {
    BLOCKED.get_or_init(|| RwLock::new(HashSet::new()))
}

/// A poisoned set still holds whole entries, so it stays in force: giving up on it would
/// let every blocked person through.
fn set_mut() -> RwLockWriteGuard<'static, HashSet<String>> {
    blocked().write().unwrap_or_else(PoisonError::into_inner)
}

/// What the store says of the block list.
pub(crate) struct StoredBlocks {
    pub(crate) blocked: Vec<String>,
    /// Masters a block of whom was ever lifted; one blocked again is in both lists.
    pub(crate) lifted: Vec<String>,
}

/// Bring the set to what the store says: its blocks in, the blocks it lifted out. A push
/// process (the iOS extension above all) lives across many wakes and never hears the
/// app's unblock, so a block it once warmed would refuse that friend's wakes for good.
///
/// `read` runs under the set's lock. A block is stored before [`block`] sets it here, so
/// a reading taken outside could be older than a block already set, and lift it.
pub(crate) fn warm(read: impl FnOnce() -> Option<StoredBlocks>) {
    let mut set = set_mut();
    let Some(stored) = read() else { return };
    for m in &stored.lifted {
        set.remove(m);
    }
    set.extend(stored.blocked);
}

pub(crate) fn block(master_peer_id: &str) {
    set_mut().insert(master_peer_id.to_string());
}

pub(crate) fn unblock(master_peer_id: &str) {
    set_mut().remove(master_peer_id);
}

/// Set one master to what the store says now, and return it. For a change applied after an
/// await: the user may have blocked or unblocked the same person here in between, and the
/// store holds the newest word. `read` runs under the set's lock, as in [`warm`]; a store
/// that will not read changes nothing.
pub(crate) fn settle(master_peer_id: &str, read: impl FnOnce() -> Option<bool>) -> Option<bool> {
    let mut set = set_mut();
    let blocked = read()?;
    if blocked {
        set.insert(master_peer_id.to_string());
    } else {
        set.remove(master_peer_id);
    }
    Some(blocked)
}

/// True iff this peer (device OR master id) resolves to a blocked master.
pub(crate) fn is_blocked(peer_id: &str) -> bool {
    let master = super::resolver::resolve(peer_id);
    blocked().read().unwrap_or_else(PoisonError::into_inner).contains(&master)
}

#[cfg(test)]
pub(crate) fn clear_for_test() {
    set_mut().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// lg-push35: a block made while a warm runs stays in force. The person was blocked
    /// and unblocked before, so the store names a lifting the warm would apply. The warm
    /// must read the store only once the list is its own: the pause gives a warm that
    /// reads first the time to read the old rows, and changes nothing for one that does not.
    #[test]
    fn a_block_made_while_a_warm_runs_stays_in_force() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("messages.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let friend = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[199; 32]).peer_id();
        store.block_peer(&friend).unwrap();
        store.unblock_peer(&friend).unwrap();

        // `api::storage::block_peer`: the row first, then the list.
        let mut list = set_mut();
        let (ready, started) = std::sync::mpsc::channel();
        let warm = std::thread::spawn(move || {
            let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
            ready.send(()).unwrap();
            crate::node::resolver::warm_from_store(&store);
        });
        started.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        store.block_peer(&friend).unwrap();
        list.insert(friend.clone());
        drop(list);
        warm.join().unwrap();

        let refused = is_blocked(&friend);
        clear_for_test();
        crate::node::resolver::clear_all();
        assert!(refused, "a warm that read the store before the block took the block back out");
    }

    /// lg-push35: our other device's unblock reaches the list after an await. A block the
    /// user made here in that gap is the newest word and stays.
    #[test]
    fn a_sibling_unblock_applied_late_never_lifts_a_newer_local_block() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("messages.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        let key = |n: u8| crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[n; 32]).peer_id();
        let (me, friend) = (key(200), key(201));
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        store.block_peer_at(&friend, 10).unwrap();
        block(&friend);

        let lifted = [crate::node::types::BlockEntry { peer_id: friend.clone(), blocked: false, at: 20 }];
        let changed = crate::node::social::take_sibling_blocks(&lifted, i64::MAX, &me, &path, &pass);
        assert_eq!(changed, [(friend.clone(), false)]);
        let settled = || crate::node::social::settle_block(&friend, false, &path, &pass);

        // `api::storage::block_peer` in the gap: the row, then the list.
        store.block_peer(&friend).unwrap();
        block(&friend);
        assert!(settled());
        assert!(is_blocked(&friend), "a late unblock lifted the block made after it");

        store.unblock_peer(&friend).unwrap();
        assert!(!settled());
        assert!(!is_blocked(&friend), "an unblock our other device made did not reach the list");
        clear_for_test();
        crate::node::resolver::clear_all();
    }

    #[test]
    fn a_read_that_panics_leaves_every_block_in_force() {
        let _g = crate::node::resolver::test_lock();
        clear_for_test();
        block("a-blocked-person");
        let read = std::panic::catch_unwind(|| warm(|| panic!("the store read failed")));
        assert!(read.is_err() && is_blocked("a-blocked-person"), "a failed warm let a blocked person through");
        block("another");
        assert!(is_blocked("another"));
        clear_for_test();
    }
}
