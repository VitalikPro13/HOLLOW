//! The author's own copy of a vaulted file: who gets shards made from it, that nothing but
//! the uploaded bytes ever leaves, whom a download asks, and what is kept and dropped.

use super::tests::{card_in, erasure_file, real_card, server_with, temp_db};
use super::*;
use crate::crdt::testkeys::keys;
use crate::storage::messages::kept_video_path;
use crate::vault::content_store::{content_id, shard_key, ContentStore, StorageTier};
use crate::vault::pipeline::VaultManifest;

/// Our node with a PDF of `bytes` posted as `m-doc` in srv-general and split 3 + 2.
struct Kept {
    tmp: crate::test_tmp::TestDir,
    store: crate::storage::MessageStore,
    cs: ContentStore,
    us: String,
    manifest: VaultManifest,
    shards: Vec<Vec<u8>>,
    path: std::path::PathBuf,
}

fn kept_pdf(us: &str, bytes: &[u8]) -> Kept {
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    crate::node::at_rest::init(&db, &pass).unwrap();
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let (manifest, shards) = erasure_file(&store, us, "m-doc", bytes);
    cs.save_manifest("srv", "srv-general", &manifest).unwrap();
    store.set_file_content_id("m-doc", &manifest.content_id).unwrap();
    let fid = store.get_files_for_message("m-doc").unwrap().remove(0).file_id;
    let path = crate::node::file_transfer::final_file_path(&fid, "pdf");
    crate::node::at_rest::write_all(&path, bytes).unwrap();
    store.mark_file_complete(&fid, &path.to_string_lossy()).unwrap();
    Kept { tmp, store, cs, us: us.to_string(), manifest, shards, path }
}

impl Kept {
    fn asked_by(&self, states: &HashMap<String, ServerState>, asker: &str) -> OwnCopy {
        own_copy_for(states, &self.cs, &self.store, asker, &self.us, "srv", &self.manifest.content_id)
    }
}

/// A shard made again is the one we uploaded, byte for byte, for either kind of split.
#[test]
fn a_shard_made_again_is_the_uploaded_one() {
    let _g = super::super::resolver::test_lock();
    let (_, us) = server_with(&[], 0);
    let k = kept_pdf(&us, &vec![7u8; 5000]);
    assert_eq!(split_again(&k.path, &k.manifest).unwrap(), k.shards);
    let whole = VaultManifest { k: 0, m: 0, shard_count: 0, shard_hashes: Vec::new(), ..k.manifest.clone() };
    let again = split_again(&k.path, &whole).unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(content_id(&again[0]), k.manifest.content_id);
}

/// The key and nonce of an upload never seal other bytes: a copy that changed, by one byte
/// or in length, gives no shard at all, whoever calls.
#[test]
fn a_changed_copy_gives_no_shard() {
    let _g = super::super::resolver::test_lock();
    let (_, us) = server_with(&[], 0);
    let bytes = vec![7u8; 5000];
    let k = kept_pdf(&us, &bytes);
    let mut other = bytes.clone();
    other[4999] ^= 1;
    assert!(crate::vault::pipeline::encrypt_again(&k.manifest, &bytes).is_ok());
    assert!(crate::vault::pipeline::encrypt_again(&k.manifest, &other).is_err(), "other bytes were sealed under the upload's key and nonce");
    crate::node::at_rest::write_all(&k.path, &other).unwrap();
    assert!(split_again(&k.path, &k.manifest).is_err(), "a shard of other bytes was made");
    crate::node::at_rest::write_all(&k.path, &bytes[1..]).unwrap();
    assert!(split_again(&k.path, &k.manifest).is_err());
    // A record naming another key (a bundle may bring one) seals the right bytes to another id.
    crate::node::at_rest::write_all(&k.path, &bytes).unwrap();
    let rekeyed = VaultManifest { encryption_key: "11".repeat(32), ..k.manifest.clone() };
    assert!(split_again(&k.path, &rekeyed).is_err());
    let wide = VaultManifest { k: 200, m: 50, shard_count: 250, shard_hashes: Vec::new(), ..k.manifest.clone() };
    assert!(split_again(&k.path, &wide).is_err(), "a split no upload makes was cut");
}

