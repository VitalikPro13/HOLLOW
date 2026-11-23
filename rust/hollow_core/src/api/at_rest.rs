//! Dart's only way to touch a content file under the data root (issue 78).
//!
//! Reads and exports accept a source outside the data root and pass it through,
//! so Dart has one primitive; anything that WRITES or hands out a URL refuses a
//! path outside it.

use flutter_rust_bridge::frb;

use crate::node::{at_rest, at_rest_server};

/// Progress of the one-per-boot sweep that protects files an older version left
/// in plaintext.
pub struct AtRestStatus {
    pub total: u32,
    pub done: u32,
    pub failed: u32,
    pub running: bool,
}

#[frb(ignore)]
const OUTSIDE_ROOT: &str = "Path is outside the Hollow data folder";

/// Resolve `path` and prove it lands under the data root, walking up to the deepest
/// ancestor that EXISTS: neither the file nor its folders need exist yet, and a raw
/// path never matches a canonical root on Windows, where canonicalize adds a prefix.
#[frb(ignore)]
fn under_data_root(path: &str) -> Result<std::path::PathBuf, String> {
    let root = crate::identity::data_dir()?;
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let p = std::path::PathBuf::from(path);

    let mut anchor = p.as_path();
    while !anchor.exists() {
        // `file_name` is None for `..`, a root and a prefix, so no component below
        // the anchor can climb out.
        if anchor.file_name().is_none() {
            return Err(OUTSIDE_ROOT.to_string());
        }
        let Some(parent) = anchor.parent() else {
            return Err(OUTSIDE_ROOT.to_string());
        };
        anchor = parent;
    }
    let anchor = std::fs::canonicalize(anchor).map_err(|e| format!("Failed to resolve path: {e}"))?;
    if !anchor.starts_with(&root) {
        return Err(OUTSIDE_ROOT.to_string());
    }
    Ok(p)
}

#[frb]
pub fn read_at_rest(path: String) -> Result<Vec<u8>, String> {
    at_rest::read_all(std::path::Path::new(&path))
}

#[frb(ignore)]
pub(crate) const IMAGE_REFUSED: &str = "Hollow can't show this image";
/// What [`read_at_rest_image`] fails with while the check waits for a slot; Dart
/// matches it (`AtRest.readImage`) and tries again instead of showing a refusal.
#[frb(ignore)]
pub(crate) const IMAGE_NOT_YET: &str = "Hollow is still checking this image";

/// An image file's bytes for Flutter's decoder, only once they fully decode in pure
/// Rust (AR-28): a peer's file can carry any bytes behind an image header, and the
/// native codecs paint it with no tap. Errs with [`IMAGE_REFUSED`] otherwise.
#[frb]
pub fn read_at_rest_image(path: String) -> Result<Vec<u8>, String> {
    let p = std::path::Path::new(&path);
    let bytes = at_rest::read_all(p)?;
    crate::node::media_budget::note_view(p);
    image_shown(bytes)
}

/// `bytes` once the image check passed them, else the error Dart shows or waits on.
#[frb(ignore)]
pub(crate) fn image_shown(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    use crate::node::image_gate::{judge_for_ffi, Verdict};
    match judge_for_ffi(&bytes) {
        Verdict::Pass => Ok(bytes),
        Verdict::Refused => Err(IMAGE_REFUSED.to_string()),
        Verdict::NotYet => Err(IMAGE_NOT_YET.to_string()),
    }
}

#[frb]
pub fn read_at_rest_range(path: String, offset: u64, len: u32) -> Result<Vec<u8>, String> {
    at_rest::read_range(std::path::Path::new(&path), offset, len as usize)
}

#[frb]
pub fn write_at_rest(path: String, bytes: Vec<u8>) -> Result<(), String> {
    let p = under_data_root(&path)?;
    at_rest::write_all(&p, &bytes)
}

#[frb]
pub fn remove_at_rest(path: String) -> Result<(), String> {
    let p = under_data_root(&path)?;
    at_rest::remove(&p)
}

#[frb]
pub fn export_at_rest(src_path: String, dest_path: String) -> Result<u64, String> {
    crate::node::media_budget::note_view(std::path::Path::new(&src_path));
    at_rest::export_to(
        std::path::Path::new(&src_path),
        std::path::Path::new(&dest_path),
    )
}

#[frb]
pub fn at_rest_plaintext_len(path: String) -> Result<u64, String> {
    at_rest::plaintext_len(std::path::Path::new(&path))
}

/// A media player or viewer holds `path` (`held = false` lets it go), so the media
/// budget leaves it alone. Refresh every minute while held; a hold lapses three minutes
/// after its last refresh.
#[frb]
pub fn hold_media(path: String, held: bool) {
    crate::node::media_budget::hold(std::path::Path::new(&path), held);
}

#[frb]
pub fn at_rest_media_url(path: String) -> Result<String, String> {
    let p = under_data_root(&path)?;
    crate::node::media_budget::note_view(&p);
    at_rest_server::media_url(&p)
}

/// What [`node_stream_url`] fails with; Dart matches these.
#[frb(ignore)]
pub(crate) const NODE_STREAM_NOT_A_NODE: &str = "not from a node";
#[frb(ignore)]
pub(crate) const NODE_STREAM_NOT_YET: &str = "not yet";
#[frb(ignore)]
pub(crate) const NODE_STREAM_COMPLETE: &str = "complete";

