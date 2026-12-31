use super::*;
use crate::node::at_rest;

const PASS: &str = "7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";
const ME: &str = "me-master";
const KB: u64 = 1024;
const HOUR: i64 = 3_600_000;

struct Fx {
    _dir: crate::test_tmp::TestDir,
    root: PathBuf,
    db: String,
}

/// A data root with its database and key ring; the caller holds `guard()`.
fn fx() -> Fx {
    let dir = crate::test_tmp::tempdir().expect("tempdir");
    let root = canon(dir.path());
    for d in ["files", "vault_cache", "audio_cache"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let db = root.join("messages.db").to_string_lossy().to_string();
    drop(MessageStore::open(&db, PASS).expect("create db"));
    at_rest::reset_for_test();
    at_rest::init(&db, PASS).expect("ring");
    Fx { _dir: dir, root, db }
}

fn guard() -> std::sync::MutexGuard<'static, ()> {
    crate::node::resolver::test_lock()
}

impl Fx {
    fn store(&self) -> MessageStore {
        MessageStore::open(&self.db, PASS).expect("store")
    }

    /// A completed file row with `len` bytes sealed at `files/{fid}.bin`.
    fn file(&self, s: &MessageStore, fid: &str, ctx: (&str, &str), sender: &str, mine: bool, len: u64) -> PathBuf {
        self.file_declared(s, fid, ctx, sender, mine, len, len)
    }

    #[allow(clippy::too_many_arguments)]
    fn file_declared(&self, s: &MessageStore, fid: &str, ctx: (&str, &str), sender: &str, mine: bool, declared: u64, len: u64) -> PathBuf {
        s.insert_file_metadata(fid, "x.bin", "bin", "application/octet-stream", declared, 1, false, None, None,
            Some(&format!("m-{fid}")), ctx.0, ctx.1, sender, mine, 1_000, None, None, None).expect("row");
        let p = self.root.join("files").join(format!("{fid}.bin"));
        at_rest::write_all(&p, &vec![7u8; len as usize]).expect("write");
        s.mark_file_complete(fid, &p.to_string_lossy()).expect("complete");
        p
    }

    fn ctx(&self, now: i64) -> PassCtx {
        PassCtx {
            root: self.root.clone(),
            db_path: self.db.clone(),
            passphrase: PASS.to_string(),
            master: ME.to_string(),
            busy: HashSet::new(),
            first_after_boot: false,
            draining: false,
            now_ms: now,
        }
    }
}

const CHAN: (&str, &str) = ("channel", "srv:chan");

fn later() -> i64 {
    now_ms() + 2 * HOUR
}

fn cand(id: &str, lru: i64, bytes: u64) -> Candidate {
    Candidate {
        key: MediaKey::File(id.into()),
        lru_ms: lru,
        bytes,
        item: Item::Cache { path: PathBuf::from(id) },
    }
}

fn ids(p: &Plan) -> Vec<String> {
    p.take.iter().map(|c| match &c.key { MediaKey::File(s) => s.clone(), k => format!("{k:?}") }).collect()
}

// ── pure ─────────────────────────────────────────────────────────────────

#[test]
fn s10_plan_stops_at_ninety_percent() {
    let c = vec![cand("a", 1, 40), cand("b", 2, 40), cand("c", 3, 40)];
    let p = plan(Some(100), c, &HashSet::new(), 10 * HOUR, false);
    assert_eq!(p.used, 120);
    assert_eq!(ids(&p), vec!["a"], "120 -> 80 is under 90: one file goes, oldest first");
    assert!(!p.more);
    let under = plan(Some(130), vec![cand("a", 1, 40), cand("b", 2, 40), cand("c", 3, 40)], &HashSet::new(), 10 * HOUR, false);
    assert!(under.take.is_empty(), "under the limit nothing goes");
}

#[test]
fn s10_plan_bounded_per_pass() {
    let many: Vec<_> = (0..200).map(|i| cand(&format!("f{i:03}"), i, 1)).collect();
    let p = plan(Some(10), many, &HashSet::new(), 10 * HOUR, false);
    assert_eq!(p.take.len(), PER_PASS_FILES);
    assert!(p.more, "still over: ask for the next pass");
    let big: Vec<_> = (0..4).map(|i| cand(&format!("g{i}"), i, 3 << 30)).collect();
    let p = plan(Some(1), big, &HashSet::new(), 10 * HOUR, false);
    assert_eq!(p.take.len(), 2, "the second file passes 4 GiB, the third waits");
    assert!(p.more);
}

#[test]
fn s10_draining_pass_goes_on_to_target() {
    let c = || vec![cand("a", 1, 40), cand("b", 2, 55)];
    assert!(plan(Some(100), c(), &HashSet::new(), 10 * HOUR, false).take.is_empty());
    assert_eq!(ids(&plan(Some(100), c(), &HashSet::new(), 10 * HOUR, true)), vec!["a"]);
}

#[test]
fn s10_no_limit_plans_nothing() {
    let p = plan(None, vec![cand("a", 1, u64::MAX / 4)], &HashSet::new(), 10 * HOUR, false);
    assert!(p.take.is_empty());
    assert_eq!(limit_mb(Some("none")), None);
}

#[test]
fn s10_plan_skips_exempt_in_use_and_fresh_views() {
    let now = 10 * HOUR;
    let c = vec![cand("busy", 1, 50), cand("fresh", now - VIEW_GRACE_MS + 1, 50), cand("old", 2, 50)];
    let busy = HashSet::from([MediaKey::File("busy".into())]);
    let p = plan(Some(60), c, &busy, now, false);
    assert_eq!(ids(&p), vec!["old"], "in use and shown within the grace both stay");
}

#[test]
fn s10_platform_default_phone_10_desktop_25() {
    let want = if cfg!(any(target_os = "ios", target_os = "android")) { 10240 } else { 25600 };
    assert_eq!(platform_default_mb(), want);
    assert_eq!(limit_mb(None), Some(want));
    assert_eq!(limit_mb(Some("garbage")), Some(want));
    assert_eq!(limit_mb(Some("0")), Some(want));
    assert_eq!(limit_mb(Some("1")), Some(1), "an off-menu value is honoured as itself");
}

