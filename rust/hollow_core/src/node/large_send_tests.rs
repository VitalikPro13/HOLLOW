//! S7 large send tests: the one pass, source changes, the strip stub, wipes, source guards.

use super::*;
use crate::node::node_offer::tests as off;

const MIB: u64 = 1 << 20;
const AUTHOR: &str = "12D3KooWLargeAuthor";
const MID: &str = "0123456789abcdef0123456789abcdef";

struct Fix {
    tmp: crate::test_tmp::TestDir,
    src: PathBuf,
    data: Vec<u8>,
    _g: std::sync::MutexGuard<'static, ()>,
}

impl Fix {
    fn new(size: u64) -> Fix {
        let g = off::guard();
        reset_for_test();
        set_chunk_hook(None);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &root) };
        let db = root.join("m.db").to_string_lossy().to_string();
        crate::storage::MessageStore::open(&db, &"ab".repeat(32)).unwrap();
        super::super::at_rest::reset_for_test();
        super::super::at_rest::init(&db, &"ab".repeat(32)).expect("ring");
        let data: Vec<u8> = (0..size).map(|i| (i as u8).wrapping_mul(13) ^ ((i >> 9) as u8)).collect();
        let src = tmp.path().join("big.bin");
        std::fs::write(&src, &data).unwrap();
        Fix { tmp, src, data, _g: g }
    }

    fn run(&self, ext: &str) -> Result<LargeSealed, String> {
        seal_store_rename(&self.src, self.data.len() as u64, ext, MID, "big.bin", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {})
    }

    /// Asked without `files_dir()`, which creates the folder.
    fn files_dir_exists(&self) -> bool {
        self.tmp.path().join("root").join("files").exists()
    }

    fn key_rows(&self) -> i64 {
        let db = self.tmp.path().join("root").join("m.db").to_string_lossy().to_string();
        let s = crate::storage::MessageStore::open(&db, &"ab".repeat(32)).unwrap();
        s.conn_for_test().query_row("SELECT COUNT(*) FROM file_keys", [], |r| r.get(0)).unwrap_or(-1)
    }

    fn temps(&self) -> Vec<PathBuf> {
        std::fs::read_dir(super::super::file_transfer::files_dir())
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(TEMP_PREFIX))).collect())
            .unwrap_or_default()
    }
}

impl Drop for Fix {
    fn drop(&mut self) {
        set_chunk_hook(None);
        reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
        let _ = &self.tmp;
    }
}

#[test]
fn s7_the_large_pass_seals_stores_and_hashes_one_read() {
    let f = Fix::new(5 * MIB + 77);
    let reads = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let r2 = reads.clone();
    set_chunk_hook(Some(Box::new(move |i| {
        if i != AFTER_PLAN {
            r2.fetch_add(1, Ordering::SeqCst);
        }
    })));
    let mut l = f.run("bin").expect("sealed");
    assert_eq!(reads.load(Ordering::SeqCst), 6, "each 1 MiB chunk read once");
    assert_eq!(l.sha256, super::super::file_commit::sha256_hex(&f.data), "the file id hashes the bytes sealed, from the same read");
    assert!(!l.at_rest_path.exists() && f.temps().len() == 1, "the copy keeps its temp name until its rows are written");
    l.take_copy().keep().expect("kept");
    assert_eq!(super::super::at_rest::read_all(&l.at_rest_path).unwrap(), f.data, "our copy is the file");
    let s = &l.sealed.sealed;
    let op = blob::BlobOpener::new(&s.id, &s.key, &s.prefix, s.size, s.index.as_bytes().to_vec()).unwrap();
    assert_eq!(op.reseal_matches(&f.data[..]).unwrap(), s.plain_sha256, "the blob seals exactly the copy");
    assert!(f.temps().is_empty(), "the temp was renamed");
    assert_eq!(l.file_id, super::super::file_commit::file_id_for(&super::super::file_commit::FileCommit {
        author: AUTHOR, mid: MID, size: f.data.len() as u64, sha256: &l.sha256, name: "big.bin", ext: "bin", vthumb: None,
    }));
}

/// The pass reports how far it got (the phone's keep-alive shows it), from 0 to the whole.
#[test]
fn s7_the_large_pass_reports_its_progress() {
    let f = Fix::new(3 * MIB + 5);
    let seen = Mutex::new(Vec::new());
    let size = f.data.len() as u64;
    seal_store_rename(&f.src, size, "bin", MID, "big.bin", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|sent, total| {
        seen.lock().unwrap().push((sent, total));
    })
    .expect("sealed");
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen.first(), Some(&(0, size)));
    assert_eq!(seen.last(), Some(&(size, size)));
    assert_eq!(seen.len(), 5, "the start and once per chunk: {seen:?}");
}

#[test]
fn s7_a_source_that_changes_during_the_pass_is_refused() {
    let f = Fix::new(3 * MIB);
    let src = f.src.clone();
    set_chunk_hook(Some(Box::new(move |i| {
        if i == 0 {
            // Same length, new bytes and a new time: the plan and the pass could disagree.
            std::thread::sleep(std::time::Duration::from_millis(20));
            let mut b = std::fs::read(&src).unwrap();
            b[10] ^= 1;
            std::fs::write(&src, &b).unwrap();
        }
    })));
    assert_eq!(f.run("bin").unwrap_err(), ERR_SOURCE_CHANGED);
    assert!(f.temps().is_empty(), "the refused copy is removed");
}

