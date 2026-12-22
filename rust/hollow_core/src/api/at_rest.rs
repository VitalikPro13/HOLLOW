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
    resolved_under_root(path).map(|_| std::path::PathBuf::from(path))
}

/// [`under_data_root`]'s answer as `path` relative to the canonical root.
#[frb(ignore)]
fn resolved_under_root(path: &str) -> Result<std::path::PathBuf, String> {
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
    let tail = p.strip_prefix(anchor).map_err(|_| OUTSIDE_ROOT.to_string())?.to_path_buf();
    let anchor = std::fs::canonicalize(anchor).map_err(|e| format!("Failed to resolve path: {e}"))?;
    let Ok(rel) = anchor.strip_prefix(&root) else {
        return Err(OUTSIDE_ROOT.to_string());
    };
    Ok(rel.join(tail))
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
    let bytes = crate::node::image_gate::file_bytes(p)?.ok_or(IMAGE_REFUSED)?;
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

/// A sealed copy of `src_path`, a plaintext file outside the data root (a phone's
/// picker copy the app keeps, such as a ringtone or an imported archive), at
/// `dest_path` in the root's `kept/`; returns the bytes sealed. `src_path` stays; a
/// link there, or a source inside the data root, is refused: sealing a root file
/// (the identity, the database, profiles.json, a log) where the loopback server
/// plays from would hand it out decrypted.
#[frb]
pub fn seal_into_at_rest(src_path: String, dest_path: String) -> Result<u64, String> {
    let rel = resolved_under_root(&dest_path)?;
    let mut parts = rel.components();
    let in_kept = parts.next() == Some(std::path::Component::Normal("kept".as_ref()))
        && parts.next().is_some()
        && parts.all(|c| matches!(c, std::path::Component::Normal(_)));
    if !in_kept {
        return Err("A kept pick lands only in the Hollow data folder's kept folder".to_string());
    }
    let dest = std::path::PathBuf::from(&dest_path);
    if under_data_root(&src_path).is_ok() {
        return Err("The file to seal is already in the Hollow data folder".to_string());
    }
    at_rest::seal_from(std::path::Path::new(&src_path), &dest)
}

#[frb]
pub fn export_at_rest(src_path: String, dest_path: String) -> Result<u64, String> {
    crate::node::media_budget::note_view(std::path::Path::new(&src_path));
    at_rest::export_to(
        std::path::Path::new(&src_path),
        std::path::Path::new(&dest_path),
    )
}

/// The picture at `src_path` converted to `target_format` through the image gate (as
/// `convert_image_format`), written to `dest_path` rather than returned: a phone Save's
/// stage, so an animation turned GIF (up to 128 MiB) never crosses to Dart whole.
/// Nothing is created when the gate refuses or the conversion fails.
#[frb]
pub fn export_at_rest_converted(
    src_path: String,
    dest_path: String,
    target_format: String,
) -> Result<u64, String> {
    let src = std::path::Path::new(&src_path);
    let data = crate::node::image_gate::file_bytes(src)?.ok_or(crate::node::image_gate::SAVE_UNSAFE)?;
    crate::node::media_budget::note_view(src);
    let converted = crate::node::image_gate::save_as(&data, &target_format)?;
    drop(data);
    write_plain(std::path::Path::new(&dest_path), &converted)
}

/// `bytes` written to a new plaintext file at `dest`, its folders made first.
#[frb(ignore)]
fn write_plain(dest: &std::path::Path, bytes: &[u8]) -> Result<u64, String> {
    use std::io::Write;
    write_whole(dest, |out| out.write_all(bytes))?;
    Ok(bytes.len() as u64)
}

/// `fill` writes a file under a part name beside `dest`, which takes `dest`'s name only
/// once whole: on any error neither name is left, so a full disk leaves no cut plaintext.
#[frb(ignore)]
fn write_whole(
    dest: &std::path::Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), String> {
    use std::io::Write;
    let name = dest.file_name().ok_or("Failed to create file: no file name")?;
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut part_name = std::ffi::OsString::from(".");
    part_name.push(name);
    part_name.push(".part");
    let part = dest.with_file_name(part_name);
    let landed = std::fs::File::create(&part).and_then(|mut out| {
        fill(&mut out)?;
        out.flush()?;
        drop(out);
        std::fs::rename(&part, dest)
    });
    if landed.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    landed.map_err(|e| format!("Failed to write file: {e}"))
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

    /// A picture past the gate's size is refused by its length: a chat opens pictures with
    /// no tap, and a storage node carries files of gigabytes under any name.
    #[test]
    fn a_picture_over_the_gates_size_is_never_read() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("big.png");
        let max = crate::node::image_check::Budget::PEER.max_bytes as u64;
        let f = std::fs::File::create(&path).unwrap();
        f.set_len(max + 1).unwrap();
        assert_eq!(crate::node::image_gate::file_bytes(&path).unwrap(), None);
        f.set_len(max).unwrap();
        assert_eq!(crate::node::image_gate::file_bytes(&path).unwrap().map(|b| b.len() as u64), Some(max));
        f.set_len(max + 1).unwrap();
        let name = path.to_string_lossy().to_string();
        assert_eq!(read_at_rest_image(name.clone()).unwrap_err(), IMAGE_REFUSED);
        let unsafe_err = crate::node::image_gate::SAVE_UNSAFE;
        let out = tmp.path().join("out.png");
        assert_eq!(
            export_at_rest_converted(name.clone(), out.to_string_lossy().to_string(), "png".into()).unwrap_err(),
            unsafe_err
        );
        assert!(!out.exists());
        assert_eq!(crate::api::network::convert_image_format(name, "png".into()).unwrap_err(), unsafe_err);
        // Each of the three answers the same after a full read, so the door is pinned too.
        for (file, func) in [("at_rest.rs", "read_at_rest_image"), ("at_rest.rs", "export_at_rest_converted"), ("network.rs", "convert_image_format")] {
            let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api").join(file))
                .expect("read source")
                .replace("\r\n", "\n");
            let start = src.find(&format!("pub fn {func}(")).expect("the function");
            let body = &src[start..start + src[start..].find("\n}").expect("its end")];
            assert!(body.contains("image_gate::file_bytes(") && !body.contains("read_all("), "{func} reads a picture of any size");
        }
    }

    /// A phone's Photos save takes only our own re-encode, written by Rust into the
    /// stage; bytes the image gate refuses leave no file at all.
    #[test]
    fn x1_a_converted_export_writes_only_our_reencode() {
        use image::{codecs::gif::GifEncoder, Delay, Frame, ImageFormat, RgbaImage};
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let stage = dir.path().join("stage");

        let still = src.join("still.png");
        let mut png = Vec::new();
        RgbaImage::from_pixel(64, 48, image::Rgba([200, 10, 10, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        std::fs::write(&still, &png).unwrap();
        for (target, magic) in [("png", &b"\x89PNG"[..]), ("jpg", &b"\xFF\xD8\xFF"[..])] {
            let dest = stage.join(format!("still.{target}"));
            let n = export_at_rest_converted(
                still.to_string_lossy().into(),
                dest.to_string_lossy().into(),
                target.into(),
            )
            .expect("a picture the gate passes converts");
            let written = std::fs::read(&dest).unwrap();
            assert_eq!(n, written.len() as u64);
            assert!(written.starts_with(magic), "{target} is our own encode");
        }

        let moving = src.join("moving.gif");
        let mut gif = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut gif);
            for shade in [0u8, 255] {
                let frame = RgbaImage::from_pixel(32, 32, image::Rgba([shade, 0, 0, 255]));
                enc.encode_frame(Frame::from_parts(frame, 0, 0, Delay::from_numer_denom_ms(100, 1)))
                    .unwrap();
            }
        }
        std::fs::write(&moving, &gif).unwrap();
        let dest = stage.join("moving.gif");
        export_at_rest_converted(
            moving.to_string_lossy().into(),
            dest.to_string_lossy().into(),
            "gif".into(),
        )
        .expect("an animation becomes a GIF");
        assert!(std::fs::read(&dest).unwrap().starts_with(b"GIF8"));

        let refused = src.join("refused.png");
        let mut bad = png[..16].to_vec();
        bad.extend_from_slice(&[0xAB; 4096]);
        std::fs::write(&refused, &bad).unwrap();
        let dest = stage.join("refused.png");
        assert!(
            export_at_rest_converted(
                refused.to_string_lossy().into(),
                dest.to_string_lossy().into(),
                "png".into(),
            )
            .is_err(),
            "bytes the gate refuses are never converted",
        );
        assert!(!dest.exists(), "and leave no file behind");
    }

    /// Review nit: a write that fails half way (a full disk) left a cut plaintext copy.
    #[test]
    fn x1_b_a_failed_plain_write_leaves_no_file() {
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let dest = dir.path().join("stage").join("picture.png");
        let err = write_whole(&dest, |out| {
            use std::io::Write;
            out.write_all(b"half a picture")?;
            Err(std::io::Error::other("disk full"))
        });
        assert!(err.is_err());
        let left: Vec<_> = std::fs::read_dir(dest.parent().unwrap()).unwrap().flatten().collect();
        assert!(left.is_empty(), "nothing left behind: {left:?}");

        assert_eq!(write_plain(&dest, b"whole").unwrap(), 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"whole");
        assert_eq!(std::fs::read_dir(dest.parent().unwrap()).unwrap().count(), 1);
    }

    /// Dart's `kSaveBusy` matches this text to tell a busy check from a refusal.
    #[test]
    fn x1_b_the_busy_text_is_what_dart_matches() {
        assert_eq!(
            crate::node::image_gate::SAVE_BUSY,
            "Hollow is busy checking other pictures. Try saving again in a moment."
        );
    }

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

    /// A kept pick lands sealed in the data root, readable whole; its source stays for
    /// the caller to delete. A source inside the root, a link, or a destination
    /// outside it is refused and lands nothing.
    #[test]
    fn x1_r5_a_kept_pick_lands_sealed_in_the_data_root() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &root) };
        at_rest::reset_for_test();
        at_rest::init(&root.join("messages.db").to_string_lossy(), &"3f".repeat(32)).expect("ring");
        let picks = dir.path().join("cache").join("file_picker").join("1766");
        std::fs::create_dir_all(&picks).unwrap();
        let src = picks.join("chat.hollow-archive");
        let plain: Vec<u8> = (0..(3 << 20) + 17).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &plain).unwrap();
        let dest = root.join("kept").join("from_ab").join("chat.hollow-archive");
        let s = |p: &std::path::Path| p.to_string_lossy().to_string();

        assert_eq!(seal_into_at_rest(s(&src), s(&dest)).expect("sealed"), plain.len() as u64);
        let on_disk = std::fs::read(&dest).unwrap();
        assert!(on_disk.starts_with(b"HFE1"), "the kept pick sat in plain");
        assert!(!on_disk.windows(64).any(|w| w == &plain[1000..1064]), "plaintext in the sealed file");
        assert_eq!(read_at_rest(s(&dest)).unwrap(), plain);
        assert!(src.exists(), "the source is the caller's to delete");
        assert!(at_rest_media_url(s(&dest)).is_err(), "a kept archive got a player URL");
        let uid = at_rest::uid_of(&dest).unwrap();
        remove_at_rest(s(&dest)).unwrap();
        assert!(!at_rest::key_row_exists_for_test(&uid), "a removed kept pick kept its key row");

        let inside = root.join("files").join("x.bin");
        at_rest::write_all(&inside, b"content").unwrap();
        let other = root.join("kept").join("b").join("x.bin");
        assert!(seal_into_at_rest(s(&inside), s(&other)).is_err(), "a source in the root");
        assert!(seal_into_at_rest(s(&src), s(&dir.path().join("out.bin"))).is_err(), "a destination outside");
        #[cfg(unix)]
        {
            let link = picks.join("link.mp3");
            std::os::unix::fs::symlink(&src, &link).unwrap();
            assert!(seal_into_at_rest(s(&link), s(&other)).is_err(), "a link was followed");
        }
        assert!(!other.exists() && !dir.path().join("out.bin").exists(), "a refusal landed a file");
    }

    // x1-r6: a kept pick lands only in kept/
    /// Review rr4 F4: the loopback server plays from `kept/ringtone/`, so a seal may
    /// land only in `kept/`: anywhere else in the root (or the kept folder itself, or
    /// a climb out of it) lands nothing.
    #[test]
    fn x1_r6_a_seal_lands_only_in_kept() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("files")).unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &root) };
        at_rest::reset_for_test();
        at_rest::init(&root.join("messages.db").to_string_lossy(), &"3d".repeat(32)).expect("ring");
        let src = dir.path().join("cache").join("pick.mp3");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, b"tone").unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().to_string();
        for dest in [
            root.join("files").join("x.mp3"),
            root.join("temp").join("x.mp3"),
            root.join("profiles.json"),
            root.join("kept"),
            root.join("kept").join("..").join("files").join("y.mp3"),
            root.join("files").join("..").join("kept_x").join("y.mp3"),
        ] {
            assert!(seal_into_at_rest(s(&src), s(&dest)).is_err(), "{} took a seal", dest.display());
            assert!(!dest.exists(), "{} landed", dest.display());
        }
        let tone = root.join("kept").join("ringtone").join("1_0").join("pick.mp3");
        assert_eq!(seal_into_at_rest(s(&src), s(&tone)).expect("kept ringtone"), 4);
        assert!(at_rest_media_url(s(&tone)).is_ok(), "the kept ringtone gets a player URL");
        at_rest::reset_for_test();
    }
}