#[test]
fn s10_migrated_cap_rounds_up_never_stricter() {
    assert_eq!(migrated_cap_mb(Some("512")), Some(2048));
    assert_eq!(migrated_cap_mb(Some("2047")), Some(2048));
    assert_eq!(migrated_cap_mb(Some("2049")), Some(5120));
    assert_eq!(migrated_cap_mb(None), None);
    assert_eq!(migrated_cap_mb(Some("x")), None);
    let d = platform_default_mb();
    assert_eq!(migrated_cap_mb(Some(&d.to_string())), None, "at the default: the default");
    assert_eq!(migrated_cap_mb(Some(&(d - 1).to_string())), None, "rounds up to the default itself");
    assert_eq!(migrated_cap_mb(Some("51200")), None);
}

#[test]
fn s10_migration_maps_old_cap_once() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(OLD_FILES_CAP, "1500").unwrap();
    s.save_setting(OLD_VAULT_CAP, "1024").unwrap();
    migrate_old_caps(&s).unwrap();
    assert_eq!(s.load_setting(SETTING).unwrap().as_deref(), Some("2048"));
    assert_eq!(s.load_setting(OLD_FILES_CAP).unwrap(), None);
    assert_eq!(s.load_setting(OLD_VAULT_CAP).unwrap(), None);
    s.save_setting(SETTING, "none").unwrap();
    s.save_setting(OLD_FILES_CAP, "600").unwrap();
    migrate_old_caps(&s).unwrap();
    assert_eq!(s.load_setting(SETTING).unwrap().as_deref(), Some("none"), "runs once");
}

#[test]
fn s10_audio_trim_age_then_size_and_shape() {
    let now = 100 * 24 * HOUR;
    let p = |n: &str| PathBuf::from(format!("/a/{n}"));
    let entries = vec![
        (p("0a1b2c3d_18f00.wav"), now - 31 * 24 * HOUR, 10),
        (p("0a1b2c3e_18f01.wav"), now - HOUR, 10),
        (p("notes.wav.tmp"), now - 40 * 24 * HOUR, 10),
        (p(".0a1b_1.wav"), now - 40 * 24 * HOUR, 10),
        (p("0a1b2c3f_18f02.wav"), now - 60_000, 10),
    ];
    assert_eq!(audio_trim(entries, now), vec![p("0a1b2c3d_18f00.wav")]);
    let big: Vec<_> = (0..3).map(|i| (p(&format!("a{i}_1.wav")), now - (10 - i) * HOUR, 300 * MB)).collect();
    assert_eq!(audio_trim(big, now), vec![p("a0_1.wav"), p("a1_1.wav")], "oldest go until under 512 MB");
}

#[test]
fn s10_key_for_matches_canonical_and_stored() {
    let dir = crate::test_tmp::tempdir().unwrap();
    let raw = dir.path().to_path_buf();
    std::fs::create_dir_all(raw.join("files")).unwrap();
    std::fs::create_dir_all(raw.join("vault_cache")).unwrap();
    let p = raw.join("files").join("abc-123.jpg");
    std::fs::write(&p, b"x").unwrap();
    assert_eq!(key_for(&raw, &p), MediaKey::File("abc-123".into()));
    assert_eq!(key_for(&canon(&raw), &canon(&p)), MediaKey::File("abc-123".into()));
    let cid = "c0ffee11".repeat(8);
    assert_eq!(key_for(&raw, &raw.join("vault_cache").join(format!("{cid}.mp4"))), MediaKey::Content(cid));
    assert!(matches!(key_for(&raw, &raw.join("vault_cache").join("Movie.mp4")), MediaKey::Path(_)), "a sender's name is not a content id");
    assert!(matches!(key_for(&raw, &raw.join("files").join("abc-123.jpg.0011223344556677.hfe.tmp")), MediaKey::Path(_)));
    assert!(matches!(key_for(&raw, &raw.join("files").join("x.thumb.webp")), MediaKey::Path(_)));
}

#[test]
fn s10_pass_gate_single_flight() {
    let g = PassGate::default();
    let first = g.try_start().expect("first");
    assert!(g.try_start().is_none());
    assert!(g.take_again(), "the refused trigger asks for one more");
    assert!(!g.take_again());
    drop(first);
    assert!(g.try_start().is_some());
    let other = PassGate::default();
    let _a = g.try_start();
    assert!(other.try_start().is_some(), "each node owns its gate");
}

#[test]
fn s10_a_removed_siblings_legacy_post_is_never_counted() {
    use crate::identity::roster::{Consent, Removal, Roster};
    let mut r = Roster { master: ME.into(), ..Roster::default() };
    r.removals.push(Removal { device: "gone-dev".into(), ..Removal::default() });
    r.consents.push(Consent { device: "stranger-dev".into(), ..Consent::default() });
    let own = own_ids_from(ME, Some(&r));
    assert!(own.contains(ME) && own.contains("gone-dev"));
    assert!(!own.contains("stranger-dev"), "a bare consent is anyone's to sign");
}

// ── store-backed ───────────────────────────────────────────────────────────

fn marks(s: &MessageStore, fid: &str) -> (Option<i64>, Option<i64>, Option<i64>) {
    s.file_budget_marks_for_test(fid)
}

#[test]
fn s10_budget_counts_only_server_media_on_disk() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let a = f.file(&s, "chan-a", CHAN, "them", false, 700 * KB);
    let b = f.file(&s, "chan-b", CHAN, "them", false, 700 * KB);
    s.set_file_budget_marks_for_test("chan-b", Some(now_ms()), None, Some((700 * KB) as i64));
    let kept = [
        f.file(&s, "dm", ("dm", "them"), "them", false, 2048 * KB),
        f.file(&s, "saved", ("dm", ME), ME, false, 2048 * KB),
        f.file(&s, "mine", CHAN, "my-dev", true, 2048 * KB),
        f.file(&s, "sibling", CHAN, ME, false, 2048 * KB),
    ];
    let out = run_pass(&f.ctx(later())).expect("pass");
    assert_eq!(out.evicted, vec!["chan-a".to_string()], "1.4 MB counted: the oldest goes, the rest stays");
    assert!(!a.exists() && b.exists());
    for p in &kept {
        assert!(p.exists(), "{p:?}: DMs, Saved messages and own posts are never removed");
    }
    let on_disk: u64 = kept.iter().map(|p| std::fs::metadata(p).unwrap().len()).sum();
    assert!(on_disk > 4 * 2048 * KB, "counted as stored, at-rest framing included");
    assert_eq!(usage(&s, &f.root, ME).unwrap(), (700 * KB, on_disk));
}