#[test]
fn s7_the_stored_copy_is_rewalked_and_must_be_clean() {
    use super::super::strip_stream::{rewalk_clean, Kind};
    let f = Fix::new(2 * MIB);
    // A file that does not parse as its kind is refused before any copy exists.
    assert_eq!(f.run("mp4").unwrap_err(), super::super::media_strip::REFUSED);
    assert!(!f.files_dir_exists(), "no copy, no folder");
    assert_eq!(rewalk_clean(&f.src, "bin", Kind::Plain), Ok(true));
    assert!(rewalk_clean(&f.src, "mov", Kind::Movie).is_err(), "a movie copy that does not parse is refused");
}

/// Decision 3 (Dec 4, corrected): a photo over the send limit goes to our node like any
/// file, cleaned first by the send strip itself; one the strip cannot clean is refused for
/// that alone, and nothing is written.
#[test]
fn s7_a_large_photo_the_strip_cannot_clean_is_refused() {
    use super::super::media_strip::fixtures::{jpeg_with_gps, LOCATION};
    let f = Fix::new(1);
    let mut photo = jpeg_with_gps(6);
    // A JPEG's bytes after its end marker are kept as they are; padding makes it large.
    photo.resize(35 * MIB as usize, 0);
    let want = super::super::media_strip::strip_for_send("jpg", photo.clone()).expect("the send strip cleans it");
    assert!(holds(&photo, LOCATION) && !holds(&want, LOCATION), "premise");
    let tif = super::super::media_strip::hol277::tiff_photo_with_gps();
    let tif_want = super::super::media_strip::strip_for_send("tif", tif.clone()).expect("the send strip cleans a TIFF");
    for (name, data, clean) in [("big.jpg", photo, want), ("big.tif", tif, tif_want)] {
        let src = f.tmp.path().join(name);
        std::fs::write(&src, &data).unwrap();
        let ext = name.rsplit('.').next().unwrap();
        let mut l = seal_store_rename(&src, data.len() as u64, ext, MID, name, AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).expect(name);
        l.take_copy().keep().expect("kept");
        let got = super::super::at_rest::read_all(&l.at_rest_path).unwrap();
        assert!(got == clean && !holds(&got, LOCATION), "{name}: our copy is the send strip's output");
        assert_eq!(l.sha256, super::super::file_commit::sha256_hex(&clean), "{name}: the id hashes the cleaned bytes");
    }
    // Bytes the photo strip cannot clean, under a photo's name: refused, no copy, no temp.
    let junk = f.tmp.path().join("broken.jpg");
    std::fs::write(&junk, vec![0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF, 1, 2, 3]).unwrap();
    let err = seal_store_rename(&junk, 9, "jpg", MID, "broken.jpg", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).unwrap_err();
    assert_eq!(err, super::super::media_strip::REFUSED);
    assert!(f.temps().is_empty(), "the refused photo left a temp");
}

/// A sparse file of `len` bytes at `path` that starts with `head`.
fn sparse_with_head(path: &Path, head: &[u8], len: u64) {
    let mut file = std::fs::File::create(path).unwrap();
    std::io::Write::write_all(&mut file, head).unwrap();
    file.set_len(len).unwrap();
}

/// A photo or raw is cleaned in memory: past [`super::super::strip_stream::WHOLE_MAX`] it is
/// refused before anything is read whole, with its own code (M1): the strip never ran, so
/// never the strip's "could not remove" line.
#[test]
fn s7_a_photo_past_the_in_memory_bound_is_refused() {
    use super::super::strip_stream::{kind_of_file, Kind, WHOLE_MAX};
    let f = Fix::new(1);
    let size = WHOLE_MAX + 1;
    for (name, head) in [("huge.png", b"\x89PNG\r\n\x1a\n".to_vec()), ("huge.tif", super::super::media_strip::hol277::tiff_photo_with_gps())] {
        let big = f.tmp.path().join(name);
        sparse_with_head(&big, &head, size);
        let ext = name.rsplit('.').next().unwrap();
        let mut probe = std::fs::File::open(&big).unwrap();
        assert_eq!(kind_of_file(&mut probe, ext), Ok(Kind::Whole), "premise: {name} is cleaned in memory");
        let err = seal_store_rename(&big, size, ext, MID, name, AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).unwrap_err();
        assert_eq!(err, ERR_TOO_BIG_TO_CLEAN, "{name}");
        assert!(super::super::strip_stream::too_big_to_clean(&big), "staging says the same of {name}");
    }
    assert!(!f.files_dir_exists(), "no copy, no folder");
}

/// M1 at staging: only a file the pass cleans in memory and past the bound is named; a
/// movie of any size streams, and a file under the bound (or unreadable) is not.
#[test]
fn s7_m1_staging_names_only_what_the_pass_would_refuse_for_its_size() {
    use super::super::media_strip::fixtures::mp4_with_location;
    use super::super::strip_stream::{too_big_to_clean, WHOLE_MAX};
    let f = Fix::new(1);
    let at = |name: &str, head: &[u8], len: u64| {
        let p = f.tmp.path().join(name);
        sparse_with_head(&p, head, len);
        p
    };
    assert!(!too_big_to_clean(&at("movie.mp4", &mp4_with_location(), WHOLE_MAX + 1)), "a movie streams");
    assert!(!too_big_to_clean(&at("photo.png", b"\x89PNG\r\n\x1a\n", WHOLE_MAX)), "at the bound it is cleaned");
    assert!(too_big_to_clean(&at("photo2.png", b"\x89PNG\r\n\x1a\n", WHOLE_MAX + 1)));
    assert!(too_big_to_clean(&at("shot.cr2", b"no format claims these", WHOLE_MAX + 1)), "a raw's name decides");
    assert!(!too_big_to_clean(&at("notes.txt", b"just text", WHOLE_MAX + 1)), "nothing to clean: sent as it is");
    let song = super::super::media_strip::fixtures::sound_with_tags(b"M4A ", true);
    assert!(!too_big_to_clean(&at("book.m4b", &song, WHOLE_MAX + 1)), "a movie of sound streams");
    assert!(!too_big_to_clean(&at("song.bin", &song, WHOLE_MAX + 1)), "by its bytes, under any name");
    // A sound's name over bytes no format claims is refused by the pass at any size, with the
    // strip's own line: no size would let it through.
    let junk = at("broken.m4a", b"not a recording at all", WHOLE_MAX + 1);
    assert!(!too_big_to_clean(&junk));
    let err = seal_store_rename(&junk, WHOLE_MAX + 1, "m4a", MID, "broken.m4a", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).unwrap_err();
    assert_eq!(err, super::super::media_strip::REFUSED);
    assert!(!too_big_to_clean(&f.tmp.path().join("missing.png")));
}

