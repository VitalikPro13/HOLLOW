// Hollow Share FFI: each function pushes a NodeCommand into the swarm loop and returns
// immediately, with results streaming back as Share* network events.

use flutter_rust_bridge::frb;

use crate::node;
use super::network::{get_node, get_runtime};

/// Pure helper: parse a hollow://share/... link into its root_hash + key.
/// No I/O, no network — safe to call from any thread.
#[frb]
pub fn share_decode_link(link: String) -> Result<ShareLinkInfo, String> {
    let info = node::share_handler::decode_link(&link)?;
    Ok(ShareLinkInfo {
        root_hash: info.root_hash_hex(),
        room_id: info.room_id(),
    })
}

pub struct ShareLinkInfo {
    pub root_hash: String,
    pub room_id: String,
}

/// A file name someone else chose, as the one inert path component a Save dialog
/// may suggest: the rule downloads already follow.
#[frb(sync)]
pub fn safe_save_name(raw: String) -> String {
    node::share_handler::safe_file_name(&raw)
}

/// Build a manifest from a local file, encrypt every chunk with a fresh
/// random key, persist the share row, write the encrypted stream to
/// `~/.hollow/shares/{root_hash}.{ext}`, join the swarm room, start seeding.
/// Emits NetworkEvent::ShareCreated on success or ShareFailed on error.
#[frb]
pub fn share_create_from_file(source_path: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    // Drop the mutex before the send: holding it across block_on(send) serializes
    // every other FFI call.
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareCreate { source_path }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Shares a chat file too big to send directly. A photo or video is shared
/// from a copy without its location and camera details (C-FILES-03); one that
/// cannot be cleaned is refused here, before anything is shared.
#[frb]
pub fn share_create_for_send(source_path: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let source_path = node::share_handler::cleaned_send_source(&source_path)?;
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareCreate { source_path }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Decode a share link, persist a placeholder row, join the swarm room, and
/// queue a manifest request. Emits NetworkEvent::ShareManifestReady when the
/// manifest arrives (or ShareFailed on error).
#[frb]
pub fn share_open_link(link: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareOpenLink { link, server_id: None, context_type: None }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Begin downloading after ShareManifestReady. `sequential` fetches chunks in order
/// instead of rarest-first, for progressive video streaming.
#[frb]
pub fn share_start_download(root_hash: String, save_dir: String, link: String, sequential: bool) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareStart { root_hash, save_dir, link, sequential }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Stop an in-flight download. Keeps the partial file + bitmap so the next
/// share_start_download resumes from where we left off.
#[frb]
pub fn share_cancel(root_hash: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareCancel { root_hash }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Toggle seeding for a completed share.
#[frb]
pub fn share_set_seeding(root_hash: String, seeding: bool) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareSetSeeding { root_hash, seeding }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Drop a share entry. If `delete_file = true`, also unlinks the on-disk file
/// (and any partial download).
#[frb]
pub fn share_remove(root_hash: String, delete_file: bool) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareRemove { root_hash, delete_file }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Start a hidden Share download from a raw root_hash and key, which is what a receiver
/// does when a FileHeader carries a ShareRef.
#[frb]
pub fn share_start_from_ref(root_hash: String, key_hex: String, save_dir: String, sequential: bool, server_id: Option<String>, context_type: Option<String>) -> Result<(), String> {
    let key_bytes = hex::decode(&key_hex)
        .map_err(|e| format!("Invalid key hex: {e}"))?;
    if key_bytes.len() != 32 {
        return Err(format!("Key must be 32 bytes, got {}", key_bytes.len()));
    }
    let mut root = [0u8; 32];
    let root_bytes = hex::decode(&root_hash)
        .map_err(|e| format!("Invalid root_hash hex: {e}"))?;
    if root_bytes.len() != 32 {
        return Err(format!("Root hash must be 32 bytes, got {}", root_bytes.len()));
    }
    root.copy_from_slice(&root_bytes);
    let mut key = [0u8; 32];
    key.copy_from_slice(&key_bytes);

    let link = node::share_handler::encode_link(&root, &key);
    let node_lock = get_node();
    let guard = node_lock.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareOpenLink { link: link.clone(), server_id, context_type }))
        .map_err(|e| format!("Failed to send open command: {e}"))?;
    Ok(())
}

/// Enumerate persisted shares. Result returned via NetworkEvent::ShareList.
#[frb]
pub fn share_list() -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::ShareList))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