/// The gate of our own copy, rule by rule.
#[test]
fn our_copy_serves_only_who_may_read_a_post_of_it() {
    let _g = super::super::resolver::test_lock();
    let (bob, carol, stranger) = (keys(2).1, keys(3).1, keys(4).1);
    let (mut states, us) = server_with(&[&bob, &carol], 0);
    let k = kept_pdf(&us, &vec![7u8; 5000]);
    let here = OwnCopy::Here(k.path.clone());
    assert_eq!(k.asked_by(&states, &bob), here);

    assert_eq!(k.asked_by(&states, &stranger), OwnCopy::Refused("not a member of the server"));
    assert_eq!(
        own_copy_for(&states, &k.cs, &k.store, &bob, &us, "elsewhere", &k.manifest.content_id),
        OwnCopy::Refused("not a member of the server"),
    );
    // Another server of ours with a channel of the same id: the post is not there.
    let twin = states["srv"].clone();
    states.insert("srv2".into(), twin);
    assert_eq!(
        own_copy_for(&states, &k.cs, &k.store, &bob, &us, "srv2", &k.manifest.content_id),
        OwnCopy::Refused("no post of it this member may read"),
        "a post of another server was served",
    );
    crate::node::blocklist::block(&bob);
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::Refused("blocked"));
    crate::node::blocklist::clear_for_test();

    super::super::resolver::mark_revoked_by(&bob, std::slice::from_ref(&bob));
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::Refused("a removed device"));
    super::super::resolver::unmark_revoked_by(&bob, std::slice::from_ref(&bob));

    // The relay refuses to carry the server.
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(super::super::relay_denial::with_denials(async {
        super::super::relay_denial::current().deny("srv", std::time::Instant::now());
        assert_eq!(k.asked_by(&states, &bob), OwnCopy::Refused("the relay does not carry its server"));
    }));

    // A channel closed since the post.
    let general = states.get_mut("srv").unwrap().channels.get_mut("srv-general").unwrap();
    general.visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::Refused("no post of it this member may read"));
    assert_eq!(k.asked_by(&states, &us), here, "our own other device");
    // The same file in a channel Bob reads opens it, through that post alone.
    let state = states.get_mut("srv").unwrap();
    let mut open = state.channels["srv-general"].clone();
    open.visibility = crate::crdt::server_state::ChannelVisibility::Everyone;
    state.channels.insert("srv-open".into(), open);
    let fid = k.store.get_files_for_message("m-doc").unwrap().remove(0).file_id;
    let conn = k.store.conn_for_test();
    conn.execute_batch(&format!(
        "INSERT INTO files (file_id, file_name, file_ext, mime_type, size_bytes, chunk_count, message_id, context_type, context_id, sender_id, is_mine, created_at, completed_at, disk_path, content_id)
         SELECT 'second', file_name, file_ext, mime_type, size_bytes, chunk_count, 'm-second', context_type, 'srv:srv-open', sender_id, is_mine, created_at, completed_at, disk_path, content_id FROM files WHERE file_id = '{fid}'"
    )).unwrap();
    assert_eq!(k.asked_by(&states, &bob), here, "refused for the other channel's sake");
    conn.execute_batch("DELETE FROM files WHERE file_id = 'second'").unwrap();
    states.get_mut("srv").unwrap().channels.get_mut("srv-general").unwrap().visibility = crate::crdt::server_state::ChannelVisibility::Everyone;

    // A post deleted, or past the server's retention.
    conn.execute_batch("INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id, hidden_at) VALUES ('srv', 'srv-general', 'x', '', 1, 1, 'm-doc', 5)").unwrap();
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::Refused("no post of it this member may read"), "a deleted post's file was served");
    assert_eq!(k.asked_by(&states, &us), here, "our own other device was refused a deleted post's file");
    conn.execute_batch("DELETE FROM channel_messages").unwrap();
    conn.execute_batch("UPDATE files SET expired_at = 1").unwrap();
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::Refused("no post of it this member may read"));
    conn.execute_batch("UPDATE files SET expired_at = NULL").unwrap();
    assert_eq!(k.asked_by(&states, &bob), here);

    // Shards are cut by our own record of the file alone, never by one another member made.
    k.cs.save_manifest("srv", "srv-general", &VaultManifest { creator_peer_id: bob.clone(), ..k.manifest.clone() }).unwrap();
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::NotOurs);
    k.cs.save_manifest("srv", "srv-general", &k.manifest).unwrap();

    crate::node::at_rest::remove(&k.path).unwrap();
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::Gone);
    // A file another member sent is not ours to make shards of, whatever a card says.
    k.store.conn_for_test().execute("UPDATE files SET sender_id = ?1", [&carol]).unwrap();
    assert_eq!(k.asked_by(&states, &bob), OwnCopy::NotOurs);
    drop(k.tmp);
}

fn holders(si: u16, who: &[&str]) -> (u16, Vec<(String, String)>) {
    (si, who.iter().map(|w| (w.to_string(), format!("key-{si}"))).collect())
}

/// The members a shard is placed on are asked first, the author only for the rest, a few
/// at a time, and nobody asks the author twice after it failed.
#[test]
fn the_author_is_asked_last_and_once() {
    let _g = super::super::resolver::test_lock();
    let cid = "c".repeat(64);
    let mut asks = ShardAsks::default();
    let author = vec!["ann-1".to_string(), "ann-2".to_string()];
    let online = |peer: &str| (peer != "away").then(|| format!("{peer}-dev"));
    let to = |plan: &[(u16, String, String)]| plan.iter().map(|(si, _, dev)| (*si, dev.clone())).collect::<Vec<_>>();
    let missing = [holders(0, &["away"]), holders(1, &["bob"]), holders(2, &["away"]), holders(3, &["cat"]), holders(4, &[])];

    let (plan, coming) = plan_asks(&asks, &cid, 0, 2, &missing, &author, online);
    assert_eq!((to(&plan), coming), (vec![(1, "bob-dev".into()), (3, "cat-dev".into())], 2), "the author was asked for what members hold");
    let (plan, coming) = plan_asks(&asks, &cid, 0, 3, &missing, &author, online);
    assert_eq!((to(&plan)[2].clone(), coming), ((0, "ann-1".to_string()), 3));
    assert_eq!(plan[2].1, shard_key(&cid, 0));

    // A window: the rest is asked for once these land.
    let many: Vec<_> = (0..12).map(|si| holders(si, &["away"])).collect();
    let (plan, coming) = plan_asks(&asks, &cid, 0, 8, &many, &author, online);
    assert_eq!((plan.len(), coming), (AUTHOR_PIECES_AT_ONCE, 8));
    for (si, _, dev) in &plan {
        stamp_shard_ask(&mut asks, &cid, *si, dev, "us", None);
    }
    let (plan, coming) = plan_asks(&asks, &cid, 0, 8, &many, &author, online);
    assert_eq!((plan.len(), coming), (0, 8), "more were asked for before one landed");

    // A shard the author is the placed holder of takes a place in the window too.
    let mut hers = many.clone();
    hers[0] = holders(0, &["ann"]);
    let device_of = |peer: &str| (peer == "ann").then(|| "ann-1".to_string());
    let (plan, coming) = plan_asks(&ShardAsks::default(), &cid, 0, 8, &hers, &author, device_of);
    assert_eq!((plan.len(), coming), (AUTHOR_PIECES_AT_ONCE, 8));

    // One device lacks the file: the author's other one is asked. Then nobody is.
    asks.asks.clear();
    holder_lacks_shard(&mut asks, &cid, "ann-1");
    let (plan, _) = plan_asks(&asks, &cid, 0, 3, &missing, &author, online);
    assert_eq!(plan[2].2, "ann-2");
    assert_eq!(author_out_of_reach(&asks, &cid, &author), AUTHOR_SILENT);
    holder_lacks_shard(&mut asks, &cid, "ann-2");
    let (plan, coming) = plan_asks(&asks, &cid, 0, 3, &missing, &author, online);
    assert_eq!((to(&plan), coming), (vec![(1, "bob-dev".into()), (3, "cat-dev".into())], 2), "an author without the file was asked again");
    assert_eq!(author_out_of_reach(&asks, &cid, &author), AUTHOR_HAS_NONE);
    assert_eq!(author_out_of_reach(&asks, &cid, &[]), AUTHOR_OFFLINE);
    // The person taps again: a fresh round.
    person_asked_again(&mut asks, &cid);
    assert_eq!(plan_asks(&asks, &cid, 0, 3, &missing, &author, online).0[2].2, "ann-1");
    refute_holder(&mut asks, &cid, "ann-1");
    assert!(!author_may_answer(&asks, &cid, "ann-1"), "an author's device that sent a wrong shard is asked again");
}