/// L3: a copy that cannot be written for want of disk space reads as the no-space line, the
/// partial copy goes, and nothing else does (another write failure keeps its own words).
#[test]
fn s7_l3_a_full_disk_mid_pass_is_named_and_the_copy_removed() {
    let f = Fix::new(5 * MIB);
    fail_copy_write_for_test(Some((2, std::io::ErrorKind::StorageFull)));
    let err = f.run("bin").map(|_| ()).unwrap_err();
    fail_copy_write_for_test(None);
    assert_eq!(err, ERR_NO_SPACE);
    assert!(f.temps().is_empty(), "the partial copy is removed");
    fail_copy_write_for_test(Some((2, std::io::ErrorKind::PermissionDenied)));
    let err = f.run("bin").map(|_| ()).unwrap_err();
    fail_copy_write_for_test(None);
    assert!(err.starts_with("Failed to read file") && err != ERR_NO_SPACE, "{err}");
}

/// Fix round 2 (N1): a copy whose header cannot be written (a full disk) takes its key row
/// with it, though nothing could read a uid from the torn file.
#[test]
fn s7c_n1_a_copy_whose_header_fails_leaves_no_key_row() {
    let f = Fix::new(2 * MIB);
    let before = f.key_rows();
    super::super::at_rest::fail_header_write_for_test(Some(std::io::ErrorKind::StorageFull));
    let err = f.run("bin").map(|_| ()).unwrap_err();
    super::super::at_rest::fail_header_write_for_test(None);
    assert_eq!(err, ERR_NO_SPACE);
    assert_eq!(f.key_rows(), before, "the copy's key row outlived it");
    assert!(f.temps().is_empty(), "the copy is removed");
}

/// Fix round 2 (F3): once its copy exists a pass counts only what the copy may still grow
/// by. Where sizing allocates the copy whole (NTFS) that is nothing, so free space that
/// already lacks the copy never pays for it twice; on a sparse copy it is what is left.
#[test]
fn s7c_f3_a_pass_counts_only_what_its_copy_may_still_grow_by() {
    struct Whole;
    impl Drop for Whole {
        fn drop(&mut self) {
            super::super::disk_space::allocate_whole_for_test(false);
        }
    }
    let f = Fix::new(6 * MIB);
    let size = f.data.len() as u64;
    let run = |whole: bool| {
        super::super::disk_space::allocate_whole_for_test(whole);
        let need = Arc::new(AtomicU64::new(size));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (n2, s2) = (need.clone(), seen.clone());
        set_chunk_hook(Some(Box::new(move |i| {
            if i != AFTER_PLAN {
                s2.lock().unwrap().push(n2.load(Ordering::SeqCst));
            }
        })));
        seal_store_rename(&f.src, size, "bin", MID, "big.bin", AUTHOR, 1, &AtomicBool::new(false), &need, &|_, _| {}).expect("sealed");
        set_chunk_hook(None);
        std::mem::take(&mut *seen.lock().unwrap())
    };
    let _w = Whole;
    let whole = run(true);
    assert!(whole.len() == 6 && whole.iter().all(|&n| n == 0), "an allocated copy counts nothing more: {whole:?}");
    let sparse = run(false);
    #[cfg(unix)]
    assert!(sparse[1] >= size - 2 * MIB && sparse.windows(2).all(|w| w[1] < w[0]), "a sparse copy counts what is left: {sparse:?}");
    let _ = sparse;
}

/// L3: the OS's own disk-full error is the one the copy names.
#[test]
fn s7_l3_the_os_disk_full_error_reads_as_disk_full() {
    use super::super::at_rest::{is_disk_full, write_error};
    assert!(is_disk_full(&write_error("Failed to write chunk", std::io::Error::from(std::io::ErrorKind::StorageFull))));
    #[cfg(unix)]
    assert!(is_disk_full(&write_error("Failed to write chunk", std::io::Error::from_raw_os_error(libc::ENOSPC))));
    #[cfg(windows)]
    assert!(is_disk_full(&write_error("Failed to write chunk", std::io::Error::from_raw_os_error(112))));
    assert!(!is_disk_full(&write_error("Failed to write chunk", std::io::Error::from(std::io::ErrorKind::PermissionDenied))));
}