/// Move a completed share-backed file out of the vault cache into the files directory
/// and enable seeding, behind the "Keep & Seed" action. Returns the new path.
#[frb]
pub fn share_keep_and_seed(root_hash: String) -> Result<String, String> {
    use crate::identity::data_dir;

    let new_path_str = {
        let store_lock = super::storage::get_store();
        let store_guard = store_lock.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let store = store_guard.as_ref().ok_or("Message store not open")?;

        let share = store.load_share(&root_hash)?
            .ok_or("Share not found")?;
        let old_path = share.disk_path
            .ok_or("Share has no disk_path. Is it still transferring?")?;

        let old = std::path::PathBuf::from(&old_path);
        if !old.exists() {
            return Err(format!("Source file does not exist: {old_path}"));
        }

        let files_dir = data_dir()
            .map_err(|e| format!("data_dir: {e}"))?
            .join("files");
        std::fs::create_dir_all(&files_dir)
            .map_err(|e| format!("create files dir: {e}"))?;

        let file_name = old.file_name()
            .ok_or("Invalid file path")?
            .to_string_lossy()
            .to_string();
        // The name is the sender's and files/ holds other attachments: a move
        // onto one would replace its bytes and retire its key (HOL-SEC-256).
        let new_path = node::share_handler::unique_final_path(&files_dir, &file_name);
        if new_path.exists() {
            return Err("No free file name to keep the share under".to_string());
        }

        // The card rows naming these bytes follow them, else they keep the old path.
        let same = |p: &str| std::fs::canonicalize(p).ok() == std::fs::canonicalize(&old).ok();
        let cards: Vec<(String, String)> = store.share_file_rows(&root_hash)?
            .into_iter()
            .filter(|(_, p)| same(p))
            .collect();

        // A move, not a copy: the at-rest uid lives in the header, so two copies
        // would share one key row and deleting either would orphan the other.
        crate::node::at_rest::rename(&old, &new_path)?;

        let result = new_path.to_string_lossy().to_string();
        if let Err(e) = store.keep_share_rows(&root_hash, &result, &cards) {
            // No row moved: the bytes go back where every row still points. A crash
            // between the rename and the commit is not reconciled: the rows keep the
            // old path (the card offers Download again) and the copy in files/ is orphaned.
            let _ = crate::node::at_rest::rename(&new_path, &old);
            return Err(e);
        }
        result
    };

    let node_lock = get_node();
    let guard = node_lock.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    if let Some(state) = guard.as_ref() {
        let rt = get_runtime();
        let _ = rt.block_on(state.cmd_tx.send(node::NodeCommand::ShareSetSeeding {
            root_hash,
            seeding: true,
        }));
    }

    Ok(new_path_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::at_rest;

    /// A share's file name is the sender's, so the file of a share kept out of
    /// the vault cache lands under its own name in files/, never onto an
    /// attachment already there (HOL-SEC-256).
    #[test]
    fn keep_and_seed_never_replaces_an_existing_file() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        let _s = crate::api::storage::store_test_lock();
        crate::api::storage::set_test_store(
            crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).expect("store"),
        );
        at_rest::reset_for_test();
        at_rest::init(&dir.path().join("messages.db").to_string_lossy(), &"7a".repeat(32)).expect("ring");

        let root = dir.path();
        let attachment = root.join("files").join("deadbeef.mp4");
        at_rest::write_all(&attachment, b"someone else's attachment").expect("attachment");
        let cached = root.join("vault_cache").join("deadbeef.mp4");
        at_rest::write_all(&cached, b"the share's bytes").expect("share file");
        let root_hash = "ab".repeat(32);
        {
            let store = crate::api::storage::get_store();
            let guard = store.lock().unwrap();
            guard.as_ref().unwrap().upsert_share(
                &root_hash, "deadbeef.mp4", "mp4", "video/mp4", 17, 1024, 1, "{}", &[7u8; 32],
                "hollow://share/x", "complete", false, Some(&cached.to_string_lossy()), None, 0,
                Some("server"), Some("channel"),
            ).expect("share row");
        }

        let kept = share_keep_and_seed(root_hash.clone()).expect("the share is kept");
        let kept = std::path::PathBuf::from(kept);
        let outcome = (
            at_rest::read_all(&attachment),
            at_rest::read_all(&kept),
            kept.parent().map(|p| p.to_path_buf()),
        );
        at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };

        assert_ne!(kept, attachment, "the kept share must not take the attachment's path");
        assert_eq!(outcome.0.as_deref(), Ok(&b"someone else's attachment"[..]), "the attachment's bytes never change");
        assert_eq!(outcome.1.as_deref(), Ok(&b"the share's bytes"[..]), "the kept file holds the share");
        assert_eq!(outcome.2.as_deref(), Some(root.join("files").as_path()), "kept in files/");
    }

    /// The card's own row follows the kept file: it never keeps naming the old cache
    /// path, which would lose its bytes and leave the moved copy to no row.
    #[test]
    fn keep_and_seed_moves_the_files_row_with_the_share() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        let _s = crate::api::storage::store_test_lock();
        crate::api::storage::set_test_store(
            crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).expect("store"),
        );
        at_rest::reset_for_test();
        at_rest::init(&dir.path().join("messages.db").to_string_lossy(), &"7c".repeat(32)).expect("ring");

        let cached = dir.path().join("vault_cache").join("Clip.mp4");
        at_rest::write_all(&cached, b"the share's bytes").expect("share file");
        let root_hash = "ef".repeat(32);
        let other = dir.path().join("vault_cache").join("Other.mp4");
        at_rest::write_all(&other, b"another share").expect("other file");
        {
            let store = crate::api::storage::get_store();
            let guard = store.lock().unwrap();
            let s = guard.as_ref().unwrap();
            s.upsert_share(
                &root_hash, "Clip.mp4", "mp4", "video/mp4", 17, 1024, 1, "{}", &[7u8; 32],
                "hollow://share/x", "complete", false, Some(&cached.to_string_lossy()), None, 0,
                Some("server"), Some("channel"),
            ).expect("share row");
            for (fid, root, path) in [
                ("card", root_hash.clone(), &cached),
                ("other", "12".repeat(32), &other),
                ("elsewhere", root_hash.clone(), &other),
            ] {
                s.insert_file_metadata(fid, "Clip.mp4", "mp4", "video/mp4", 17, 1, false, None, None, Some(fid),
                    "channel", "srv:ch", "them", false, 1, None, None, None).expect("row");
                s.set_file_share_ref(fid, &crate::node::ShareRef { root_hash: root, key: "cd".repeat(32) }).expect("ref");
                s.mark_file_complete(fid, &path.to_string_lossy()).expect("complete");
            }
        }

        let kept = share_keep_and_seed(root_hash).expect("the share is kept");
        let rows = {
            let store = crate::api::storage::get_store();
            let guard = store.lock().unwrap();
            let s = guard.as_ref().unwrap();
            (
                s.get_file_metadata("card").unwrap().unwrap(),
                s.get_file_metadata("other").unwrap().unwrap(),
                s.get_file_metadata("elsewhere").unwrap().unwrap(),
            )
        };
        at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };

        assert_eq!(rows.0.disk_path.as_deref(), Some(kept.as_str()), "the card names the kept file");
        assert!(rows.0.completed_at.is_some());
        assert_eq!(rows.1.disk_path.as_deref(), Some(&*other.to_string_lossy()), "another share's card is untouched");
        assert_eq!(rows.2.disk_path.as_deref(), Some(&*other.to_string_lossy()), "a card of the share naming other bytes is untouched");
    }

    /// A row change that fails part way moves nothing: the share and every card keep
    /// the old path, and the bytes are back there.
    #[test]
    fn keep_and_seed_that_fails_part_way_moves_nothing() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        let _s = crate::api::storage::store_test_lock();
        crate::api::storage::set_test_store(
            crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).expect("store"),
        );
        at_rest::reset_for_test();
        at_rest::init(&dir.path().join("messages.db").to_string_lossy(), &"7d".repeat(32)).expect("ring");

        let cached = dir.path().join("vault_cache").join("Clip.mp4");
        at_rest::write_all(&cached, b"the share's bytes").expect("share file");
        let root_hash = "e0".repeat(32);
        let old = cached.to_string_lossy().to_string();
        {
            let store = crate::api::storage::get_store();
            let guard = store.lock().unwrap();
            let s = guard.as_ref().unwrap();
            s.upsert_share(
                &root_hash, "Clip.mp4", "mp4", "video/mp4", 17, 1024, 1, "{}", &[7u8; 32],
                "hollow://share/x", "complete", false, Some(&old), None, 0,
                Some("server"), Some("channel"),
            ).expect("share row");
            for fid in ["card-a", "card-b"] {
                s.insert_file_metadata(fid, "Clip.mp4", "mp4", "video/mp4", 17, 1, false, None, None, Some(fid),
                    "channel", "srv:ch", "them", false, 1, None, None, None).expect("row");
                s.set_file_share_ref(fid, &crate::node::ShareRef { root_hash: root_hash.clone(), key: "cd".repeat(32) }).expect("ref");
                s.mark_file_complete(fid, &old).expect("complete");
            }
            s.conn_for_test().execute_batch(
                "CREATE TRIGGER stuck BEFORE UPDATE OF disk_path ON files WHEN OLD.file_id = 'card-b'
                 BEGIN SELECT RAISE(ABORT, 'database is busy'); END;",
            ).expect("trigger");
        }

        let kept = share_keep_and_seed(root_hash.clone());
        let after = {
            let store = crate::api::storage::get_store();
            let guard = store.lock().unwrap();
            let s = guard.as_ref().unwrap();
            let share = s.load_share(&root_hash).unwrap().unwrap();
            (
                share.disk_path,
                share.seeding,
                s.get_file_metadata("card-a").unwrap().unwrap().disk_path,
                s.get_file_metadata("card-b").unwrap().unwrap().disk_path,
            )
        };
        let bytes = at_rest::read_all(&cached);
        let files_left = std::fs::read_dir(dir.path().join("files")).map(|d| d.count()).unwrap_or(0);
        at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };

        assert!(kept.is_err(), "the keep reports the failure");
        assert_eq!(after.0.as_deref(), Some(old.as_str()), "the share moved while a card did not");
        assert!(!after.1, "the share seeds from a keep that failed");
        assert_eq!(after.2.as_deref(), Some(old.as_str()), "a card moved while another did not");
        assert_eq!(after.3.as_deref(), Some(old.as_str()));
        assert_eq!(bytes.as_deref(), Ok(&b"the share's bytes"[..]), "the bytes are back where the rows point");
        assert_eq!(files_left, 0, "no copy is left in files/");
    }

    /// With every collision name taken the keep is refused, never landed on one.
    #[test]
    fn keep_and_seed_refuses_when_no_free_name_is_left() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        let _s = crate::api::storage::store_test_lock();
        crate::api::storage::set_test_store(
            crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).expect("store"),
        );
        at_rest::reset_for_test();
        at_rest::init(&dir.path().join("messages.db").to_string_lossy(), &"7b".repeat(32)).expect("ring");

        let files = dir.path().join("files");
        std::fs::create_dir_all(&files).expect("files");
        std::fs::write(files.join("x.mp4"), b"taken").expect("taken");
        for i in 1..1000 {
            std::fs::write(files.join(format!("x ({i}).mp4")), b"taken").expect("taken");
        }
        let cached = dir.path().join("vault_cache").join("x.mp4");
        at_rest::write_all(&cached, b"the share's bytes").expect("share file");
        let root_hash = "cd".repeat(32);
        {
            let store = crate::api::storage::get_store();
            let guard = store.lock().unwrap();
            guard.as_ref().unwrap().upsert_share(
                &root_hash, "x.mp4", "mp4", "video/mp4", 17, 1024, 1, "{}", &[7u8; 32],
                "hollow://share/x", "complete", false, Some(&cached.to_string_lossy()), None, 0,
                Some("server"), Some("channel"),
            ).expect("share row");
        }

        let kept = share_keep_and_seed(root_hash);
        let last = std::fs::read(files.join("x (999).mp4"));
        let still_cached = cached.exists();
        at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };

        assert!(kept.is_err(), "no free name: the keep is refused, got {kept:?}");
        assert_eq!(last.as_deref().ok(), Some(&b"taken"[..]), "no taken name is replaced");
        assert!(still_cached, "the share stays where it was");
    }
}