/// The table behind this: on a server of 20 with 12 online, most uploads reach too few
/// members, and every one opens while its author is here.
#[test]
fn a_half_empty_server_opens_every_file_with_its_author_online() {
    let members: Vec<String> = (0..20).map(|i| format!("{i:02}{}", "m".repeat(20))).collect();
    let pledges: HashMap<String, u64> = members.iter().map(|m| (m.clone(), 1 << 29)).collect();
    let mode = crate::vault::adaptive::compute_adaptive_params(20);
    let crate::vault::adaptive::VaultMode::ErasureCoding { k, .. } = mode else { panic!("a server of 20 splits") };
    let online = |peer: &str| members[..12].iter().any(|m| m == peer).then(|| peer.to_string());
    let (mut alone, mut with_author) = (0, 0);
    for i in 0..200 {
        let cid = content_id(format!("file {i}").as_bytes());
        let placed = crate::vault::placement::place(&cid, &mode, &members, &pledges);
        let mut missing: std::collections::BTreeMap<u16, Vec<(String, String)>> = Default::default();
        for p in placed {
            missing.entry(p.shard_index).or_default().push((p.target_peer, p.shard_key));
        }
        let missing: Vec<_> = missing.into_iter().collect();
        let opens = |author: &[String]| plan_asks(&ShardAsks::default(), &cid, 0, k, &missing, author, online).1 >= k;
        alone += usize::from(opens(&[]));
        with_author += usize::from(opens(&["author-dev".to_string()]));
    }
    assert!(alone < 120, "SETUP members alone open {alone} of 200");
    assert_eq!(with_author, 200);
}

/// A stream that ended without its shard is looked at again, its holder passed over; one
/// that moves is never given up; one whose sender left every room is, soon.
#[test]
fn a_download_never_waits_on_a_stream_that_ended() {
    let _g = super::super::resolver::test_lock();
    let mut asks = ShardAsks::default();
    let cid = "c".repeat(64);
    let pending = HashMap::from([(cid.clone(), ("srv".to_string(), 3usize, 3usize))]);
    note_shard_streaming(&mut asks, &cid, 0, "ann-1", "us");
    note_shard_streaming(&mut asks, &cid, 1, "bob-1", "us");
    settle_streams(&mut asks, &HashMap::new());
    assert_eq!(quiet_pulls(&mut asks, &pending), vec![("srv".to_string(), cid.clone())], "a refused stream left its download waiting");
    let pull = ShardsToPull { have: 1, need: 3, missing: vec![holders(1, &[])], manifest: Box::new(super::tests::manifest_for(&cid, 3, 2, Vec::new())) };
    pass_over_unlanded(&mut asks, &cid, &pull);
    assert!(author_may_answer(&asks, &cid, "ann-1"), "a holder whose shard landed was passed over");
    assert!(!author_may_answer(&asks, &cid, "bob-1"), "a holder whose shard never landed is asked again");
    assert!(quiet_pulls(&mut asks, &pending).is_empty(), "one ended stream wakes its download for ever");

    note_shard_streaming(&mut asks, &cid, 2, "ann-1", "us");
    let stream = shard_stream_id(&cid, 2, "ann-1", "us");
    let stale = |asks: &mut ShardAsks| {
        let s = asks.streaming.values_mut().next().unwrap();
        s.at = std::time::Instant::now() - SHARD_STREAM_WAIT;
    };
    stale(&mut asks);
    note_stream_bytes(&mut asks, &stream, 10);
    assert!(quiet_pulls(&mut asks, &pending).is_empty(), "a stream that still moves was given up");
    stale(&mut asks);
    note_stream_bytes(&mut asks, &stream, 10);
    assert_eq!(quiet_pulls(&mut asks, &pending).len(), 1, "a stream with no new bytes is waited on");

    note_shard_streaming(&mut asks, &cid, 3, "ann-2", "us");
    let rooms = HashMap::from([("srv".to_string(), std::collections::HashSet::from(["ann-2".to_string()]))]);
    let old = |asks: &mut ShardAsks| asks.streaming.values_mut().for_each(|s| s.at -= GONE_AFTER);
    old(&mut asks);
    stop_waiting_for_the_gone(&mut asks, &rooms);
    assert!(quiet_pulls(&mut asks, &pending).is_empty());
    stop_waiting_for_the_gone(&mut asks, &HashMap::new());
    assert_eq!(quiet_pulls(&mut asks, &pending).len(), 1, "a sender that left is waited out for two minutes");
}

/// The queue of asks is bounded, by identity first, and one identity's files never take
/// every turn.
#[test]
fn asks_for_our_files_wait_in_a_fair_bounded_queue() {
    let _g = super::super::resolver::test_lock();
    let want = |asker: &str, cid: &str, si: u16| ShardWanted { asker: asker.into(), sid: "srv".into(), cid: cid.into(), si };
    let mut remade = RemadeShards::default();
    remade.want(want("bob", "bobs", 1));
    remade.want(want("bob", "bobs", 1));
    assert_eq!(remade.waiting.len(), 1, "the same ask waits twice");
    remade.waiting.clear();
    for si in 0..100 {
        remade.want(want("greedy", &format!("file-{si}"), si));
    }
    assert_eq!(remade.waiting.len(), WANTED_PER_ASKER);
    remade.want(want("bob", "bobs", 1));
    assert_eq!(remade.next().unwrap().asker, "greedy");
    assert_eq!(remade.next().unwrap().asker, "bob", "one asker's files took every turn");
    for n in 0..200 {
        for si in 0..WANTED_PER_ASKER as u16 {
            remade.want(want(&format!("member-{n}"), "one-file", si));
        }
    }
    assert!(remade.waiting.len() <= WANTED_MAX, "{} wait", remade.waiting.len());
    remade.waiting.clear();
    for n in 0..WANTED_MAX / WANTED_PER_ASKER {
        for si in 0..WANTED_PER_ASKER as u16 {
            remade.want(want(&format!("member-{n}"), "one-file", si));
        }
    }
    assert_eq!(remade.waiting.len(), WANTED_MAX, "SETUP a full queue");
    remade.want(want("late", "lates", 0));
    assert_eq!(remade.waiting.len(), WANTED_MAX);
    assert!(remade.waiting.iter().any(|(w, _)| w.asker == "late"), "a full queue shut a newcomer out");
    let taken = remade.take_wanted("one-file").len();
    assert!(taken > 0 && remade.waiting.iter().all(|(w, _)| w.cid != "one-file"));
}