/// What the pass decides a large file is: by its bytes first, its name only for bytes no
/// format claims; nothing the send strip would clean passes as plain.
#[test]
fn s7_the_large_pass_reads_a_file_by_its_bytes() {
    use super::super::media_strip::fixtures::{jpeg_with_gps, mp4_with_location, sound_with_tags, webm_with_location};
    use super::super::strip_stream::{kind_of_file, Kind};
    let kind = |data: Vec<u8>, ext: &str| kind_of_file(&mut std::io::Cursor::new(data), ext).unwrap();
    assert_eq!(kind(mp4_with_location(), "bin"), Kind::Movie, "a video under any name");
    assert_eq!(kind(webm_with_location(), "dat"), Kind::Movie);
    assert_eq!(kind(jpeg_with_gps(1), "bin"), Kind::Whole, "a photo under any name");
    assert_eq!(kind(super::super::media_strip::hol277::tiff_photo_with_gps(), "bin"), Kind::Whole);
    assert_eq!(kind(sound_with_tags(b"M4A ", true), "bin"), Kind::Sound, "a movie of sound streams through its own strip");
    assert_eq!(kind(sound_with_tags(b"M4A ", true), "m4b"), Kind::Sound);
    assert_eq!(kind(b"just some text".to_vec(), "m4a"), Kind::Refused, "a sound's name over unclaimed bytes");
    assert_eq!(kind(sound_with_tags(b"M4A ", true), "mp4"), Kind::Movie, "under a video's name, cleaned as one");
    assert_eq!(kind(b"just some text".to_vec(), "txt"), Kind::Plain);
    assert_eq!(kind(b"just some text".to_vec(), "mov"), Kind::Movie, "a video's name decides unclaimed bytes");
    assert_eq!(kind(b"just some text".to_vec(), "cr2"), Kind::Whole, "a raw's name always goes to the raw clean");
}

fn large_mp4() -> Vec<u8> {
    let pad = 2 * MIB as usize + 333;
    let mut v = super::super::media_strip::fixtures::mp4_with_location_padded(pad as u32);
    v.resize(v.len() + pad, 0);
    v
}

fn holds(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// S7b's interface: the pass seals, stores and names the STRIPPED file, whose length is the
/// plan's (a GIF shrinks), and nothing of the location reaches the blob or our copy.
#[test]
fn s7_a_large_video_is_stripped_in_the_one_pass() {
    let f = Fix::new(1);
    let gif = super::super::media_strip::fixtures::gif_with_location();
    for (ext, data) in [("mp4", large_mp4()), ("gif", gif)] {
        let src = f.tmp.path().join(format!("clip.{ext}"));
        std::fs::write(&src, &data).unwrap();
        let name = format!("clip.{ext}");
        let want = super::super::media_strip::strip_for_send(ext, data.clone()).expect("the in-RAM strip");
        assert!(holds(&data, super::super::media_strip::fixtures::LOCATION) && !holds(&want, super::super::media_strip::fixtures::LOCATION));
        if ext == "gif" {
            assert_ne!(want.len(), data.len(), "premise: this strip changes the length");
        }
        let mut l = seal_store_rename(&src, data.len() as u64, ext, MID, &name, AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).expect(ext);
        l.take_copy().keep().expect("kept");
        assert_eq!(super::super::at_rest::read_all(&l.at_rest_path).unwrap(), want, "{ext}: our copy is the stripped file");
        assert_eq!(l.size, want.len() as u64, "{ext}: the size is the plan's");
        assert_eq!(l.sha256, super::super::file_commit::sha256_hex(&want), "{ext}: the file id hashes what is sent");
        let s = &l.sealed.sealed;
        assert_eq!(s.size, want.len() as u64);
        let op = blob::BlobOpener::new(&s.id, &s.key, &s.prefix, s.size, s.index.as_bytes().to_vec()).unwrap();
        assert_eq!(op.reseal_matches(&want[..]).unwrap(), s.plain_sha256, "{ext}: the blob seals the stripped bytes");
        assert_eq!(l.file_id, super::super::file_commit::file_id_for(&super::super::file_commit::FileCommit {
            author: AUTHOR, mid: MID, size: want.len() as u64, sha256: &l.sha256, name: &name, ext, vthumb: None,
        }));
    }
}

/// 2.5: the pass never holds a large video whole: planning, stripping, sealing and storing
/// a 64 MiB movie with a location stays under 8 MiB of heap (H15 proves the whole path on
/// 3 GiB; this runs on every platform, every commit).
#[test]
fn s7_the_large_pass_holds_a_large_video_in_bounded_memory() {
    use super::super::media_strip::fixtures::{mp4_with_location, mp4_with_location_padded, LOCATION};
    let f = Fix::new(1);
    let size = 64 * MIB;
    let src = f.tmp.path().join("clip.mp4");
    {
        use std::io::Write;
        let pad = size - mp4_with_location().len() as u64;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&src).unwrap());
        w.write_all(&mp4_with_location_padded(pad as u32)).unwrap();
        let zeros = vec![0u8; MIB as usize];
        let mut left = pad;
        while left > 0 {
            let n = left.min(MIB) as usize;
            w.write_all(&zeros[..n]).unwrap();
            left -= n as u64;
        }
    }
    assert_eq!(std::fs::metadata(&src).unwrap().len(), size, "premise: the movie ends where its boxes do");
    let (sealed, peak) = crate::test_alloc::peak_during(|| {
        seal_store_rename(&src, size, "mp4", MID, "clip.mp4", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {})
    });
    let mut l = sealed.expect("sealed");
    assert!(peak < 8 * MIB as usize, "the pass held {peak} bytes of a {size}-byte movie");
    l.take_copy().keep().expect("kept");
    let mut r = super::super::at_rest::Reader::open(&l.at_rest_path).unwrap();
    let mut head = vec![0u8; 4096];
    std::io::Read::read_exact(&mut r, &mut head).unwrap();
    assert!(!holds(&head, LOCATION), "the location left with the movie");
}