#[test]
fn s10_candidates_oldest_view_first_then_landing() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    f.file(&s, "landed-early-viewed-late", CHAN, "them", false, 700 * KB);
    f.file(&s, "landed-late-never-viewed", CHAN, "them", false, 700 * KB);
    s.set_file_budget_marks_for_test("landed-early-viewed-late", Some(90_000), Some(10_000), Some((700 * KB) as i64));
    s.set_file_budget_marks_for_test("landed-late-never-viewed", None, Some(50_000), Some((700 * KB) as i64));
    let out = run_pass(&f.ctx(later())).unwrap();
    assert_eq!(out.evicted, vec!["landed-late-never-viewed".to_string()]);
}

#[test]
fn s10_eviction_removes_key_row_and_marks_the_row() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file(&s, "big", CHAN, "them", false, 2048 * KB);
    let uid = at_rest::uid_of(&p).expect("sealed");
    let now = later();
    run_pass(&f.ctx(now)).unwrap();
    assert!(!p.exists());
    assert!(!at_rest::key_row_exists_for_test(&uid), "the key row dies with the file");
    let row = s.get_file_metadata("big").unwrap().expect("row stays");
    assert!(row.disk_path.is_none() && row.completed_at.is_none());
    assert_eq!(marks(&s, "big").1, Some(now));
    assert!(refill_needs_tap(&s, "big"));
}

#[test]
fn s10_mark_complete_clears_evicted() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file(&s, "back", CHAN, "them", false, 2048 * KB);
    run_pass(&f.ctx(later())).unwrap();
    assert!(refill_needs_tap(&s, "back"));
    at_rest::write_all(&p, &[1u8; 3000]).unwrap();
    s.mark_file_complete("back", &p.to_string_lossy()).unwrap();
    assert!(!refill_needs_tap(&s, "back"));
    let (_, evicted, disk) = marks(&s, "back");
    assert_eq!(evicted, None);
    assert_eq!(disk, Some(std::fs::metadata(&p).unwrap().len() as i64), "the length on disk is recorded");
}

#[test]
fn s10_evict_is_compare_and_set() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let p = f.file(&s, "cas", CHAN, "them", false, KB);
    assert!(!s.mark_file_evicted("cas", "/elsewhere/cas.bin", 1).unwrap(), "another path: someone moved it");
    assert!(s.mark_file_evicted("cas", &p.to_string_lossy(), 1).unwrap());
    assert!(!s.mark_file_evicted("cas", &p.to_string_lossy(), 2).unwrap(), "already taken");
    assert!(!s.mark_file_evicted("nope", &p.to_string_lossy(), 2).unwrap(), "a pruned row");
}

#[test]
fn s10_budget_counts_bytes_on_disk_not_the_declared_size() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    // Declared 4 GB, 1 KB on disk: nothing is over, nothing of anyone else's goes.
    let liar = f.file_declared(&s, "liar", CHAN, "them", false, 4 << 30, KB);
    let other = f.file(&s, "other", CHAN, "them2", false, 500 * KB);
    assert!(run_pass(&f.ctx(later())).unwrap().evicted.is_empty());
    assert!(liar.exists() && other.exists());
    // Declared 1 KB, 2 MB on disk: counted as 2 MB.
    f.file_declared(&s, "hider", CHAN, "them", false, KB, 2048 * KB);
    s.set_file_budget_marks_for_test("liar", Some(9 * HOUR), None, Some(KB as i64));
    s.set_file_budget_marks_for_test("other", Some(9 * HOUR), None, Some((500 * KB) as i64));
    s.set_file_budget_marks_for_test("hider", Some(1), None, Some((2048 * KB) as i64));
    assert_eq!(run_pass(&f.ctx(later())).unwrap().evicted, vec!["hider".to_string()]);
}

#[test]
fn s10_a_legacy_row_without_disk_bytes_is_measured() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file_declared(&s, "old", CHAN, "them", false, KB, 2048 * KB);
    s.set_file_budget_marks_for_test("old", None, None, None);
    run_pass(&f.ctx(later())).unwrap();
    assert!(!p.exists(), "measured on disk, over the limit");
}

#[test]
fn s10_heal_removes_a_crash_leftover_and_spares_a_repull() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let left = f.file(&s, "left", CHAN, "them", false, KB);
    let repull = f.file(&s, "repull", CHAN, "them", false, KB);
    // A crash between the mark and the unlink: marked after the bytes were written.
    assert!(s.mark_file_evicted("left", &left.to_string_lossy(), now_ms() + HOUR).unwrap());
    // A re-pull landing: bytes newer than the mark (completion not yet recorded).
    assert!(s.mark_file_evicted("repull", &repull.to_string_lossy(), now_ms() - HOUR).unwrap());
    let temp = f.root.join("files").join("left.bin.0011223344556677.hfe.tmp");
    std::fs::write(&temp, b"temp").unwrap();
    let mut ctx = f.ctx(later());
    ctx.first_after_boot = true;
    run_pass(&ctx).unwrap();
    assert!(!left.exists(), "leftover bytes of an evicted row go");
    assert!(repull.exists(), "bytes a re-pull just wrote stay");
    assert!(temp.exists(), "an at-rest temp is never matched by stem");
}

#[test]
fn s10_heal_runs_only_on_the_first_pass_after_boot() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let left = f.file(&s, "left", CHAN, "them", false, KB);
    assert!(s.mark_file_evicted("left", &left.to_string_lossy(), now_ms() + HOUR).unwrap());
    run_pass(&f.ctx(later())).unwrap();
    assert!(left.exists());
}

#[test]
fn s10_remove_if_uid_spares_a_replaced_file() {
    let _g = guard();
    let f = fx();
    let p = f.root.join("files").join("swap.bin");
    at_rest::write_all(&p, b"first").unwrap();
    let first = at_rest::uid_of(&p).unwrap();
    at_rest::write_all(&p, b"second").unwrap();
    let second = at_rest::uid_of(&p).unwrap();
    assert_ne!(first, second);
    assert!(!at_rest::remove_if_uid(&p, &first).unwrap());
    assert_eq!(at_rest::read_all(&p).unwrap(), b"second");
    assert!(at_rest::remove_if_uid(&p, &second).unwrap());
    assert!(!p.exists());
}