/// A video goes to files/ whole at its upload, under its poster card's note, and leaves
/// with whatever takes the card's files.
#[test]
fn a_kept_video_goes_wherever_its_card_goes() {
    let _g = super::super::resolver::test_lock();
    let (states, us) = server_with(&[], 0);
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    crate::node::at_rest::init(&db, &pass).unwrap();
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let bytes = vec![5u8; 3000];
    // One video each: (post, content id, its file).
    let video = |mid: &str, posted: bool| {
        let sealed = crate::vault::pipeline::aes_encrypt(&bytes).unwrap();
        let cid = content_id(&sealed.ciphertext);
        keep_whole_video(mid, &cid, "My clip.MP4", &sealed.ciphertext, &sealed.key, &sealed.nonce, &db, &pass).unwrap();
        let manifest = VaultManifest {
            encryption_key: hex::encode(sealed.key), nonce: hex::encode(sealed.nonce), original_size: 3000,
            file_name: "My clip.MP4".into(), creator_peer_id: us.clone(), message_id: mid.into(), created_at: 100,
            ..super::tests::manifest_for(&cid, 0, 0, Vec::new())
        };
        cs.save_manifest("srv", "srv-general", &manifest).unwrap();
        if posted {
            let thumb = crate::node::VideoThumbRef { cid: cid.clone(), ext: "mp4".into(), name: "My clip.MP4".into(), size: 3000, dur_ms: 1 };
            card_in(&store, &format!("card-{mid}"), mid, &us, true, Some(&thumb));
            note_kept_video(&store, &format!("card-{mid}"), &cid, &db, &pass);
        }
        let path = kept_video_path(&format!("{cid}.mp4")).unwrap();
        assert!(path.is_file(), "{mid} was not kept");
        (cid, path)
    };
    let kept = |mid: &str| store.kept_video(&format!("card-{mid}"));

    let (cid, path) = video("m-one", true);
    assert_eq!(kept("m-one"), Some(path.clone()));
    assert_eq!(crate::node::at_rest::read_all(&path).unwrap(), bytes, "exactly the uploaded bytes");
    assert!(std::fs::read(&path).unwrap().starts_with(b"HFE1"), "it lies there readable");
    assert_eq!(own_whole_file(&store, &cid, &us), Some(path.clone()));
    assert_eq!(own_whole_file(&store, &cid, "someone-else"), None);
    let used: u64 = store.storage_breakdown().unwrap().iter().map(|(_, _, bytes, _)| *bytes).sum();
    assert_eq!(used, 3000, "the video is not counted");

    // "Clear files" of one conversation.
    assert!(store.disk_paths_for_context("channel", "srv:srv-general").unwrap().contains(&path.to_string_lossy().to_string()));
    store.null_disk_path_for_context("channel", "srv:srv-general").unwrap();
    assert_eq!(store.kept_video_names().unwrap().len(), 0);

    // The storage limit took the file: the note goes too.
    let (_, path) = video("m-two", true);
    store.reset_stale_file_paths().unwrap();
    assert!(kept("m-two").is_some(), "a video still here was forgotten");
    crate::node::at_rest::remove(&path).unwrap();
    store.reset_stale_file_paths().unwrap();
    assert_eq!(store.kept_video_names().unwrap().len(), 0);

    // Retention.
    let (_, path) = video("m-three", true);
    let name = cs.take_kept_video("card-m-three").unwrap();
    assert_eq!((kept_video_path(&name), kept("m-three")), (Some(path), None));

    // A history clear or prune names it for the unlink like any file of the post.
    let (_, path) = video("m-four", true);
    let conn = store.conn_for_test();
    conn.execute_batch("INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id) VALUES ('srv', 'srv-general', 'x', '', 1, 1, 'm-four')").unwrap();
    let cleared = store.clear_channel_history(now_secs_for_test() * 1000).expect("clear");
    crate::api::storage::unlink_cleared_files(&cleared);
    assert!(!path.exists(), "a cleared post's video stayed: {:?}", cleared.files);

    // A post that never went out, and one whose note was missed.
    let (_, fresh) = video("m-late", false);
    let (_, orphan) = video("m-never", false);
    let (_, unnoted) = video("m-missed", true);
    conn.execute_batch("UPDATE files SET kept_video = NULL").unwrap();
    conn.execute_batch(&format!(
        "UPDATE vault_manifests SET manifest_json = replace(manifest_json, '\"created_at\":100', '\"created_at\":9000') WHERE content_id = '{}'",
        fresh.file_stem().unwrap().to_string_lossy(),
    )).unwrap();
    sweep_unposted_videos(&cs, &states, &us, 100 + POST_FOLLOWS_SECS + 1, &db, &pass);
    assert!(!orphan.exists(), "a video nobody can reach stays on disk");
    assert!(fresh.exists(), "a video whose post may still follow was removed");
    assert_eq!(kept("m-missed"), Some(unnoted));

    // An upload that sent nothing leaves nothing.
    let (cid, path) = video("m-failed", false);
    forget_upload(&cs, "srv", &cid, "My clip.MP4");
    assert!(!path.exists());
    // A plain file already lies under its own card: no second copy.
    card_in(&store, "plain", "m-plain", &us, false, None);
    let sealed = crate::vault::pipeline::aes_encrypt(&bytes).unwrap();
    let cid = content_id(&sealed.ciphertext);
    keep_whole_video("m-plain", &cid, "a.pdf", &sealed.ciphertext, &sealed.key, &sealed.nonce, &db, &pass).unwrap();
    assert!(!kept_video_path(&format!("{cid}.pdf")).unwrap().exists());
}

/// A note names only a content id with a plain extension: nothing else is read or erased.
#[test]
fn a_kept_video_name_stays_in_its_folder() {
    let cid = "a".repeat(64);
    let good = kept_video_path(&format!("{cid}.mp4")).unwrap();
    assert_eq!(good.parent(), Some(crate::node::file_transfer::files_dir().as_path()));
    for bad in ["../../identity.key", "/etc/passwd", &cid, &format!("../{cid}.mp4"), "short.mp4"] {
        assert_eq!(kept_video_path(bad), None, "{bad}");
    }
    let odd = kept_video_path(&format!("{cid}.mp4/../../x")).unwrap();
    assert_eq!(odd.parent(), good.parent());
}