/// HOL-SEC-287's sound strip streams: a 64 MiB recording, its place after its samples, goes
/// through the pass in bounded memory and leaves without its place, its device or its
/// capture keys, its tags kept and every byte where it was (past the in-memory bound too:
/// harness `s7_a_recording_past_the_clean_bound_goes_through_our_node_stripped`).
#[test]
fn s7_the_large_pass_holds_a_large_recording_in_bounded_memory() {
    use super::super::media_strip::fixtures::{bx, full, sound_with_tags, LOCATION, SONG_TITLE};
    use super::super::strip_stream::too_big_to_clean;
    let f = Fix::new(1);
    let mut head = sound_with_tags(b"M4A ", true);
    let mdat = head.windows(4).rposition(|w| w == b"mdat").unwrap() - 4;
    let samples = 64 * MIB;
    let grown = u32::from_be_bytes(head[mdat..mdat + 4].try_into().unwrap()) as u64 + samples;
    head[mdat..mdat + 4].copy_from_slice(&(grown as u32).to_be_bytes());
    let tail = bx(b"udta", &full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0; 14], b"earth\0"].concat()));
    let size = head.len() as u64 + samples + tail.len() as u64;
    let src = f.tmp.path().join("book.m4b");
    {
        use std::io::{Seek, Write};
        let mut file = std::fs::File::create(&src).unwrap();
        file.write_all(&head).unwrap();
        file.seek(std::io::SeekFrom::Start(head.len() as u64 + samples)).unwrap();
        file.write_all(&tail).unwrap();
    }
    assert!(!too_big_to_clean(&src), "premise: staged");
    let (sealed, peak) = crate::test_alloc::peak_during(|| {
        seal_store_rename(&src, size, "m4b", MID, "book.m4b", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {})
    });
    let mut l = sealed.expect("sealed");
    assert!(peak < 8 * MIB as usize, "the pass held {peak} bytes of a {size}-byte recording");
    assert_eq!(l.size, size, "a recording keeps every byte where it was");
    l.take_copy().keep().expect("kept");
    let mut r = super::super::at_rest::Reader::open(&l.at_rest_path).unwrap();
    let mut got_head = vec![0u8; head.len()];
    std::io::Read::read_exact(&mut r, &mut got_head).unwrap();
    std::io::Seek::seek(&mut r, std::io::SeekFrom::Start(size - tail.len() as u64)).unwrap();
    let mut got_tail = vec![0u8; tail.len()];
    std::io::Read::read_exact(&mut r, &mut got_tail).unwrap();
    for (what, b) in [("head", &got_head), ("tail", &got_tail)] {
        assert!(!holds(b, LOCATION) && !holds(b, b"loci") && !holds(b, b"\xA9xyz"), "{what}: the place left with it");
    }
    assert!(!holds(&got_head, b"PHONE-MODEL") && !holds(&got_head, b"com.apple.quicktime.location"), "the device and the key list's place");
    assert!(holds(&got_head, SONG_TITLE) && holds(&got_head, b"COVER"), "the tags stay");
}

/// A recording's copy must re-walk clean on its own: a source given a place after its plan,
/// its length, time and inode kept (only the re-walk can tell), is removed and refused.
#[test]
fn s7_a_recording_copy_that_does_not_rewalk_clean_is_removed_and_refused() {
    use super::super::media_strip::fixtures::{bx, sound_with_tags, undated, LOCATION};
    let f = Fix::new(1);
    let data = [sound_with_tags(b"M4A ", false), bx(b"udta", &bx(b"\xA9abc", &[&[0, 17, 0x15, 0xC7][..], LOCATION].concat()))].concat();
    assert!(super::super::media_strip::strip_for_send("m4a", data.clone()).is_ok_and(|b| b == undated(&data)), "premise: only its times to strip");
    let src = f.tmp.path().join("song.m4a");
    std::fs::write(&src, &data).unwrap();
    let s2 = src.clone();
    set_chunk_hook(Some(Box::new(move |i| {
        if i != AFTER_PLAN {
            return;
        }
        // A box the plan left alone now names a place.
        let mut b = std::fs::read(&s2).unwrap();
        let at = b.windows(4).position(|w| w == b"\xA9abc").expect("premise: the box");
        b[at..at + 4].copy_from_slice(b"\xA9xyz");
        let when = std::fs::metadata(&s2).unwrap().modified().unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&s2).unwrap();
        std::io::Write::write_all(&mut file, &b).unwrap();
        file.set_modified(when).unwrap();
    })));
    let before = source_id(&src).unwrap();
    let err = seal_store_rename(&src, data.len() as u64, "m4a", MID, "song.m4a", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).unwrap_err();
    assert_eq!(source_id(&src).unwrap(), before, "premise: the change is invisible to the source check");
    assert_eq!(err, super::super::media_strip::REFUSED);
    assert!(f.temps().is_empty(), "the refused copy is removed");
}

/// The copy must re-walk clean on its own: a source whose track handler changed under its
/// plan with its length, time and inode kept (only the re-walk can tell) is removed and refused.
#[test]
fn s7_a_copy_that_does_not_rewalk_clean_is_removed_and_refused() {
    let f = Fix::new(1);
    let data = large_mp4();
    let src = f.tmp.path().join("clip.mp4");
    std::fs::write(&src, &data).unwrap();
    let total = data.len() as u64;
    let s2 = src.clone();
    set_chunk_hook(Some(Box::new(move |i| {
        if i != AFTER_PLAN {
            return;
        }
        // The video track turns into a timed-metadata track the plan never zeroed.
        let mut b = std::fs::read(&s2).unwrap();
        let at = b.windows(4).position(|w| w == b"vide").expect("premise: a video handler");
        b[at..at + 4].copy_from_slice(b"meta");
        let when = std::fs::metadata(&s2).unwrap().modified().unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&s2).unwrap();
        std::io::Write::write_all(&mut file, &b).unwrap();
        file.set_modified(when).unwrap();
    })));
    let before = source_id(&src).unwrap();
    let err = seal_store_rename(&src, total, "mp4", MID, "clip.mp4", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).unwrap_err();
    assert_eq!(source_id(&src).unwrap(), before, "premise: the change is invisible to the source check");
    assert_eq!(err, super::super::media_strip::REFUSED);
    assert!(f.temps().is_empty(), "the refused copy is removed");
}