#[test]
fn s10_no_pass_or_flush_after_a_wipe() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file(&s, "w", CHAN, "them", false, 2048 * KB);
    drop(s);
    attach(&f.root, &f.db, PASS);
    note_view_in(&f.root, &p, 5);
    crate::api::wipe::mark_destroyed_for_test(&f.root);
    assert!(run_pass(&f.ctx(later())).unwrap().evicted.is_empty());
    assert!(p.exists(), "a destroyed root is never touched");
    // The wipe took the database and the folders: nothing may bring them back.
    let other = fx();
    attach(&other.root, &other.db, PASS);
    note_view_in(&other.root, &other.root.join("files").join("x.bin"), 5);
    std::fs::remove_file(&other.db).unwrap();
    std::fs::remove_dir_all(other.root.join("files")).unwrap();
    flush_views(&other.root).unwrap();
    run_pass(&other.ctx(later())).unwrap();
    assert!(!Path::new(&other.db).exists(), "no messages.db reappears");
    assert!(!other.root.join("files").exists(), "no files/ reappears");
    forget_all();
}

#[test]
fn s10_view_flush_one_transaction_never_backwards() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let p = f.file(&s, "seen", CHAN, "them", false, KB);
    attach(&f.root, &f.db, PASS);
    note_view_in(&f.root, &p, 100);
    note_view_in(&f.root, &f.root.join("files").join("x.thumb.webp"), 100);
    flush_views(&f.root).unwrap();
    assert_eq!(marks(&s, "seen").0, Some(100));
    note_view_in(&f.root, &p, 50);
    flush_views(&f.root).unwrap();
    assert_eq!(marks(&s, "seen").0, Some(100), "a stamp never moves a view back");
    forget_all();
}

#[test]
fn s10_in_use_matches_a_row_path_in_either_form() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let a = f.file(&s, "playing", CHAN, "them", false, 2048 * KB);
    let b = f.file(&s, "held", CHAN, "them", false, 2048 * KB);
    let t = now_ms() + 2 * VIEW_GRACE_MS;
    let live = serving_in(&f.root, &canon(&a));
    hold_in(&f.root, &b, true, t);
    let out = run_pass(&f.ctx(t)).unwrap();
    assert!(out.evicted.is_empty(), "a streaming file and a held one both stay: {:?}", out.evicted);
    assert!(a.exists() && b.exists());
    drop(live);
    hold_in(&f.root, &b, false, t);
    let out = run_pass(&f.ctx(t)).unwrap();
    assert_eq!(out.evicted.len(), 2);
    forget_all();
}

#[test]
fn s10_a_hold_expires_unless_refreshed() {
    let _g = guard();
    let f = fx();
    let p = f.root.join("files").join("v.mp4");
    hold_in(&f.root, &p, true, 1_000);
    assert!(in_use(&f.root, 1_000 + PIN_TTL_MS - 1).contains(&MediaKey::File("v".into())));
    assert!(!in_use(&f.root, 1_000 + PIN_TTL_MS).contains(&MediaKey::File("v".into())));
    for i in 0..(PIN_CAP + 5) {
        hold_in(&f.root, &f.root.join("files").join(format!("h{i}.mp4")), true, 2_000 + i as i64);
    }
    assert_eq!(in_use(&f.root, 3_000).len(), PIN_CAP, "bounded");
    forget_all();
}

/// Decision 4 (Dec 4): an old Share download a sender named in vault_cache/ is never
/// counted, so never taken (no holder serves a file over the send limit, so a tap could never
/// bring it back); a vault reconstruction named by its content id beside it is.
#[test]
fn s10_an_old_large_channel_download_is_not_counted() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    s.insert_file_metadata("shared", "Big Movie.mp4", "mp4", "video/mp4", 2048 * KB, 1, false, None, None,
        Some("m-shared"), CHAN.0, CHAN.1, "them", false, 1_000, None, None, None).unwrap();
    let old = f.root.join("vault_cache").join("Big Movie.mp4");
    at_rest::write_all(&old, &vec![1u8; (2048 * KB) as usize]).unwrap();
    s.mark_file_complete("shared", &old.to_string_lossy()).unwrap();
    let cid = "c1".repeat(32);
    s.insert_file_metadata("vaulted", "clip.mp4", "mp4", "video/mp4", 2048 * KB, 1, false, None, None,
        Some("m-vaulted"), CHAN.0, CHAN.1, "them", false, 1_000, None, None, None).unwrap();
    let recon = f.root.join("vault_cache").join(format!("{cid}.mp4"));
    at_rest::write_all(&recon, &vec![2u8; (2048 * KB) as usize]).unwrap();
    s.mark_file_complete("vaulted", &recon.to_string_lossy()).unwrap();
    s.set_file_content_id("m-vaulted", &cid).unwrap();
    let (used, _) = usage(&s, &f.root, ME).unwrap();
    assert!((2048 * KB..4096 * KB).contains(&used), "the usage line counts only the reconstruction: {used}");
    let out = run_pass(&f.ctx(later())).unwrap();
    assert_eq!(out.evicted, vec!["vaulted".to_string()], "{out:?}");
    assert!(old.exists() && !s.file_evicted("shared"), "an old Share download was taken");
    assert!(!recon.exists());
}

/// Review LOW-3: an old Share download its sender named by its SHA-256 (a content id's shape) in
/// vault_cache/ is still not a reconstruction: only a row whose own content id names the file is.
#[test]
fn s10_a_download_named_like_a_content_id_is_not_counted() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    s.insert_file_metadata("hashed", "movie.mp4", "mp4", "video/mp4", 2048 * KB, 1, false, None, None,
        Some("m-hashed"), CHAN.0, CHAN.1, "them", false, 1_000, None, None, None).unwrap();
    let old = f.root.join("vault_cache").join(format!("{}.mp4", "5a".repeat(32)));
    at_rest::write_all(&old, &vec![1u8; (2048 * KB) as usize]).unwrap();
    s.mark_file_complete("hashed", &old.to_string_lossy()).unwrap();
    // Another row's content id is not this one's.
    s.set_file_content_id("m-hashed", &"c1".repeat(32)).unwrap();
    let (used, _) = usage(&s, &f.root, ME).unwrap();
    assert_eq!(used, 0, "an old download named like a content id was counted");
    let out = run_pass(&f.ctx(later())).unwrap();
    assert!(out.evicted.is_empty() && old.exists() && !s.file_evicted("hashed"), "{out:?}");
}