/// The shards our downloads pulled go once their file has opened, or a month after the last
/// one came, and nothing we hold for others does.
#[test]
fn only_shards_pulled_for_ourselves_are_dropped() {
    let _g = super::super::resolver::test_lock();
    let bob = keys(2).1;
    let (states, us) = server_with(&[&bob], 1 << 20);
    let k = kept_pdf(&bob, &vec![7u8; 5000]);
    let cs = &k.cs;
    let put = |cid: &str, si: u16, split: (u16, u16, u64)| {
        cs.store_shard("srv", cid, si, split.0, split.1, split.2, StorageTier::Standard, b"shard").unwrap();
        shard_key(cid, si)
    };
    let held = |key: &String| cs.has_shard(key).unwrap();
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    // Two members: today's placement names us for shard 0 of everything.
    let placed = put(&a, 0, (0, 0, 0));
    let pulled = put(&a, 1, (0, 0, 0));
    let uploaded = put(&a, 2, (3, 2, 900));
    let handed = put(&a, 3, (0, 0, HELD_FOR_OTHERS));
    let running = put(&b, 1, (0, 0, 0));
    let pending = HashMap::from([(b.clone(), ("srv".to_string(), 3usize, 1usize))]);
    let now = now_secs_for_test();
    let month = 30 * 86_400;
    release_pulled(cs, &states, &us, "srv", &pending, now + month - 60);
    assert!(held(&pulled), "a file whose holders are here one by one lost what it had");
    release_pulled(cs, &HashMap::new(), &us, "srv", &pending, now + 2 * month);
    assert!(held(&pulled), "shards went with nobody to say which are ours to hold");
    release_pulled(cs, &states, &us, "srv", &pending, now + month + 60);
    assert!(!held(&pulled), "a pulled shard stays for ever");
    for (key, what) in [(&placed, "placed on us"), (&uploaded, "uploaded to us"), (&handed, "handed to us"), (&running, "of a running download")] {
        assert!(held(key), "a shard {what} was dropped");
    }
    // One the uploader's own record places on us.
    let saved = put(&b, 4, (0, 0, 0));
    cs.save_placements("srv", &b, &[crate::vault::placement::ShardPlacement { shard_index: 4, target_peer: us.clone(), shard_key: saved.clone() }]).unwrap();
    release_pulled(cs, &states, &us, "srv", &HashMap::new(), now + month + 60);
    assert!(held(&saved), "a shard our record places on us was dropped");
    assert!(!held(&running));

    // A file that opened needs none of them, however young.
    let cid = k.manifest.content_id.clone();
    let of_opened = put(&cid, 1, (0, 0, 0));
    release_pulled(cs, &states, &us, "srv", &HashMap::new(), now);
    assert!(held(&of_opened), "SETUP the file has not opened yet");
    crate::vault::pipeline::write_to_cache(&cid, &crate::vault::pipeline::ext_from_filename(&k.manifest.file_name), b"opened").unwrap();
    release_pulled(cs, &states, &us, "srv", &HashMap::new(), now);
    assert!(!held(&of_opened), "the shards of a file that opened stay");
}

/// What waits for files that have not opened never takes more than half our pledge, which
/// other members' shards need: the file longest without a new shard goes first, whole.
#[test]
fn shards_of_unopened_files_keep_to_half_the_pledge() {
    let _g = super::super::resolver::test_lock();
    let bob = keys(2).1;
    let (mut states, us) = server_with(&[&bob], 400);
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let now = now_secs_for_test();
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let conn = store.conn_for_test();
    let file = |name: char, last: i64, size: usize| {
        let cid = name.to_string().repeat(64);
        for si in 1..3u16 {
            cs.store_shard("srv", &cid, si, 0, 0, 0, StorageTier::Standard, &vec![1u8; size]).unwrap();
            // The first shard of each came long ago: its last one says how fresh the file is.
            let at = if si == 1 { now - 20 * 86_400 } else { now - last };
            conn.execute("UPDATE vault_shards SET stored_at = ?1 WHERE shard_key = ?2", rusqlite::params![at, shard_key(&cid, si)]).unwrap();
        }
        cid
    };
    let held = |cid: &str| cs.list_content_shards("srv", cid).unwrap().len();
    let (new, mid, old) = (file('a', 10, 50), file('b', 20, 50), file('c', 30, 50));
    release_pulled(&cs, &states, &us, "srv", &HashMap::new(), now);
    assert_eq!((held(&new), held(&mid), held(&old)), (2, 2, 0), "300 bytes wait under a pledge of 400");

    // The newest file stays though it alone is past the room: a small pledge opens files too.
    let big = file('d', 5, 150);
    release_pulled(&cs, &states, &us, "srv", &HashMap::new(), now);
    assert_eq!((held(&big), held(&new), held(&mid)), (2, 0, 0));

    // No pledge set: still bounded.
    let (states0, _) = server_with(&[&bob], 0);
    states = states0;
    let wide = file('e', 1, 100);
    release_pulled(&cs, &states, &us, "srv", &HashMap::new(), now);
    assert_eq!((held(&wide), held(&big)), (2, 2));
    conn.execute("UPDATE vault_shards SET shard_size = ?1", [PULLED_KEPT_BYTES as i64 / 2]).unwrap();
    release_pulled(&cs, &states, &us, "srv", &HashMap::new(), now);
    assert_eq!((held(&wide), held(&big)), (2, 0));
    drop(tmp);
}