#[test]
fn s7_a_wipe_during_the_large_pass_returns_at_once_and_writes_nothing_after() {
    let f = Fix::new(6 * MIB);
    set_chunk_hook(Some(Box::new(|i| {
        if i == 1 {
            let t = std::time::Instant::now();
            stop_for_wipe();
            assert!(t.elapsed() < std::time::Duration::from_millis(50), "the wipe only signals");
        }
    })));
    let err = f.run("bin").unwrap_err();
    assert_eq!(err, "stopped");
    let temps = f.temps();
    assert_eq!(temps.len(), 1, "the pass deletes nothing itself (the wipe owns deletion)");
    let mut w = super::super::at_rest::Writer::open_existing(&temps[0], f.data.len() as u64).unwrap();
    let present = w.present_chunks().unwrap();
    assert_eq!(present.iter().filter(|p| **p).count(), 2, "no chunk after the wipe: {present:?}");
    assert!(std::fs::read_dir(super::super::file_transfer::files_dir()).unwrap().count() == 1, "no rename");
}

#[test]
fn s7_a_pass_temp_an_earlier_process_left_is_swept_and_a_live_one_stays() {
    let f = Fix::new(MIB);
    let dir = super::super::file_transfer::files_dir();
    let make = |name: &str| {
        let p = dir.join(name);
        drop(super::super::at_rest::Writer::create(&p, CHUNK_PLAIN as u32, 10).unwrap());
        p
    };
    let (orphan, live) = (make(".send_aa.tmp"), make(".send_bb.tmp"));
    let other = make(".stream_send_cc.tmp");
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&orphan).unwrap().set_modified(hour_ago).unwrap();
    std::fs::File::options().write(true).open(&other).unwrap().set_modified(hour_ago).unwrap();
    assert_eq!(f.key_rows(), 3);
    let boot = std::time::SystemTime::now() - Duration::from_secs(60);
    assert_eq!(sweep_orphan_temps(&dir, boot), 1);
    assert!(!orphan.exists(), "the earlier process's temp is gone");
    assert!(live.exists(), "a temp written since the boot may be a live pass");
    assert!(other.exists(), "only the pass's own temp shape");
    assert_eq!(f.key_rows(), 2, "its key row went with it");
}

#[test]
fn s7_a_large_pass_started_after_a_wipe_creates_no_folder_and_no_key_row() {
    let f = Fix::new(2 * MIB);
    stop_for_wipe();
    assert_eq!(f.run("bin").unwrap_err(), "stopped");
    assert!(!f.files_dir_exists(), "no folder was made");
    assert_eq!(f.key_rows(), 0);
}

fn src_of(rel: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(rel)).unwrap().replace("\r\n", "\n")
}

fn body_of<'a>(s: &'a str, start: &str) -> &'a str {
    let at = s.find(start).unwrap_or_else(|| panic!("{start}"));
    let rest = &s[at..];
    &rest[..rest.find("\n}\n").map_or(rest.len(), |e| e + 2)]
}

/// U13/U18/U19 source guards.
#[test]
fn s7_large_send_source_guards() {
    let ls = src_of("node/large_send.rs");
    let pass = body_of(&ls, "pub(crate) fn seal_store_rename(");
    for whole in ["read_all(", "fs::read(", "read_to_end", "Vec::with_capacity(size"] {
        assert!(!pass.contains(whole), "the large pass never reads a file whole ({whole})");
    }
    let fh = src_of("node/file_handler.rs");
    let send = body_of(&fh, "pub(crate) async fn handle_send_file(");
    let branch = &send[send.find("Only our own storage node carries a file past the limit (MR-2)").expect("the branch")..];
    let large = body_of(&fh, "async fn start_large_send(");
    let at = |what: &str| large.find(what).unwrap_or_else(|| panic!("{what} in start_large_send"));
    assert!(at("large_send::begin(") < at("next_send_stamp_us()"), "a send takes its place before its row can be seen");
    assert!(at("next_send_stamp_us()") < at("large_send_add("), "the stamp is taken at the branch, before any spawn");
    assert!(at("large_send_add(") < at("large_send::start("), "the row is committed before the pass starts");
    assert!(send.find("start_large_send(").unwrap() < send.find("read_for_send").unwrap(), "the branch comes before the whole-file read");
    // MR-2: the size is read from the header alone, the 0.14.4 refusal follows the branch,
    // and the branch takes only a DM with a node of ours.
    let head = &send[..send.find("start_large_send(").unwrap()];
    assert!(head.contains("let over = file_over_limit(path, max_size);"), "the branch sizes by the header");
    assert!(head.contains("(Some(peer), None, Some(size)) = (peer_id.as_ref(), server_id.as_ref(), over)"), "DMs only");
    assert!(head.contains("large_send::has_own_node("), "only with a node of ours");
    assert!(branch.contains("if let Some(len) = over {"), "everything else over the limit is refused");
    let wipe = src_of("api/wipe.rs");
    assert!(wipe.contains("blob_place::stop_for_wipe()") && wipe.contains("large_send::stop_for_wipe()"), "the wipe stops both stages");
    let fetch = src_of("node/fetch.rs");
    assert!(!fetch.contains("blob_place") && !fetch.contains("large_send") && !fetch.contains("large_resume"), "the push fetch never places or seals");
    // A sealed source (a send copy) is sized by its plaintext, at the branch and in the pass.
    assert!(body_of(&ls, "async fn pass(").contains("source_len(") && !body_of(&ls, "async fn pass(").contains("metadata("), "the pass sizes by plaintext");
    let swarm = src_of("node/swarm.rs");
    assert!(swarm.contains("large_send::sweep_orphan_temps_at_boot(&files_dir)"), "the startup sweep takes the pass's orphan temps");
    let started = swarm.find("large_resume::node_started(").expect("a loop says it runs");
    let ticks: Vec<_> = swarm.match_indices("large_resume::tick(").collect();
    assert!(ticks.len() == 2 && ticks.iter().all(|(at, _)| *at > started), "the main node alone takes up interrupted sends, on its timer and the floor");
    let scan = src_of("node/hbp_client_scan.rs");
    assert!(scan.contains("blob_place.rs") && scan.contains("large_send.rs") && scan.contains("large_resume.rs"), "all three files join the log scan");
}

