//! Own GIFs: GIFs a person uploads or keeps from a chat, sent exactly like a picked
//! KLIPY GIF (`[a:g:hash:w:h]`, an animated WebP on the asset rail at kind `gif`).
//!
//! Local only, like the sticker vault: nothing here rides the wire, and every row is
//! written by the person's own action on this device. An upload passes the gates of
//! [`crate::node::upload_gate`] before the transcoder; a GIF kept from a chat moves no
//! bytes and is refused unless a blob of kind `gif` is already stored under its hash.

use flutter_rust_bridge::frb;
use sha2::{Digest, Sha256};

use super::storage::get_store;
use crate::crdt::server_state::{MAX_STICKER_LABEL, valid_sticker_label};
use crate::node::upload_gate::{self, UploadKind};
use crate::storage::{MessageStore, PersonalGifRow};

/// Most own GIFs one device keeps. Each pins up to 2 MB against the asset LRU, so with
/// the sticker vault's worst case both stay inside the default 512 MB asset cap.
const MAX_OWN_GIFS: u32 = 100;

/// One own GIF, ready to send as `[a:g:hash:w:h]`.
pub struct PersonalGif {
    pub hash: String,
    /// A private label only this device shows.
    pub name: String,
    pub w: u32,
    pub h: u32,
    /// `"upload"` | `"saved"`.
    pub source: String,
}

impl From<PersonalGifRow> for PersonalGif {
    fn from(r: PersonalGifRow) -> Self {
        PersonalGif { hash: r.hash, name: r.name, w: r.w, h: r.h, source: r.source }
    }
}

/// `[most own GIFs, source MB, most frames, name characters]`, for the UI's copy.
#[frb(sync)]
pub fn own_gif_limits() -> Vec<u32> {
    vec![
        MAX_OWN_GIFS,
        (upload_gate::MAX_SOURCE_BYTES >> 20) as u32,
        upload_gate::MAX_FRAMES,
        MAX_STICKER_LABEL as u32,
    ]
}

fn with_store<T>(body: impl FnOnce(&MessageStore) -> Result<T, String>) -> Result<T, String> {
    let store = get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let ms = guard.as_ref().ok_or("Message store is not open")?;
    body(ms)
}

fn full_refusal() -> String {
    format!("You have {MAX_OWN_GIFS} GIFs, the most Hollow keeps. Remove one to add another.")
}

/// A label kept within the GIF name rules: control characters dropped, at most
/// [`MAX_STICKER_LABEL`] characters.
fn clip_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(MAX_STICKER_LABEL)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Converts the GIF at `path` into an own GIF and keeps it first in the list. `name`
/// is its private label ("" = the file's name).
#[frb]
pub fn process_and_store_own_gif(path: String, name: String) -> Result<PersonalGif, String> {
    if with_store(|ms| ms.personal_gif_count())? >= MAX_OWN_GIFS {
        return Err(full_refusal());
    }
    let bytes = upload_gate::read_source(&path, UploadKind::Gif)?;
    let label = if name.trim().is_empty() {
        std::path::Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        name
    };
    store_own_gif(&bytes, &clip_name(&label))
}

/// [`process_and_store_own_gif`] after the file is read.
fn store_own_gif(bytes: &[u8], name: &str) -> Result<PersonalGif, String> {
    upload_gate::judge_source(bytes, UploadKind::Gif)?;
    let (webp, w, h, animated) = crate::node::image_convert::process_gif_for_send(bytes)
        .map_err(|e| upload_gate::transcode_failed(UploadKind::Gif, &e))?;
    if !animated {
        return Err("That picture doesn't move. Add it as a sticker instead.".into());
    }
    let hash = hex::encode(Sha256::digest(&webp));
    let row = PersonalGifRow {
        hash: hash.clone(),
        name: name.to_string(),
        w,
        h,
        source: "upload".into(),
    };
    with_store(|ms| {
        let held = ms.list_personal_gifs()?.into_iter().any(|r| r.hash == hash);
        if !held && ms.personal_gif_count()? >= MAX_OWN_GIFS {
            return Err(full_refusal());
        }
        ms.save_asset_blob(&hash, &webp, true, "gif")?;
        // The same bytes may already be stored as another kind (ON CONFLICT keeps the
        // first): only a gif-kind blob may become an own GIF.
        if ms.asset_blob_kind(&hash)?.as_deref() != Some("gif") {
            return Err("Hollow couldn't keep that GIF. Try another one.".into());
        }
        ms.add_personal_gif(&row)
    })?;
    Ok(PersonalGif { hash, name: name.to_string(), w, h, source: "upload".into() })
}