/// One identity has one share of the shards we send, over both lanes and all its devices,
/// in number and in bytes; our own devices are outside it.
#[test]
fn an_identity_has_one_share_of_our_shard_sends() {
    use crate::node::file_handler::{WebrtcSend, WebrtcSends};
    use crate::node::ws_stream_transfer::{hold_relay_places, RelayRank, StreamKind, MAX_RELAY_STREAMS_PER_ASKER, RELAY_STAGED_BYTES};
    let _g = super::super::resolver::test_lock();
    let (us, bob, bob_two, carol) = ("share-us", "share-bob", "share-bob-2", "share-carol");
    super::super::resolver::update(bob_two, bob);
    let send = |to: &str, bytes: u64, rank: RelayRank, kind: StreamKind| WebrtcSend {
        target: to.into(), kind, path: std::path::PathBuf::from("x"), total_size: bytes, rank, since: std::time::Instant::now(), asked_file: None, shard_of: None,
    };
    let shard = || StreamKind::Shard { shard_index: 1 };
    let ask = |asker: &str| ShardWanted { asker: asker.into(), sid: "srv".into(), cid: "c".repeat(64), si: 9 };
    let peers = std::collections::HashSet::from([bob.to_string(), bob_two.to_string(), carol.to_string()]);
    let judged = |sends: &WebrtcSends, asker: &str, len: u64| shard_admits(us, &ask(asker), Some(len), &peers, sends);
    let filled = |n: usize, to: &str, bytes: u64| -> WebrtcSends { (0..n).map(|i| (format!("s{i}"), send(to, bytes, RelayRank::Member, shard()))).collect() };

    let mut sends = filled(MAX_RELAY_STREAMS_PER_ASKER - 1, bob, 1);
    assert_eq!(judged(&sends, bob, 1), ShardAdmit::Start);
    // Neither what we hand a holder ourselves nor a file counts.
    sends.insert("push".into(), send(bob, 1, RelayRank::Own, shard()));
    sends.insert("file".into(), send(bob, 1, RelayRank::Member, StreamKind::File));
    assert_eq!(judged(&sends, bob, 1), ShardAdmit::Start);
    sends.insert("last".into(), send(bob_two, 1, RelayRank::Member, shard()));
    assert_eq!(judged(&sends, bob, 1), ShardAdmit::Later, "a full share takes one more");
    assert_eq!(judged(&sends, bob_two, 1), ShardAdmit::Later, "a second device brings a second share");
    assert_eq!(judged(&sends, carol, 1), ShardAdmit::Start, "one member's share shut another out");

    let heavy = filled(2, bob, RELAY_STAGED_BYTES / 2);
    assert_eq!(judged(&heavy, bob, 0), ShardAdmit::Start);
    assert_eq!(judged(&heavy, bob, 1), ShardAdmit::Later, "no bound on the bytes");
    assert_eq!(judged(&WebrtcSends::new(), bob, RELAY_STAGED_BYTES + 1), ShardAdmit::Start, "one shard alone always goes");

    // What runs over the relay is of the same share, though the next one takes the channel.
    let places = hold_relay_places(us, bob);
    assert_eq!(judged(&WebrtcSends::new(), bob, 1), ShardAdmit::Later, "a share per lane");
    drop(places);
    super::super::resolver::update("share-us-2", us);
    assert_eq!(judged(&filled(40, "share-us-2", RELAY_STAGED_BYTES), "share-us-2", 1), ShardAdmit::Start, "our own other device");
}

/// A send Dart never reports ended gives back its temp and its share; one we started waits
/// its turn longer than an answer nobody waits for.
#[test]
fn a_send_with_no_reported_end_does_not_stand_for_ever() {
    use crate::node::file_handler::{drop_outlived_sends, WebrtcSend, WebrtcSends};
    use crate::node::ws_stream_transfer::{RelayRank, StreamKind};
    let dir = crate::test_tmp::tempdir().unwrap();
    let mut sends = WebrtcSends::new();
    let mut add = |id: &str, name: &str, rank: RelayRank, mins: u64| {
        let path = dir.path().join(name);
        std::fs::write(&path, b"x").unwrap();
        sends.insert(id.into(), WebrtcSend {
            target: "bob".into(), kind: StreamKind::Shard { shard_index: 0 }, path: path.clone(), total_size: 1, rank,
            since: std::time::Instant::now() - std::time::Duration::from_secs(mins * 60), asked_file: None, shard_of: None,
        });
        path
    };
    let young = add("young", ".stream_shard_a.tmp", RelayRank::Member, 9);
    let stuck = add("stuck", ".stream_shard_b.tmp", RelayRank::Member, 11);
    let ours = add("ours", ".stream_shard_c.tmp", RelayRank::Own, 50);
    let lost = add("lost", ".stream_send_d.tmp", RelayRank::Own, 61);
    let file = add("file", ".stream_send_e.tmp", RelayRank::Member, 50);
    if let Some(send) = sends.get_mut("file") {
        send.kind = StreamKind::File;
    }
    drop_outlived_sends(&mut sends);
    let mut left: Vec<_> = sends.keys().cloned().collect();
    left.sort();
    assert_eq!(left, ["file", "ours", "young"], "an asked file waits its turn on a slow link");
    assert!(young.exists() && ours.exists() && file.exists() && !stuck.exists() && !lost.exists(), "a temp outlived its send, or went before it");
}

fn now_secs_for_test() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// A shard our own download waits for opens a file here, so a full pledge never refuses it;
/// anything else still stops at the pledge.
#[test]
fn a_full_pledge_refuses_no_shard_we_asked_for() {
    let _g = super::super::resolver::test_lock();
    let bob = keys(2).1;
    let (states, us) = server_with(&[&bob], 4);
    let (tmp, db, pass) = temp_db();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let cid = "c".repeat(64);
    let gate = |for_us| shard_write_refused(&states, &cs, &bob, "srv", &cid, 1, &us, 8, false, for_us);
    assert_eq!(gate(false), Some("our storage pledge for the server is full"));
    assert_eq!(gate(true), None);
    let mut asks = ShardAsks::default();
    stamp_shard_ask(&mut asks, &cid, 1, "bob-dev", "us", None);
    assert!(!downloading(&asks, &cid), "an ask alone (a repair's) passes the pledge");
    // A press the holders online cannot answer in full only collects: the pledge weighs it.
    assert!(!note_download(&mut asks, "srv", &cid, 1, 3, 1));
    assert!(!note_download(&mut asks, "srv", &cid, 0, 3, 0));
    assert!(!downloading(&asks, &cid), "shards of a file out of reach pass the pledge");
    assert!(note_download(&mut asks, "srv", &cid, 1, 3, 2));
    assert!(downloading(&asks, &cid));
}

/// Stop ends the download in the node: nobody is asked after it, the author least of all.
#[test]
fn stop_ends_the_download_of_the_cards_content() {
    let _g = super::super::resolver::test_lock();
    let bob = keys(2).1;
    let (_, _us) = server_with(&[&bob], 0);
    let (tmp, db, pass) = temp_db();
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let (cid, other) = ("c".repeat(64), "d".repeat(64));
    let thumb = crate::node::VideoThumbRef { cid: cid.clone(), ext: "mp4".into(), name: "v.mp4".into(), size: 40, dur_ms: 1 };
    card_in(&store, "poster", "m-vid", &bob, true, Some(&thumb));
    let doc = real_card(&store, &bob, "m-doc", &[1u8; 40]);
    store.link_file_content(&doc, &other).unwrap();
    for (card, cid) in [("poster", &cid), (doc.as_str(), &other)] {
        let mut asks = ShardAsks::default();
        let mut pending = HashMap::from([(cid.clone(), ("srv".to_string(), 1usize, 1usize)), ("e".repeat(64), ("srv".to_string(), 1, 1))]);
        stamp_shard_ask(&mut asks, cid, 0, "bob-dev", "us", None);
        holder_lacks_shard(&mut asks, cid, "bob-dev");
        stop_download(&mut asks, &mut pending, card, &db, &pass);
        assert_eq!(pending.len(), 1, "{card}: the download goes on, or another one stopped");
        assert!(!take_shard_ask(&mut asks, cid, 0, "bob-dev") && quiet_pulls(&mut asks, &pending).is_empty(), "{card}: its asks go on");
    }
    drop(tmp);
}

