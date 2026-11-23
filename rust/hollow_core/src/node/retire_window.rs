//! The post window a retire writes (DEVICE_PROOF_DESIGN section 13, AR-41): in every
//! server, the later of the newest date the retired device proved there and the removal
//! time, as a lost removal writes T. No history mark proves a remover holds every row
//! (AR-39 marks record what a device vouches for), and a window below a post the remover
//! lacks would refuse that post to every member who lacks it too.

use crate::storage::MessageStore;

/// The `posts_until_ms` a retire of `device` (a device of `master`) removed at
/// `removed_ms` writes in `server_id`. No store reads as no post held.
pub(crate) fn retire_window(store: Option<&MessageStore>, server_id: &str, master: &str, device: &str, removed_ms: i64) -> i64 {
    // The newest post alone (the precise window) needs a positive per-channel
    // completeness record; the absence of a mark is not one.
    let newest = store.and_then(|s| s.newest_post_of_device(server_id, master, device));
    newest.map_or(removed_ms, |n| n.max(removed_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "ar41srv-0000";
    const ME: &str = "member-m";

    fn store(tmp: &std::path::Path) -> MessageStore {
        let db = tmp.join("ar41.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        MessageStore::open(&db, &pass).unwrap()
    }

    fn general() -> String {
        format!("{}-general", &SID[..8])
    }

    fn post(store: &MessageStore, mid: &str, ts: i64, by: Option<&str>) {
        store.insert_channel_message(SID, &general(), ME, "hello", false, ts, None, None, Some(mid), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        if let Some(device) = by {
            store.set_channel_post_proof(mid, &crate::crdt::operations::DevProof { device: device.into(), sig: "s".into() }).unwrap();
        }
    }

    #[test]
    fn a_retire_writes_the_later_of_the_newest_post_and_the_removal_time() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let st = store(tmp.path());
        assert_eq!(retire_window(Some(&st), SID, ME, "dev-1", 9_000), 9_000, "nothing proven here: the removal time");
        assert_eq!(retire_window(None, SID, ME, "dev-1", 9_000), 9_000, "no store: the removal time");
        post(&st, "m1", 3_000, Some("dev-1"));
        assert_eq!(retire_window(Some(&st), SID, ME, "dev-1", 9_000), 9_000, "a post before the removal: the removal time");
        post(&st, "m2", 12_000, Some("dev-1"));
        assert_eq!(retire_window(Some(&st), SID, ME, "dev-1", 9_000), 12_000, "a post dated past the removal keeps its date");
        post(&st, "m3", 15_000, Some("dev-2"));
        assert_eq!(retire_window(Some(&st), SID, ME, "dev-1", 9_000), 12_000, "only the retired device's posts count");
    }

    /// REVIEW (AR-41 finding 1): a member back from away holds rows and no mark, yet lacks
    /// the retired device's post a partial catch-up never carried; its retire must cover it.
    #[test]
    fn a_returning_member_missing_rows_writes_the_removal_time() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let st = store(tmp.path());
        post(&st, "m1", 3_000, None);
        st.note_top_page(SID, &general(), true, false, Some((3_000, "m1"))).unwrap();
        assert_eq!(st.channel_held_from(SID, &general()), None, "precondition: no mark says a row is missing");
        let w = retire_window(Some(&st), SID, ME, "dev-1", 9_000);
        assert!(w >= 6_000, "the window covers the post dated 6_000 we lack; got {w}");
        assert_eq!(w, 9_000);
    }
}