/// 2.6: a Keep & Seed copy (a files/ row whose name is not `{file_id}.{ext}`) is never counted.
#[test]
fn s10_an_old_kept_copy_is_not_counted() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    s.insert_file_metadata("kept", "Big Movie.mp4", "mp4", "video/mp4", 2048 * KB, 1, false, None, None,
        Some("m-kept"), CHAN.0, CHAN.1, "them", false, 1_000, None, None, None).unwrap();
    let kept = f.root.join("files").join("Big Movie.mp4");
    at_rest::write_all(&kept, &vec![1u8; (2048 * KB) as usize]).unwrap();
    s.mark_file_complete("kept", &kept.to_string_lossy()).unwrap();
    let (used, _) = usage(&s, &f.root, ME).unwrap();
    assert_eq!(used, 0, "an old kept copy was counted");
    let out = run_pass(&f.ctx(later())).unwrap();
    assert!(out.evicted.is_empty() && kept.exists() && !s.file_evicted("kept"), "{out:?}");
}

/// X4: Hollow Share's table is gone (0.14.4), so the referenced-path query names no table of it.
#[test]
fn s10_referenced_paths_need_no_share_table() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let has_shares: bool = s.conn_for_test()
        .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'shares')", [], |r| r.get(0))
        .unwrap();
    assert!(!has_shares, "premise: no shares table");
    let p = f.file(&s, "named", CHAN, "them", false, KB);
    assert_eq!(s.budget_referenced_paths().expect("the query runs"), vec![p.to_string_lossy().to_string()]);
}

#[test]
fn s10_trims_spare_temps_and_drop_key_rows() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let vc = f.root.join("vault_cache");
    let cid = "c0ffee11".repeat(8);
    let cache = vc.join(format!("{cid}.mp4"));
    at_rest::write_all(&cache, &vec![1u8; (2048 * KB) as usize]).unwrap();
    let cache_uid = at_rest::uid_of(&cache).unwrap();
    // Named by a sender, not by content: never a reconstruction's to trim.
    let named = vc.join("c0ffee11.mp4");
    at_rest::write_all(&named, &vec![1u8; (2048 * KB) as usize]).unwrap();
    let temp = vc.join(format!("{cid}.mp4.0011223344556677.hfe.tmp"));
    std::fs::write(&temp, vec![0u8; 4096]).unwrap();
    let partial = vc.join("Movie.mp4.partial");
    std::fs::write(&partial, vec![0u8; 4096]).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 3600);
    let wav = f.root.join("audio_cache").join("0a1b2c3d_18f00.wav");
    at_rest::write_all(&wav, b"RIFF").unwrap();
    let wav_uid = at_rest::uid_of(&wav).unwrap();
    std::fs::File::options().write(true).open(&wav).unwrap().set_modified(old).unwrap();
    let note = f.root.join("audio_cache").join("readme.txt");
    std::fs::write(&note, b"x").unwrap();
    std::fs::File::options().write(true).open(&note).unwrap().set_modified(old).unwrap();
    std::fs::File::options().write(true).open(&cache).unwrap().set_modified(old).unwrap();
    std::fs::File::options().write(true).open(&named).unwrap().set_modified(old).unwrap();
    run_pass(&f.ctx(later())).unwrap();
    assert!(named.exists(), "a name that is not a content id is not a reconstruction");
    assert!(!cache.exists() && !at_rest::key_row_exists_for_test(&cache_uid), "an unreferenced reconstruction goes with its key");
    assert!(temp.exists() && partial.exists(), "temps and partials are never touched");
    assert!(!wav.exists() && !at_rest::key_row_exists_for_test(&wav_uid));
    assert!(note.exists(), "only the transcode name shape is trimmed");
}

#[test]
fn s10_own_ids_read_from_the_stored_roster() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let master = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[41; 32]);
    let dev = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[42; 32]);
    let roster = crate::identity::roster::Roster::legacy_for_test(&master, &[&dev]);
    crate::node::roster_book::merge_for_test(&s, &roster, &master.peer_id(), &dev.peer_id());
    let own = own_ids(&s, &master.peer_id());
    assert!(own.contains(&dev.peer_id()), "a device the stored roster names is ours");
}

#[test]
fn s10_two_roots_pass_independently() {
    let _g = guard();
    let a = fx();
    let sa = a.store();
    sa.save_setting(SETTING, "1").unwrap();
    let pa = a.file(&sa, "fa", CHAN, "them", false, 2048 * KB);
    let ra = run_pass(&a.ctx(later())).unwrap();
    let b = fx();
    let sb = b.store();
    sb.save_setting(SETTING, "1").unwrap();
    let pb = b.file(&sb, "fb", CHAN, "them", false, 2048 * KB);
    let rb = run_pass(&b.ctx(later())).unwrap();
    assert_eq!((ra.evicted.len(), rb.evicted.len()), (1, 1));
    assert!(!pa.exists() && !pb.exists());
}

#[test]
fn s10_schedule_waits_for_boot_debounces_landings_and_follows_up() {
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let mut s = Schedule { started_at: t0, ran: false, last_pass: None, asked: false, follow_up: None, completions_seen: 0 };
    assert_eq!(s.due(at(60), 3), None, "launch is never slowed by a pass");
    assert_eq!(s.due(at(120), 0), Some(Due { first_after_boot: true, draining: false }));
    s.started(at(120), 0);
    assert_eq!(s.due(at(130), 0), None);
    assert_eq!(s.due(at(130), 1), None, "a landing waits out the minute");
    assert_eq!(s.due(at(181), 1), Some(Due { first_after_boot: false, draining: false }));
    s.started(at(181), 1);
    s.ended(at(190), true);
    assert_eq!(s.due(at(200), 1), None);
    assert_eq!(s.due(at(220), 1), Some(Due { first_after_boot: false, draining: true }), "a bounded pass over the target goes on");
    s.started(at(220), 1);
    s.ended(at(221), false);
    assert_eq!(s.due(at(230), 1), None);
    s.ask();
    assert!(s.due(at(231), 1).is_some(), "a changed setting runs at once");
    s.started(at(231), 1);
    assert_eq!(s.due(at(231 + 1799), 1), None);
    assert!(s.due(at(231 + 1800), 1).is_some(), "every 30 minutes");
    let mut early = Schedule { started_at: t0, ran: false, last_pass: None, asked: false, follow_up: None, completions_seen: 0 };
    early.ask();
    assert_eq!(early.due(at(5), 0), Some(Due { first_after_boot: true, draining: false }), "the setting beats the boot wait");
}