/// Keeps a GIF someone sent as an own GIF. No bytes move: the blob must already be
/// stored here AND stored as kind `gif` (it came in under the GIF cap), and the size
/// is read from the stored WebP, never from the message.
#[frb]
pub fn save_gif_from_message(hash: String) -> Result<PersonalGif, String> {
    if !crate::crdt::valid_emote_hash(&hash) {
        return Err("Hollow can't save that GIF.".into());
    }
    with_store(|ms| {
        let Some((bytes, kind)) = ms.load_asset_blob(&hash)? else {
            return Err("That GIF isn't on this device yet. Wait for it to load and try again.".into());
        };
        if kind != "gif" {
            return Err("Only a GIF can go in your GIFs.".into());
        }
        if crate::node::image_gate::is_refused(ms, &hash) {
            return Err("Hollow can't save that GIF.".into());
        }
        let Some((w, h)) = crate::node::image_convert::webp_header_dimensions(&bytes) else {
            return Err("Hollow can't save that GIF.".into());
        };
        if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
            return Err("Hollow can't save that GIF.".into());
        }
        let existing = ms.list_personal_gifs()?;
        if let Some(row) = existing.into_iter().find(|r| r.hash == hash) {
            return Ok(row.into());
        }
        if ms.personal_gif_count()? >= MAX_OWN_GIFS {
            return Err(full_refusal());
        }
        let row = PersonalGifRow {
            hash: hash.clone(),
            name: String::new(),
            w,
            h,
            source: "saved".into(),
        };
        ms.add_personal_gif(&row)?;
        Ok(row.into())
    })
}

/// Own GIFs in the person's order.
#[frb]
pub fn list_personal_gifs() -> Result<Vec<PersonalGif>, String> {
    with_store(|ms| Ok(ms.list_personal_gifs()?.into_iter().map(Into::into).collect()))
}

#[frb]
pub fn rename_personal_gif(hash: String, name: String) -> Result<(), String> {
    let name = name.trim().to_string();
    if !valid_sticker_label(&name) {
        return Err(format!("Names are up to {MAX_STICKER_LABEL} characters"));
    }
    with_store(|ms| ms.rename_personal_gif(&hash, &name))
}

/// Takes a GIF out of your GIFs. The blob stays cached: a sent message still names it,
/// and the asset LRU reclaims it later.
#[frb]
pub fn remove_personal_gif(hash: String) -> Result<(), String> {
    with_store(|ms| ms.remove_personal_gif(&hash))
}