// sr-t0
/// The held-piece gate by the posts we hold of a file: refused only when every one in this
/// server is deleted, and never to our own devices.
#[test]
fn a_held_piece_leaves_while_one_post_of_it_stands() {
    let _g = super::super::resolver::test_lock();
    let (bob, carol) = (keys(2).1, keys(3).1);
    let (states, us) = server_with(&[&bob, &carol], 0);
    let (_tmp, db, pass) = temp_db();
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &_tmp.path().join("vault")).unwrap();
    let cid = "c".repeat(64);
    let asked_by = |asker: &str| shard_serve_refused(&states, &cs, &store, asker, &us, "srv", &cid);
    let gone = Some("every post of it is deleted");
    let conn = store.conn_for_test();
    let post = |mid: &str, hidden: bool| {
        conn.execute(
            "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id, hidden_at) VALUES ('srv', 'srv-general', 'x', '', 0, 1, ?1, ?2)",
            rusqlite::params![mid, hidden.then_some(5)],
        )
        .unwrap();
    };
    assert_eq!(asked_by(&carol), None, "no card of it here: as before");

    // A linked card and a video's poster alike.
    let video = crate::node::VideoThumbRef { cid: cid.clone(), ext: "mp4".into(), name: "v.mp4".into(), size: 40, dur_ms: 1 };
    card_in(&store, "linked", "m-linked", &bob, false, None);
    store.link_file_content("linked", &cid).unwrap();
    assert_eq!(asked_by(&carol), None, "a post that has not come yet is not a deleted one");
    post("m-linked", true);
    assert_eq!(asked_by(&carol), gone);
    assert_eq!(asked_by(&us), None, "our own other device");
    card_in(&store, "poster", "m-poster", &bob, true, Some(&video));
    post("m-poster", false);
    assert_eq!(asked_by(&carol), None, "one post of it stands");
    conn.execute_batch("UPDATE channel_messages SET hidden_at = 5").unwrap();
    assert_eq!(asked_by(&carol), gone);

    // A card outside this server speaks for no post of it.
    for (context_type, context_id) in [("dm", bob.as_str()), ("channel", "other:other-general")] {
        conn.execute("UPDATE files SET context_type = ?1, context_id = ?2, message_id = 'm-live' WHERE file_id = 'poster'", [context_type, context_id]).unwrap();
        assert_eq!(asked_by(&carol), gone, "a {context_type} card opened a deleted post's file");
    }
    // Only cards elsewhere: none here, as before.
    conn.execute_batch("DELETE FROM files WHERE file_id = 'linked'").unwrap();
    assert_eq!(asked_by(&carol), None);
    // Cards that cannot be read open nothing.
    conn.execute_batch("ALTER TABLE files RENAME TO files_away").unwrap();
    assert_eq!(asked_by(&carol), gone);
}

/// A channel post `mid` in srv-general, deleted or not.
fn sr0_post(store: &crate::storage::MessageStore, mid: &str, hidden: bool) {
    store
        .conn_for_test()
        .execute(
            "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id, hidden_at) VALUES ('srv', 'srv-general', 'x', '', 0, 1, ?1, ?2)",
            rusqlite::params![mid, hidden.then_some(5)],
        )
        .unwrap();
}

/// A manifest that came before its card links nothing: the post it names is judged all the
/// same, and a live post of the content still opens the piece.
#[test]
fn sr0_the_post_a_held_manifest_names_is_judged_without_a_link() {
    let _g = super::super::resolver::test_lock();
    let (bob, carol) = (keys(2).1, keys(3).1);
    let (states, us) = server_with(&[&bob, &carol], 1 << 29);
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let elsewhere = temp_db();
    let (m, _) = erasure_file(&crate::storage::MessageStore::open(&elsewhere.1, &elsewhere.2).unwrap(), &bob, "m-late", &vec![7u8; 5000]);
    ingest_vault_manifest(&states, &us, &bob, "srv", "srv-general", &serde_json::to_string(&m).unwrap(), &db, &pass);
    assert!(cs.load_manifest(&m.content_id).unwrap().is_some(), "SETUP the manifest is held");
    let asked_by = |asker: &str| shard_serve_refused(&states, &cs, &store, asker, &us, "srv", &m.content_id);
    assert_eq!(asked_by(&carol), None, "a post that has not come yet is not a deleted one");
    let fid = real_card(&store, &bob, "m-late", &vec![7u8; 5000]);
    assert_eq!(store.get_content_id_for_file(&fid).unwrap(), None, "SETUP the card is not linked");
    // Another member's deleted card that claims the content.
    let claim = crate::node::VideoThumbRef { cid: m.content_id.clone(), ext: "mp4".into(), name: "v.mp4".into(), size: 40, dur_ms: 1 };
    card_in(&store, "claim", "m-claim", &carol, true, Some(&claim));
    sr0_post(&store, "m-claim", true);
    assert_eq!(asked_by(&carol), None, "the post the manifest names stands");
    store.conn_for_test().execute_batch("DELETE FROM files WHERE file_id = 'claim'").unwrap();
    sr0_post(&store, "m-late", true);
    assert_eq!(asked_by(&carol), Some("every post of it is deleted"));
    assert_eq!(asked_by(&us), None, "our own other device");
    card_in(&store, "again", "m-again", &bob, false, None);
    store.link_file_content("again", &m.content_id).unwrap();
    sr0_post(&store, "m-again", false);
    assert_eq!(asked_by(&carol), None, "another post of it stands");
}