fn pending_views(root: &Path) -> HashMap<MediaKey, i64> {
    book().views.get(&canon(root)).cloned().unwrap_or_default()
}

/// Only what this person's app shows, plays or saves stamps a view: a plain read (a send,
/// a probe, a peer's request) says nothing about what they look at.
#[test]
fn s10_display_reads_stamp_and_plain_reads_do_not() {
    let _g = guard();
    let f = fx();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", &f.root) };
    let p = f.root.join("files").join("pic01.png");
    at_rest::write_all(&p, b"not really a png").unwrap();
    let key = MediaKey::File("pic01".into());
    let _ = at_rest::read_all(&p).unwrap();
    let _ = crate::api::at_rest::read_at_rest(p.to_string_lossy().to_string());
    let _ = crate::api::at_rest::read_at_rest_range(p.to_string_lossy().to_string(), 0, 4);
    assert!(!pending_views(&f.root).contains_key(&key), "a plain read stamped a view");
    let _ = crate::api::at_rest::read_at_rest_image(p.to_string_lossy().to_string());
    assert!(pending_views(&f.root).contains_key(&key), "showing an image stamps it");
    forget_all();
    let out = f.root.join("saved.png");
    crate::api::at_rest::export_at_rest(p.to_string_lossy().to_string(), out.to_string_lossy().to_string()).unwrap();
    assert!(pending_views(&f.root).contains_key(&key), "saving a file out stamps it");
    forget_all();
    let _ = crate::api::network::convert_image_format(p.to_string_lossy().to_string(), "png".into());
    assert!(pending_views(&f.root).contains_key(&key), "saving in another format stamps it");
    forget_all();
    // e16-catchup: an iPhone's save to Photos (0.15.3) is a save like any other.
    let _ = crate::api::at_rest::export_at_rest_converted(p.to_string_lossy().to_string(), out.to_string_lossy().to_string(), "png".into());
    assert!(pending_views(&f.root).contains_key(&key), "saving to Photos stamps it");
    forget_all();
}

#[test]
fn s10_a_sweep_cannot_refill_what_a_tap_must() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file(&s, "gone", CHAN, "them", false, 2048 * KB);
    f.file(&s, "dm", ("dm", "them"), "them", false, KB);
    assert!(!untapped_refill_refused(&f.db, PASS, "gone"), "a file still here is anyone's to fetch");
    run_pass(&f.ctx(later())).unwrap();
    assert!(!p.exists());
    assert!(untapped_refill_refused(&f.db, PASS, "gone"), "a sweep refilled an evicted file");
    assert!(!untapped_refill_refused(&f.db, PASS, "dm"));
    assert!(!untapped_refill_refused(&f.root.join("absent.db").to_string_lossy(), PASS, "gone"));
    assert!(!f.root.join("absent.db").exists(), "the check never creates a database");
}

/// F2: the pass is the only evictor of server media; the replaced caps live only in the
/// one-time migration.
#[test]
fn s10_the_budget_is_the_only_media_evictor() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src.clone()];
    let mut hits = Vec::new();
    let (old_evictor, old_cache_evictor, old_cap) = (concat!("evict_dir", "_if_needed"), concat!("evict_cache", "_if_needed"), concat!("VAULT_CACHE", "_CAP"));
    let (files_key, vault_key) = (concat!("files_cache", "_cap_mb"), concat!("vault_cache", "_cap_mb"));
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|x| x != "rs") || path.ends_with("frb_generated.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
            let rel = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            for needle in [old_evictor, old_cache_evictor, old_cap] {
                if text.contains(needle) {
                    hits.push(format!("{rel}: {needle}"));
                }
            }
            if rel != "node/media_budget.rs" && (text.contains(files_key) || text.contains(vault_key)) {
                hits.push(format!("{rel}: an old cap key"));
            }
        }
    }
    assert!(hits.is_empty(), "something besides the media budget evicts or reads the old caps: {hits:?}");
}

// ── review fixes ──────────────────────────────────────────────────────────────

#[test]
fn s10_a_file_gone_from_disk_is_not_counted() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "3").unwrap();
    let kept = f.file(&s, "kept", CHAN, "them", false, 2048 * KB);
    let gone = f.file(&s, "gone", CHAN, "them", false, 2048 * KB);
    at_rest::remove(&gone).unwrap();
    s.set_file_budget_marks_for_test("kept", Some(1_000), None, Some((2048 * KB) as i64));
    s.set_file_budget_marks_for_test("gone", Some(2_000), None, Some((2048 * KB) as i64));
    let out = run_pass(&f.ctx(later())).unwrap();
    assert!(out.evicted.is_empty(), "2 MB on disk under a 3 MB limit, yet the pass took {:?}", out.evicted);
    assert!(kept.exists());
}

#[test]
fn s10_a_failed_step_still_reports_what_the_pass_evicted() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let a = f.file(&s, "first", CHAN, "them", false, 2048 * KB);
    let _b = f.file(&s, "second", CHAN, "them", false, 2048 * KB);
    s.set_file_budget_marks_for_test("first", Some(1_000), None, Some((2048 * KB) as i64));
    s.set_file_budget_marks_for_test("second", Some(2_000), None, Some((2048 * KB) as i64));
    {
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        conn.execute_batch(&format!("PRAGMA key = \"x'{PASS}'\";")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER busy BEFORE UPDATE OF evicted_at ON files WHEN NEW.file_id = 'second'
             BEGIN SELECT RAISE(ABORT, 'database is busy'); END;",
        ).unwrap();
    }
    let out = run_pass(&f.ctx(later()));
    assert!(!a.exists(), "the first file's bytes went");
    assert!(s.file_evicted("first"));
    let out = out.expect("a pass that already removed files must still report them (MediaEvicted)");
    assert_eq!(out.evicted, vec!["first".to_string()]);
}