/// Puts `hashes` first, in that order.
#[frb]
pub fn reorder_personal_gifs(hashes: Vec<String>) -> Result<(), String> {
    with_store(|ms| ms.reorder_personal_gifs(&hashes))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An in-memory store in the process-global slot, held for the test.
    fn own_store() -> std::sync::MutexGuard<'static, ()> {
        let lock = crate::api::storage::store_test_lock();
        crate::api::storage::set_test_store(MessageStore::open(":memory:", &"ef".repeat(32)).unwrap());
        lock
    }

    /// A GIF of `frames` frames, `side` pixels square, each a different colour.
    pub(crate) fn gif(frames: u32, side: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for i in 0..frames {
                let img = image::RgbaImage::from_pixel(side, side, image::Rgba([(i * 37 % 256) as u8, 90, 200, 255]));
                let frame = image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(80, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        out
    }

    fn png(side: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(side, side, image::Rgba([10, 200, 30, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    fn write(dir: &std::path::Path, name: &str, bytes: &[u8]) -> String {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn rows() -> Vec<PersonalGif> {
        list_personal_gifs().unwrap()
    }

    #[test]
    fn an_uploaded_gif_is_kept_first_as_a_gif_kind_blob() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let first = process_and_store_own_gif(write(work.path(), "wave.gif", &gif(3, 32)), String::new()).unwrap();
        let second = process_and_store_own_gif(write(work.path(), "dance.gif", &gif(4, 40)), String::new()).unwrap();
        assert_eq!(first.name, "wave", "the file's name is the default label");
        assert_eq!(rows().iter().map(|r| r.hash.clone()).collect::<Vec<_>>(), vec![second.hash.clone(), first.hash.clone()], "newest upload first");
        with_store(|ms| {
            assert_eq!(ms.asset_blob_kind(&first.hash)?.as_deref(), Some("gif"));
            let (bytes, _) = ms.load_asset_blob(&first.hash)?.unwrap();
            assert!(crate::node::image_convert::is_animated_webp(&bytes), "an own GIF is an animated WebP");
            assert!(bytes.len() <= crate::node::assets::AssetKind::Gif.recv_cap(), "inside the receiver's GIF cap");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn an_upload_whose_bytes_are_held_as_another_kind_is_refused() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let source = gif(3, 28);
        // The same conversion stored earlier as a sticker keeps its first kind.
        let (webp, ..) = crate::node::image_convert::process_gif_for_send(&source).unwrap();
        let hash = hex::encode(Sha256::digest(&webp));
        with_store(|ms| ms.save_asset_blob(&hash, &webp, true, "sticker")).unwrap();
        let err = process_and_store_own_gif(write(work.path(), "same.gif", &source), String::new()).err().unwrap();
        assert!(err.contains("couldn't keep that GIF"), "{err}");
        assert!(rows().is_empty(), "a sticker-kind blob never becomes an own GIF");
    }

    #[test]
    fn a_file_over_25_mb_is_refused_before_it_is_read() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let path = work.path().join("huge.gif");
        // Sparse: refusing it must not need its bytes.
        std::fs::File::create(&path).unwrap().set_len(upload_gate::MAX_SOURCE_BYTES + 1).unwrap();
        // Unreadable, so only its size can refuse it: a refusal that needed a read
        // would say the file cannot be opened.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let err = process_and_store_own_gif(path.to_string_lossy().into_owned(), String::new()).err().unwrap();
        assert!(err.contains("over 25 MB"), "{err}");
        assert!(rows().is_empty());
    }

    #[test]
    fn a_still_picture_is_refused_as_a_gif() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        for (name, bytes) in [("still.png", png(64)), ("one.gif", gif(1, 64))] {
            let err = process_and_store_own_gif(write(work.path(), name, &bytes), String::new()).err().unwrap();
            assert!(err.contains("doesn't move"), "{name}: {err}");
        }
        assert!(rows().is_empty());
    }

    #[test]
    fn a_gif_over_300_frames_is_refused_by_the_check_before_the_transcode() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let err = process_and_store_own_gif(write(work.path(), "long.gif", &gif(301, 8)), String::new()).err().unwrap();
        assert!(err.contains("more than 300 frames"), "{err}");
        assert!(process_and_store_own_gif(write(work.path(), "ok.gif", &gif(300, 8)), String::new()).is_ok(), "300 frames is the limit, not past it");
    }

    #[test]
    fn a_canvas_over_4096_is_refused_from_its_header() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        // A GIF whose logical screen claims 5000 x 16 and whose body is junk.
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&5000u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes.extend(std::iter::repeat_n(0xAB, 64));
        let err = process_and_store_own_gif(write(work.path(), "wide.gif", &bytes), String::new()).err().unwrap();
        assert!(err.contains("4096"), "{err}");
    }

    #[test]
    fn a_full_list_refuses_before_the_file_is_read() {
        let _s = own_store();
        with_store(|ms| {
            for i in 0..MAX_OWN_GIFS {
                ms.add_personal_gif(&PersonalGifRow {
                    hash: format!("{i:064x}"),
                    name: String::new(),
                    w: 8,
                    h: 8,
                    source: "upload".into(),
                })?;
            }
            Ok(())
        })
        .unwrap();
        let err = process_and_store_own_gif("/no/such/file.gif".into(), String::new()).err().unwrap();
        assert!(err.contains("the most Hollow keeps"), "{err}");
    }

    /// A converted GIF of `frames` frames stored as `kind`, as the rail would keep it.
    fn stored_blob(frames: u32, kind: &str) -> (String, u32, u32) {
        let (webp, w, h, _) = crate::node::image_convert::process_gif_for_send(&gif(frames, 24)).unwrap();
        let hash = hex::encode(Sha256::digest(&webp));
        with_store(|ms| ms.save_asset_blob(&hash, &webp, true, kind)).unwrap();
        (hash, w, h)
    }

    #[test]
    fn saving_from_a_message_needs_a_stored_gif_kind_blob() {
        let _s = own_store();
        let missing = "ab".repeat(32);
        assert!(save_gif_from_message(missing).err().unwrap().contains("isn't on this device"));

        let (as_sticker, ..) = stored_blob(3, "sticker");
        assert!(save_gif_from_message(as_sticker).err().unwrap().contains("Only a GIF"), "a sticker-kind blob is not a GIF");
        assert!(rows().is_empty());

        let (hash, w, h) = stored_blob(5, "gif");
        let kept = save_gif_from_message(hash.clone()).unwrap();
        assert_eq!((kept.w, kept.h, kept.source.as_str()), (w, h, "saved"), "the size comes from the stored WebP");
        assert!(save_gif_from_message(hash).is_ok(), "saving twice keeps one row");
        assert_eq!(rows().len(), 1);
    }

    #[test]
    fn a_blob_the_image_check_refused_is_never_saved() {
        let _s = own_store();
        let (webp, ..) = crate::node::image_convert::process_gif_for_send(&gif(3, 20)).unwrap();
        let hash = hex::encode(Sha256::digest(&webp));
        with_store(|ms| {
            ms.save_asset_blob(&hash, &webp, true, "gif")?;
            ms.record_image_verdict(&hash, 0, crate::node::image_check::RULE)
        })
        .unwrap();
        assert!(save_gif_from_message(hash).is_err());
        assert!(rows().is_empty());
    }

    #[test]
    fn own_gifs_rename_reorder_and_remove() {
        let _s = own_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let a = process_and_store_own_gif(write(work.path(), "a.gif", &gif(2, 16)), String::new()).unwrap();
        let b = process_and_store_own_gif(write(work.path(), "b.gif", &gif(2, 18)), String::new()).unwrap();
        let c = process_and_store_own_gif(write(work.path(), "c.gif", &gif(2, 20)), String::new()).unwrap();
        reorder_personal_gifs(vec![a.hash.clone(), c.hash.clone()]).unwrap();
        let order: Vec<_> = rows().into_iter().map(|r| r.hash).collect();
        assert_eq!(order, vec![a.hash.clone(), c.hash.clone(), b.hash.clone()]);
        rename_personal_gif(c.hash.clone(), "  party  ".into()).unwrap();
        assert_eq!(rows()[1].name, "party");
        assert!(rename_personal_gif(c.hash.clone(), "x".repeat(33)).is_err());
        remove_personal_gif(a.hash.clone()).unwrap();
        assert_eq!(rows().len(), 2);
        with_store(|ms| {
            assert!(ms.has_emote_blob(&a.hash)?, "the blob stays for messages already sent");
            Ok(())
        })
        .unwrap();
    }

    /// Fleet fixtures: a moving GIF and two sticker PNGs. `HOLLOW_FIXTURE_OUT=<dir> cargo
    /// test --lib -- --ignored write_own_gif_fixtures_for_the_fleet`.
    #[test]
    #[ignore = "writes fleet fixtures"]
    fn write_own_gif_fixtures_for_the_fleet() {
        let dir = std::path::PathBuf::from(std::env::var("HOLLOW_FIXTURE_OUT").expect("HOLLOW_FIXTURE_OUT"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for i in 0..16u32 {
                let img = image::RgbaImage::from_fn(240, 180, |x, y| {
                    let ball = (x as i32 - (20 + i as i32 * 13)).pow(2) + (y as i32 - 90).pow(2) < 900;
                    if ball { image::Rgba([250, 200, 60, 255]) } else { image::Rgba([40, 120 + (y / 3) as u8, 170, 255]) }
                });
                enc.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(70, 1))).unwrap();
            }
        }
        std::fs::write(dir.join("own_wave.gif"), &out).unwrap();
        // The longest a 16:9 GIF may be: 300 frames at 480 x 270, the pixel budget's edge,
        // for measuring a phone's peak during the convert. About 5 MB, so written only when
        // HOLLOW_FIXTURE_LONG is set, never kept in the repo.
        if std::env::var("HOLLOW_FIXTURE_LONG").is_ok() {
            let mut long = Vec::new();
            {
                let mut enc = image::codecs::gif::GifEncoder::new_with_speed(&mut long, 30);
                enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
                for i in 0..300u32 {
                    let img = image::RgbaImage::from_fn(480, 270, |x, y| {
                        let ball = (x as i32 - (i as i32 * 3 % 480)).pow(2) + (y as i32 - 135).pow(2) < 1600;
                        if ball { image::Rgba([250, 200, 60, 255]) } else { image::Rgba([(x / 4) as u8, 90, (y / 2) as u8, 255]) }
                    });
                    enc.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(40, 1))).unwrap();
                }
            }
            std::fs::write(dir.join("own_long.gif"), &long).unwrap();
        }
        for (name, rgb) in [("sticker_red.png", [230, 60, 70]), ("sticker_blue.png", [60, 110, 230])] {
            let img = image::RgbaImage::from_fn(160, 160, |x, y| {
                let d = (x as i32 - 80).pow(2) + (y as i32 - 80).pow(2);
                if d < 70 * 70 { image::Rgba([rgb[0], rgb[1], rgb[2], 255]) } else { image::Rgba([0, 0, 0, 0]) }
            });
            let mut png = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
            std::fs::write(dir.join(name), &png).unwrap();
        }
    }

    /// Peak resident memory of the worst convert the pixel budget lets through: 300
    /// frames of 480 x 270 noise, which walks every ladder rung. Run alone
    /// (`--ignored --exact`): the peak is process-wide.
    #[test]
    #[ignore]
    fn measure_peak_memory_of_a_300_frame_convert() {
        #[cfg(unix)]
        fn peak_mib() -> u64 {
            // SAFETY: getrusage only writes the struct it is given.
            let mut u: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
            let raw = u.ru_maxrss as u64;
            if cfg!(target_os = "macos") { raw >> 20 } else { raw >> 10 }
        }
        #[cfg(not(unix))]
        fn peak_mib() -> u64 {
            0
        }
        // Noise defeats the encoder, so every ladder rung is tried.
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            let mut seed = 7u32;
            for _ in 0..300 {
                let img = image::RgbaImage::from_fn(480, 270, |_, _| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    let v = (seed >> 16) as u8;
                    image::Rgba([v, v.wrapping_mul(3), v.wrapping_mul(7), 255])
                });
                enc.encode_frame(image::Frame::new(img)).unwrap();
            }
        }
        let before = peak_mib();
        let facts = upload_gate::judge_source(&out, UploadKind::Gif);
        let after_check = peak_mib();
        let converted = crate::node::image_convert::process_gif_for_send(&out);
        let after = peak_mib();
        crate::hollow_log!(
            "[MEASURE] source {} MB, check {:?} peak {before} -> {after_check} MiB, convert ok={} peak -> {after} MiB",
            out.len() >> 20,
            facts.map(|f| f.frames),
            converted.is_ok()
        );
        std::fs::write(
            std::env::temp_dir().join("own_gif_peak.txt"),
            format!("source_mb={} before={before} after_check={after_check} after_convert={after} ok={}\n", out.len() >> 20, converted.is_ok()),
        )
        .unwrap();
    }
}