/// Who joined after the post holds its card and a candidate, which links nothing: its post is
/// judged too, also once the sweep has taken the key out of the candidate.
#[test]
fn sr0_the_post_of_a_candidates_card_is_judged_before_and_after_the_sweep() {
    let _g = super::super::resolver::test_lock();
    let (bob, carol) = (keys(2).1, keys(3).1);
    let (states, us) = server_with(&[&bob, &carol], 1 << 29);
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let (m, _) = erasure_file(&store, &bob, "m-old", &vec![7u8; 5000]);
    let fid = store.get_files_for_message("m-old").unwrap().remove(0).file_id;
    sr0_post(&store, "m-old", false);
    hear_handed_manifests(&store, "srv", "srv-general", &carol, &[(fid.clone(), "m-old".into(), serde_json::to_string(&m).unwrap())], &db, &pass);
    let asked_by = |asker: &str| shard_serve_refused(&states, &cs, &store, asker, &us, "srv", &m.content_id);
    assert_eq!(cs.cards_heard_for(&m.content_id).unwrap(), std::slice::from_ref(&fid), "SETUP the candidate is heard");
    assert_eq!(asked_by(&carol), None);
    // Another author's deleted card that claims the content never closes a live one.
    let claim = crate::node::VideoThumbRef { cid: m.content_id.clone(), ext: "mp4".into(), name: "v.mp4".into(), size: 40, dur_ms: 1 };
    card_in(&store, "claim", "m-claim", &carol, true, Some(&claim));
    sr0_post(&store, "m-claim", true);
    assert_eq!(asked_by(&carol), None, "the candidate's own post stands");
    store.conn_for_test().execute_batch("UPDATE channel_messages SET hidden_at = 5").unwrap();
    assert_eq!(asked_by(&carol), Some("every post of it is deleted"));
    store.conn_for_test().execute_batch("DELETE FROM files WHERE file_id = 'claim'").unwrap();
    assert_eq!(asked_by(&carol), Some("every post of it is deleted"));
    assert_eq!(sweep_heard_manifests(&cs, &states, 1), 1);
    assert_eq!(asked_by(&carol), Some("every post of it is deleted"), "the sweep opened the piece again");
}

/// A blocked member and a server the relay refuses get no held piece either.
#[test]
fn sr0_no_held_piece_for_a_blocked_member_or_a_refused_server() {
    let _g = super::super::resolver::test_lock();
    let (bob, carol) = (keys(2).1, keys(3).1);
    let (states, us) = server_with(&[&bob, &carol], 0);
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let cid = "c".repeat(64);
    let asked_by = |asker: &str| shard_serve_refused(&states, &cs, &store, asker, &us, "srv", &cid);
    let again = |asker: &str| shard_repeat_refused(&states, asker, &us, "srv", &cid, &db, &pass);
    assert_eq!((asked_by(&bob), again(&bob)), (None, false));
    crate::node::blocklist::block(&bob);
    let (blocked, repeat) = (asked_by(&bob), again(&bob));
    let other = asked_by(&carol);
    crate::node::blocklist::clear_for_test();
    assert_eq!((blocked, repeat, other), (Some("blocked"), true, None));
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(super::super::relay_denial::with_denials(async {
        super::super::relay_denial::current().deny("srv", std::time::Instant::now());
        for asker in [&bob, &us] {
            assert_eq!(asked_by(asker), Some("the relay does not carry its server"));
            assert!(again(asker));
        }
    }));
}

/// A shard already on its way is judged as an ask is before it goes again: by the posts we
/// made of the file, one in a channel the asker reads being enough, and by their deletion.
#[test]
fn sr0_a_shard_is_judged_again_before_it_is_repeated() {
    let _g = super::super::resolver::test_lock();
    let (bob, stranger) = (keys(2).1, keys(4).1);
    let (mut states, us) = server_with(&[&bob], 0);
    let k = kept_pdf(&us, &vec![7u8; 5000]);
    let (db, pass) = (k.tmp.path().join("vault.db").to_string_lossy().into_owned(), "ab".repeat(32));
    let again = |states: &HashMap<String, ServerState>, asker: &str| {
        shard_repeat_refused(states, asker, &us, "srv", &k.manifest.content_id, &db, &pass)
    };
    assert!(!again(&states, &bob));
    assert!(again(&states, &stranger), "someone who is no member");

    // Its channel closed since; a second post of ours in one Bob reads opens it.
    let state = states.get_mut("srv").unwrap();
    let open = state.channels["srv-general"].clone();
    state.channels.insert("srv-open".into(), open);
    state.channels.get_mut("srv-general").unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
    assert!(again(&states, &bob), "a channel Bob no longer reads");
    k.store
        .insert_file_metadata("second", "a.pdf", "pdf", "application/pdf", 5000, 0, false, None, None, Some("m-second"), "channel", "srv:srv-open", &us, true, 1, None, None, None)
        .unwrap();
    k.store.link_file_content("second", &k.manifest.content_id).unwrap();
    assert!(!again(&states, &bob), "a post of ours Bob reads");

    sr0_post(&k.store, "m-doc", true);
    sr0_post(&k.store, "m-second", true);
    assert!(again(&states, &bob), "a deleted post's shard went again");
    assert!(!again(&states, &us), "our own other device");
    let folder = k.tmp.path().to_string_lossy().into_owned();
    assert!(shard_repeat_refused(&states, &us, &us, "srv", &k.manifest.content_id, &folder, &pass), "posts that cannot be read");
}

/// A creator's manifest kept beside another's survives a writer working at the same time: a
/// candidate lost there is never sent again, and a held piece is judged without it.
#[test]
fn sr0_a_candidate_is_kept_while_another_writer_works() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const CARDS: usize = 150;
    let _g = super::super::resolver::test_lock();
    let (bob, carol) = (keys(2).1, keys(3).1);
    let (states, us) = server_with(&[&bob, &carol], 0);
    let (tmp, db, pass) = temp_db();
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
    let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
    let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
    let base = erasure_file(&store, &bob, "m-base", &[1u8; 100]).0;
    let ours: Vec<VaultManifest> = (0..CARDS)
        .map(|i| {
            let mid = format!("m-{i}");
            real_card(&store, &bob, &mid, &[2u8; 40]);
            let m = VaultManifest { content_id: format!("{i:064x}"), message_id: mid, ..base.clone() };
            cs.save_manifest("srv", "srv-general", &VaultManifest { creator_peer_id: carol.clone(), message_id: "m-carol".into(), ..m.clone() }).unwrap();
            m
        })
        .collect();
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let (done, db, pass) = (done.clone(), db.clone(), pass.clone());
        move || {
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            while !done.load(Ordering::SeqCst) {
                let _ = store.conn_for_test().execute("UPDATE files SET chunk_count = chunk_count + 1 WHERE message_id = 'm-base'", []);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
    });
    for m in &ours {
        ingest_vault_manifest(&states, &us, &bob, "srv", "srv-general", &serde_json::to_string(m).unwrap(), &db, &pass);
    }
    done.store(true, Ordering::SeqCst);
    writer.join().unwrap();
    let kept = ours.iter().filter(|m| !cs.cards_heard_for(&m.content_id).unwrap().is_empty()).count();
    assert_eq!(kept, CARDS, "candidates kept");
}