#[test]
fn s10_the_usage_line_counts_only_what_the_budget_counts() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let elsewhere = crate::test_tmp::tempdir().unwrap();
    s.insert_file_metadata("saved", "Doc.pdf", "pdf", "application/pdf", 4096, 1, false, None, None,
        Some("m-saved"), CHAN.0, CHAN.1, "them", false, 1_000, None, None, None).unwrap();
    let out_path = elsewhere.path().join("Doc.pdf");
    std::fs::write(&out_path, vec![0u8; 4096]).unwrap();
    s.mark_file_complete("saved", &out_path.to_string_lossy()).unwrap();
    let (server, _) = usage(&s, &f.root, ME).unwrap();
    assert_eq!(server, 0, "a file kept outside the data root is never the budget's, yet the usage line counts it");
    // A spare reconstruction counts as the pass counts it; a DM file gone from disk does not.
    let spare = f.root.join("vault_cache").join(format!("{}.mp4", "e1".repeat(32)));
    at_rest::write_all(&spare, &[1u8; 1000]).unwrap();
    let spare_len = std::fs::metadata(&spare).unwrap().len();
    let here = f.file(&s, "dm-here", ("dm", "them"), "them", false, KB);
    let gone = f.file(&s, "dm-gone", ("dm", "them"), "them", false, KB);
    at_rest::remove(&gone).unwrap();
    assert_eq!(usage(&s, &f.root, ME).unwrap(), (spare_len, std::fs::metadata(&here).unwrap().len()));
}

/// The whole files we keep of our own posts on a server of six or more, a video behind its
/// poster among them, are shown as ours and never go; what peers ask of us (transfer temps in
/// files/) neither counts nor goes, so it pushes no server file out.
#[test]
fn e16mg_the_budget_takes_no_kept_file_and_counts_no_transfer_temp() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "2").unwrap();
    let old = Some(1_000);
    let theirs = f.file(&s, "theirs", CHAN, "them", false, 1536 * KB);
    // From another device of ours: its rows are not `is_mine` here.
    let plain = f.file(&s, "plain", CHAN, ME, false, 1536 * KB);
    let poster = f.file(&s, "poster", CHAN, ME, true, KB);
    for fid in ["theirs", "plain", "poster"] {
        s.set_file_budget_marks_for_test(fid, None, old, None);
    }
    let name = format!("{}.mp4", "ab".repeat(32));
    let video = f.root.join("files").join(&name);
    at_rest::write_all(&video, &vec![1u8; (1536 * KB) as usize]).unwrap();
    s.note_kept_video("poster", &name).unwrap();
    let temps = [".stream_shard_ab.tmp", ".stream_send_cd.tmp", ".ws_recv_ef.0.tmp"].map(|n| f.root.join("files").join(n));
    for temp in &temps {
        std::fs::write(temp, vec![0u8; (1536 * KB) as usize]).unwrap();
    }
    let len = |p: &Path| std::fs::metadata(p).unwrap().len();
    assert_eq!(usage(&s, &f.root, ME).unwrap(), (len(&theirs), len(&plain) + len(&poster) + len(&video)), "the usage lines miss or misplace a file");
    let out = run_pass(&f.ctx(later())).unwrap();
    assert!(out.evicted.is_empty() && theirs.exists(), "our own files or a transfer pushed a server file out: {out:?}");
    s.save_setting(SETTING, "1").unwrap();
    let out = run_pass(&f.ctx(later())).unwrap();
    assert_eq!(out.evicted, vec!["theirs".to_string()]);
    assert!(plain.exists() && poster.exists() && video.exists(), "a file we keep for the members went by itself");
    assert_eq!(s.kept_video_names().unwrap().len(), 1);
    assert!(temps.iter().all(|temp| temp.exists()), "a transfer lost its temp");
}

#[test]
fn s10_bytes_replaced_since_judged_keep_their_row() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let p = f.file(&s, "again", CHAN, "them", false, KB);
    let judged = at_rest::uid_of(&p).unwrap();
    // A re-download landed between the judging and the removal.
    at_rest::write_all(&p, &[9u8; 2000]).unwrap();
    let t = Taken {
        file_id: "again".into(), path: p.clone(), stored: p.to_string_lossy().to_string(),
        uid: judged, completed_at: 1_000, bytes: KB,
    };
    let mut out = PassOutcome::default();
    assert!(evict_row(&s, t, later(), &mut out).is_err());
    assert!(out.evicted.is_empty() && p.exists());
    assert!(!s.file_evicted("again"), "a row whose bytes stay is never marked evicted");
    assert_eq!(s.get_file_metadata("again").unwrap().unwrap().disk_path.as_deref(), Some(&*p.to_string_lossy()));
}

#[test]
fn s10_a_flush_waits_for_the_one_in_flight() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let a = f.file(&s, "a", CHAN, "them", false, KB);
    let b = f.file(&s, "b", CHAN, "them", false, KB);
    forget_all();
    attach(&f.root, &f.db, PASS);
    note_view_in(&f.root, &a, 100);
    let job = take_for_flush(&mut book(), &f.root).expect("a flush to take");
    note_view_in(&f.root, &b, 200);
    let first = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        job.run()
    });
    flush_views(&f.root).unwrap();
    let second = marks(&s, "b").0;
    first.join().unwrap().unwrap();
    let first_seen = marks(&s, "a").0;
    forget_all();
    assert_eq!(second, Some(200), "a flush behind one in flight wrote nothing");
    assert_eq!(first_seen, Some(100));
}

/// The same root spelled another way: a symlink, or on Windows the form without `\\?\`.
fn other_spelling(root: &Path) -> (PathBuf, Option<crate::test_tmp::TestDir>) {
    #[cfg(unix)]
    {
        let d = crate::test_tmp::tempdir().unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(root, &link).unwrap();
        (link, Some(d))
    }
    #[cfg(not(unix))]
    {
        (PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\").to_string()), None)
    }
}

#[test]
fn s10_a_wipe_named_another_way_still_stops_the_book() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file(&s, "w", CHAN, "them", false, 2048 * KB);
    let (other, _keep) = other_spelling(&f.root);
    assert_ne!(other, f.root);
    attach(&f.root, &f.db, PASS);
    note_view_in(&f.root, &p, 5);
    crate::api::wipe::mark_destroyed_for_test(&other);
    flush_views(&f.root).unwrap();
    let seen = marks(&s, "w").0;
    let out = run_pass(&f.ctx(later())).unwrap();
    forget_all();
    assert_eq!(seen, None, "a view was written into a root the wipe destroyed");
    assert!(out.evicted.is_empty() && p.exists(), "a pass ran in a root the wipe destroyed");
}