/// Every non-test source file under `src/node`, as (file name, text).
fn node_sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.ends_with(".rs") || name.ends_with("_tests.rs") || name == "test_harness.rs" || name == "blobd_fixture.rs" {
            continue;
        }
        out.push((name, std::fs::read_to_string(e.path()).unwrap().replace("\r\n", "\n")));
    }
    out
}

/// U18: one uploader. Only the placer opens a watched upload or aborts one on our node.
#[test]
fn s7_only_the_placer_uploads_or_aborts() {
    for (name, text) in node_sources() {
        for call in [".put_observed(", ".abort_multipart("] {
            if name != "blob_place.rs" && name != "hbp_client.rs" {
                assert!(!text.contains(call), "{name} calls {call}: only blob_place places");
            }
        }
    }
}

/// U17 (Vitalik, Q2): a friend's node is never probed in the background. The only health
/// probe is the owner's, of its own node.
#[test]
fn s7_the_friend_side_never_probes() {
    for (name, text) in node_sources() {
        for (i, line) in text.lines().enumerate() {
            if !line.contains("probe_health(") || line.contains("fn probe_health(") || line.trim_start().starts_with("//") {
                continue;
            }
            match name.as_str() {
                "blob_place.rs" => assert!(line.contains("own: true"), "{name}:{}: probes only our own node", i + 1),
                "node_offer_wire.rs" => assert!(line.contains("blob_place::probe_health("), "{name}:{}: the owner probe only", i + 1),
                _ => panic!("{name}:{} probes a node's health", i + 1),
            }
        }
    }
}

/// QL1 (F18a): no release build turns on the floor override.
#[test]
fn s7_no_release_path_enables_the_floor_override() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let mut files: Vec<std::path::PathBuf> = [
        "scripts/build_release.ps1",
        "scripts/build_linux_release.sh",
        "scripts/build_macos_release.sh",
        "scripts/build_ios_release.sh",
        "scripts/publish_flatpak_repo.sh",
        "flatpak/com.anonlisten.Hollow.yml",
        "rust/hollow_core/cargokit.yaml",
        "android/app/build.gradle",
        "android/app/build.gradle.kts",
    ]
    .iter()
    .map(|p| repo.join(p))
    .filter(|p| p.exists())
    .collect();
    for e in std::fs::read_dir(repo.join(".github").join("workflows")).unwrap().flatten() {
        files.push(e.path());
    }
    assert!(files.len() >= 8, "the release paths are where this test looks: {files:?}");
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        assert!(!text.contains("test-relay-floor"), "{} builds with the floor override", f.display());
    }
    let cargo = std::fs::read_to_string(repo.join("rust/hollow_core/Cargo.toml")).unwrap();
    let default = cargo.lines().find(|l| l.trim_start().starts_with("default")).unwrap_or_default();
    assert!(!default.contains("test-relay-floor"), "the override is never a default feature");
}

/// U15: a node-only header never carries a key, inline bytes or a stream, to any device in
/// any state; the two header shapes it can take build with no key and no bytes.
#[test]
fn s7_the_large_header_carries_no_key_bytes_or_stream() {
    use super::super::file_handler::{dm_bytes_way, DmBytes};
    for reachable in [false, true] {
        for is_image in [false, true] {
            for declines in [false, true] {
                let way = dm_bytes_way(reachable, true, is_image, declines);
                assert!(matches!(way, DmBytes::MetaOnly | DmBytes::OfflineMeta), "{reachable} {is_image} {declines}: {way:?}");
            }
        }
    }
    assert_eq!(dm_bytes_way(true, false, false, false), DmBytes::Stream, "an ordinary file still streams");
    assert_eq!(dm_bytes_way(false, false, true, false), DmBytes::OfflineImage, "a small photo still rides inline");
    let fh = src_of("node/file_handler.rs");
    let meta = body_of(&fh, "async fn send_offline_dm_file_meta(");
    assert!(meta.contains("None, None, None,"), "the offline header has no key and no bytes");
    let only = &fh[fh.find("if bytes_way == DmBytes::MetaOnly").expect("the metadata-only arm")..];
    let only = &only[..only.find("} else if").unwrap()];
    assert!(only.contains("None, None, None,") && !only.contains("aes_key"), "the reachable header has no key and no bytes");
}


/// REVIEW (S7 code review, F1): a source sealed at rest (a file of our data root sent again)
/// is larger on disk than the plaintext it holds; the pass sizes it by that plaintext and
/// compares its on-disk length only through `source_id`, so it is never refused as changed.
#[test]
fn s7_rev_a_sealed_source_passes_the_large_pass() {
    let f = Fix::new(3 * MIB + 5);
    let sealed = f.tmp.path().join("sealed.bin");
    super::super::at_rest::write_all(&sealed, &f.data).unwrap();
    // What `pass` hands the pass: the plaintext the file holds, not its length on disk.
    let size = source_len(&sealed).unwrap();
    assert!(std::fs::metadata(&sealed).unwrap().len() > size, "premise: the source is sealed");
    let got = seal_store_rename(&sealed, size, "bin", MID, "big.bin", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {});
    assert!(got.is_ok(), "the sealed source was refused: {:?}", got.err());
    let mut l = got.unwrap();
    assert_eq!(l.size, f.data.len() as u64);
    l.take_copy().keep().expect("kept");
    assert_eq!(super::super::at_rest::read_all(&l.at_rest_path).unwrap(), f.data, "our copy holds the plaintext");
}