/// A loopback URL that plays a node-backed DM video while its chunks arrive (storage nodes,
/// S6). Play is a tap, so this starts (or joins) an EXPLICIT fill, which then runs to
/// completion while the app is open. The URL comes back only once the first and last chunks
/// are here (a player's first reads), within `READY_WAIT`; else [`NODE_STREAM_NOT_YET`].
/// [`NODE_STREAM_COMPLETE`] = play the at-rest file; [`NODE_STREAM_NOT_A_NODE`] = no node holds
/// this file for us. Async: the wait must not hold one of frb's few pool threads.
#[frb]
pub async fn node_stream_url(file_id: String, peer_id: String) -> Result<String, String> {
    use crate::node::{blob_fill, blob_stream};
    let blocking_join = |_| NODE_STREAM_NOT_YET.to_string();
    let stream = match tokio::task::spawn_blocking(move || prepare_node_stream(file_id, peer_id))
        .await
        .map_err(blocking_join)??
    {
        Prepared::Url(url) => return Ok(url),
        Prepared::Wait(s) => s,
    };
    let waited = tokio::time::timeout(blob_fill::READY_WAIT + std::time::Duration::from_secs(1), stream.wait_ready(blob_fill::READY_WAIT))
        .await
        .unwrap_or(blob_stream::Wait::Timeout);
    match waited {
        blob_stream::Wait::Ready => tokio::task::spawn_blocking(move || stream.url()).await.map_err(blocking_join)?,
        blob_stream::Wait::Timeout => Err(NODE_STREAM_NOT_YET.to_string()),
        blob_stream::Wait::Gone => Err(NODE_STREAM_NOT_A_NODE.to_string()),
    }
}

enum Prepared {
    Url(String),
    Wait(std::sync::Arc<crate::node::blob_stream::FillStream>),
}

/// The store, the node command and the loopback start block, so they run off the async
/// executor (the loopback's start and the command send use the node runtime's `block_on`).
fn prepare_node_stream(file_id: String, peer_id: String) -> Result<Prepared, String> {
    use crate::node::{blob_fill, blob_stream};
    let device = crate::api::network::get_local_device_peer_id().ok_or(NODE_STREAM_NOT_A_NODE)?;
    let stream = match blob_stream::find(&device, &file_id) {
        Some(s) if s.state() == blob_stream::State::Complete => return s.url().map(Prepared::Url),
        Some(s) => s,
        None => {
            let master = crate::api::network::get_local_peer_id().ok_or("Node is not running")?;
            let shape = {
                let store = crate::api::storage::get_store();
                let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
                let ms = guard.as_ref().ok_or("Message store is not open")?;
                blob_fill::play_shape(ms, &master, &file_id)
            };
            let (ext, size, partial) = match shape {
                Ok(v) => v,
                Err(blob_fill::NoPlan::DoneAlready) => return Err(NODE_STREAM_COMPLETE.to_string()),
                Err(_) => return Err(NODE_STREAM_NOT_A_NODE.to_string()),
            };
            blob_fill::want_stream(&device, &file_id, &ext, size, &partial).ok_or(NODE_STREAM_NOT_YET)?
        }
    };
    stream.touch();
    crate::api::network::request_file_from_peer(file_id, peer_id, Vec::new(), true)?;
    Ok(Prepared::Wait(stream))
}

#[frb]
pub fn at_rest_status() -> AtRestStatus {
    let s = at_rest::status();
    AtRestStatus { total: s.total, done: s.done, failed: s.failed, running: s.running }
}

#[cfg(test)]
mod tests {
    /// Dart's node stream errors match these texts.
    #[test]
    fn the_node_stream_texts_are_what_dart_matches() {
        assert_eq!(super::NODE_STREAM_NOT_A_NODE, "not from a node");
        assert_eq!(super::NODE_STREAM_NOT_YET, "not yet");
        assert_eq!(super::NODE_STREAM_COMPLETE, "complete");
    }

    /// Play's wait for the first chunks runs on frb's async executor, never one of the few
    /// threads every normal FFI call shares (a few taps would stall the whole app).
    #[test]
    fn node_stream_url_holds_no_frb_pool_thread() {
        let generated = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/frb_generated.rs")).expect("frb_generated.rs");
        let body = generated.split("fn wire__crate__api__at_rest__node_stream_url_impl").nth(1).expect("the wire fn");
        let body = &body[..body.find("\nfn ").unwrap_or(body.len())];
        assert!(body.contains("wrap_async"), "node_stream_url must be an async frb fn");
    }

    /// Dart's `kImageNotYet` matches this text to retry instead of refusing.
    #[test]
    fn the_not_yet_text_is_what_dart_matches() {
        assert_eq!(super::IMAGE_NOT_YET, "Hollow is still checking this image");
    }

    use super::*;

    #[test]
    fn at_rest_write_under_a_not_yet_existing_subdir_is_allowed() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"3f".repeat(32)).expect("ring");

        let nested = dir.path().join("newdir").join("sub").join("x.bin");
        let data = b"a first write into a folder nobody has created yet".to_vec();
        write_at_rest(nested.to_string_lossy().to_string(), data.clone())
            .expect("a new subfolder under the data root is writable");
        assert_eq!(
            read_at_rest(nested.to_string_lossy().to_string()).expect("read back"),
            data,
        );

        let up = dir.path().join("..").join("x.bin");
        assert!(
            write_at_rest(up.to_string_lossy().to_string(), vec![1]).is_err(),
            "a path climbing out of the root is refused",
        );
        let through = dir.path().join("newdir").join("..").join("..").join("x.bin");
        assert!(
            write_at_rest(through.to_string_lossy().to_string(), vec![1]).is_err(),
            "climbing out through an existing subfolder is refused",
        );
    }
}