#[test]
fn s10_a_full_stamp_book_flushes_off_the_caller() {
    let _g = guard();
    let f = fx();
    let s = f.store();
    let p = f.file(&s, "first", CHAN, "them", false, KB);
    forget_all();
    attach(&f.root, &f.db, PASS);
    note_view_in(&f.root, &p, 777);
    for i in 0..STAMP_CAP - 2 {
        note_view_in(&f.root, &f.root.join("files").join(format!("fake{i}.jpg")), 1);
    }
    // A writer holds the database: a flush on the caller would wait out the busy timeout.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{PASS}'\"; BEGIN EXCLUSIVE;")).unwrap();
    let t = Instant::now();
    note_view_in(&f.root, &f.root.join("files").join("last.jpg"), 1);
    let took = t.elapsed();
    conn.execute_batch("COMMIT;").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while marks(&s, "first").0.is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let seen = marks(&s, "first").0;
    forget_all();
    assert!(took < Duration::from_secs(1), "the view that filled the book waited {took:?} for its flush");
    assert_eq!(seen, Some(777), "the cap wrote the book, it did not drop it");
}

#[test]
fn s10_a_stamp_book_with_no_store_stays_bounded() {
    let _g = guard();
    let f = fx();
    forget_all();
    for i in 0..2 * STAMP_CAP {
        note_view_in(&f.root, &f.root.join("files").join(format!("v{i}.jpg")), i as i64);
    }
    let views = pending_views(&f.root);
    forget_all();
    assert!(views.len() <= STAMP_CAP, "{} views held with no store to write them", views.len());
    let oldest_kept = views.values().copied().min().unwrap_or(0);
    assert_eq!(oldest_kept, (2 * STAMP_CAP - views.len()) as i64, "only the newest views stay");
}


#[cfg(unix)]
#[test]
fn s10_bytes_that_cannot_go_put_their_row_back() {
    use std::os::unix::fs::PermissionsExt;
    let _g = guard();
    let f = fx();
    let s = f.store();
    s.save_setting(SETTING, "1").unwrap();
    let p = f.file(&s, "stuck", CHAN, "them", false, 2048 * KB);
    let files = f.root.join("files");
    std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = run_pass(&f.ctx(later()));
    std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = out.expect("an unlink that fails never fails the pass");
    assert!(out.evicted.is_empty(), "{out:?}");
    assert!(p.exists());
    assert!(!s.file_evicted("stuck"), "a row whose bytes stay is never marked evicted");
    let row = s.get_file_metadata("stuck").unwrap().unwrap();
    assert_eq!(row.disk_path.as_deref(), Some(&*p.to_string_lossy()));
    assert!(row.completed_at.is_some());
}

#[test]
fn s10_clearing_the_vault_cache_takes_only_reconstructions() {
    let _g = guard();
    let f = fx();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", &f.root) };
    let _s = crate::api::storage::store_test_lock();
    crate::api::storage::set_test_store(f.store());
    let s = f.store();
    let vc = f.root.join("vault_cache");
    let cid = "c0".repeat(32);
    let recon = vc.join(format!("{cid}.mp4"));
    at_rest::write_all(&recon, &[1u8; 4096]).unwrap();
    let partial = vc.join("Movie.mp4.partial");
    std::fs::write(&partial, [0u8; 64]).unwrap();
    let temp = vc.join(format!("{cid}.mp4.0011223344556677.hfe.tmp"));
    std::fs::write(&temp, [0u8; 64]).unwrap();
    let mut dm = Vec::new();
    for (fid, name) in [("dm-named", "Holiday.mp4".to_string()), ("dm-id", format!("{}.mp4", "d0".repeat(32)))] {
        s.insert_file_metadata(fid, &name, "mp4", "video/mp4", 4096, 1, false, None, None, Some(fid),
            "dm", "them", "them", false, 1_000, None, None, None).unwrap();
        let p = vc.join(&name);
        at_rest::write_all(&p, &[2u8; 4096]).unwrap();
        s.mark_file_complete(fid, &p.to_string_lossy()).unwrap();
        dm.push(p);
    }
    // A reconstruction a player holds.
    let held = vc.join(format!("{}.mp4", "a1".repeat(32)));
    at_rest::write_all(&held, &[3u8; 4096]).unwrap();
    hold_in(&f.root, &held, true, now_ms());
    let freed = crate::api::storage::clear_vault_cache();
    forget_all();
    unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    assert!(freed.unwrap() >= 4096);
    assert!(!recon.exists(), "a reconstruction no row names goes");
    assert!(partial.exists() && temp.exists(), "a download in flight and a temp stay");
    assert!(held.exists(), "a file in use stays");
    for p in &dm {
        assert!(p.exists(), "{p:?}: a file a DM row names stays");
    }
}

/// Clearing is the person's own choice: it takes the whole files and videos we keep for a
/// server's members too, and leaves only what something unfinished still reads.
#[test]
fn e16mg_a_clear_takes_kept_files_and_leaves_a_pending_sends_source() {
    let _g = guard();
    let f = fx();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", &f.root) };
    let _s = crate::api::storage::store_test_lock();
    crate::api::storage::set_test_store(f.store());
    let s = f.store();
    let source = f.file(&s, "source", ("dm", "bob"), "bob", false, KB);
    let send = crate::node::large_resume::new_row("dev", "ann", "m-large", "", "source.bin", "bin", None, (None, None), 1, KB, &source).unwrap();
    assert_eq!(send.root, "data", "premise: the send reads one of our own files");
    s.large_send_add(&send).unwrap();
    let name = format!("{}.mp4", "ab".repeat(32));
    let video = f.root.join("files").join(&name);
    let kept = || {
        let plain = f.file(&s, "plain", CHAN, ME, true, KB);
        f.file(&s, "poster", CHAN, ME, true, KB);
        at_rest::write_all(&video, &[1u8; 4096]).unwrap();
        s.note_kept_video("poster", &name).unwrap();
        plain
    };
    let check = |plain: &Path, how: &str| {
        assert!(!plain.exists() && !video.exists(), "{how} left a file we keep");
        assert!(s.kept_video_names().unwrap().is_empty(), "{how} left the note of a video that is gone");
        let row = s.get_file_metadata("source").unwrap().unwrap();
        assert!(source.exists() && row.disk_path.is_some(), "{how} took the file a pending send reads");
    };
    let plain = kept();
    assert!(crate::api::storage::clear_file_bytes_for_context(CHAN.0.into(), CHAN.1.into()).unwrap() > 4096);
    check(&plain, "clearing one conversation");
    let plain = kept();
    assert!(crate::api::storage::clear_file_bytes_for_context("dm".into(), "bob".into()).unwrap() == 0 && plain.exists());
    assert!(crate::api::storage::clear_all_file_bytes().unwrap() > 4096);
    unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    check(&plain, "clearing everything");
}