/// REVIEW 5: a pass whose re-entry never lands (the loop gone after a swarm restart, the app
/// quitting after the pass, a crash) leaves no copy behind under the file id: the copy keeps
/// its temp name until the post's rows are written, and a dropped pass removes it.
#[test]
fn s7_rev_a_lost_reentry_leaves_no_copy() {
    let f = Fix::new(3 * MIB + 5);
    let sealed = f.run("bin").expect("sealed");
    let fid = sealed.file_id.clone();
    drop(sealed);
    let left: Vec<_> = std::fs::read_dir(super::super::file_transfer::files_dir()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "a lost re-entry left {left:?} (file id {fid})");
    assert_eq!(f.key_rows(), 0, "and no key row");
    // After a wipe the pass deletes nothing (the wipe owns deletion).
    let sealed = f.run("bin").expect("sealed");
    stop_for_wipe();
    drop(sealed);
    assert_eq!(f.temps().len(), 1, "a dropped pass after a wipe removes nothing");
}

/// Review F1 (B/rev-sound): two equal-length recorder values trade places after the plan,
/// length, time and inode kept. The plan freed the old slots and blanked the key names, so
/// the location value sits in a slot the plan keeps: the copy's re-walk reads the values
/// too, and refuses it.
#[test]
fn s7_a_recording_whose_values_moved_after_the_plan_is_refused() {
    use super::super::media_strip::fixtures::{sound_with_tags, LOCATION, SONG_TITLE};
    let f = Fix::new(1);
    let data = sound_with_tags(b"M4A ", true);
    // The recorder's `ilst`: item 1 (the location) and item 3 (the title), equally long.
    let ilst = data.windows(4).rposition(|w| w == b"ilst").unwrap() - 4;
    let item = |at: usize| (at, u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize);
    let (i1, l1) = item(ilst + 8);
    let (i2, l2) = item(i1 + l1);
    let (i3, l3) = item(i2 + l2);
    assert_eq!(l1, l3, "premise: equal lengths");
    assert!(holds(&data[i1..i1 + l1], LOCATION) && holds(&data[i3..i3 + l3], SONG_TITLE), "premise");
    let src = f.tmp.path().join("memo.m4a");
    std::fs::write(&src, &data).unwrap();
    let s2 = src.clone();
    set_chunk_hook(Some(Box::new(move |i| {
        if i != AFTER_PLAN {
            return;
        }
        let mut b = std::fs::read(&s2).unwrap();
        let (first, third) = (b[i1..i1 + l1].to_vec(), b[i3..i3 + l3].to_vec());
        b[i1..i1 + l1].copy_from_slice(&third);
        b[i3..i3 + l3].copy_from_slice(&first);
        let when = std::fs::metadata(&s2).unwrap().modified().unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&s2).unwrap();
        std::io::Write::write_all(&mut file, &b).unwrap();
        file.set_modified(when).unwrap();
    })));
    let before = source_id(&src).unwrap();
    let err = seal_store_rename(&src, data.len() as u64, "m4a", MID, "memo.m4a", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).map(|_| ()).unwrap_err();
    set_chunk_hook(None);
    assert_eq!(source_id(&src).unwrap(), before, "premise: the change is invisible to the source check");
    assert_eq!(err, super::super::media_strip::REFUSED);
    assert!(f.temps().is_empty(), "the refused copy is removed");
}

/// Review F2: a file read as plain (nothing to clean) that becomes a located recording after
/// the plan, its length, time and inode kept: the copy is judged again, and refused.
#[test]
fn s7_a_plain_file_that_becomes_a_recording_after_the_plan_is_refused() {
    use super::super::media_strip::fixtures::sound_with_tags;
    let f = Fix::new(1);
    let mut rec = sound_with_tags(b"M4A ", true);
    let n = rec.len() + 64;
    rec.resize(n, 0);
    let src = f.tmp.path().join("clip.bin");
    std::fs::write(&src, vec![b'x'; n]).unwrap();
    let s2 = src.clone();
    set_chunk_hook(Some(Box::new(move |i| {
        if i != AFTER_PLAN {
            return;
        }
        let when = std::fs::metadata(&s2).unwrap().modified().unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&s2).unwrap();
        std::io::Write::write_all(&mut file, &rec).unwrap();
        file.set_modified(when).unwrap();
    })));
    let err = seal_store_rename(&src, n as u64, "bin", MID, "clip.bin", AUTHOR, 1, &AtomicBool::new(false), &AtomicU64::new(0), &|_, _| {}).map(|_| ()).unwrap_err();
    set_chunk_hook(None);
    assert_eq!(err, super::super::media_strip::REFUSED);
    assert!(f.temps().is_empty(), "the refused copy is removed");
}

/// The event loop waits while a large copy takes its name, so its bytes are on disk before
/// the pass, which nobody waits for, ends.
#[test]
fn a_large_copy_is_synced_in_its_pass() {
    use crate::storage::durable::steps::{self, Step};
    let f = Fix::new(3 << 20);
    steps::take();
    let sealed = f.run("bin");
    let synced = steps::take();
    assert!(sealed.is_ok() && synced.len() == 1 && synced[0].0 == Step::Bytes && synced[0].1.starts_with(TEMP_PREFIX), "{synced:?}");
}
