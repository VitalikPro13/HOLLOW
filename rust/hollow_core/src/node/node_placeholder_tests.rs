use super::*;
use crate::identity::native_identity::NativeKeypair;
use crate::node::types::{FileHeaderPayload, SyncFileMetaItem};
use crate::storage::messages::RowV4;

const LIMIT: u64 = DEFAULT_MAX_FILE_SIZE;
const PIN: &str = "aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11aa11";

fn blob() -> serde_json::Value {
    serde_json::json!({
        "id": "ab".repeat(32), "key": "cd".repeat(32), "nonce": "ef".repeat(8), "salt": "01".repeat(16),
        "size": LIMIT + 1, "scope": "personal", "nodes": ["23".repeat(16)],
    })
}

fn header_json(extra: serde_json::Value) -> serde_json::Value {
    let mut h = serde_json::json!({
        "fid": "f1", "name": "film.mkv", "ext": "mkv", "mime": "video/x-matroska", "size": LIMIT + 1,
        "chunks": 0, "ts": 1_000, "mid": "m1", "blob_pin": PIN, "author": "friend",
    });
    for (k, v) in extra.as_object().unwrap() {
        h[k] = v.clone();
    }
    h
}

fn header(extra: serde_json::Value) -> FileHeaderPayload {
    serde_json::from_value(header_json(extra)).expect("a header")
}

fn held_of(slot: serde_json::Value) -> Option<Box<HeldBlobRef>> {
    header(serde_json::json!({ "blob": slot })).held_ref
}

/// A fresh store holding `author`'s pinned post `m1` naming `f1`, with its card.
fn store_by(tmp: &crate::test_tmp::TestDir, author: &str) -> crate::storage::MessageStore {
    let s = crate::storage::MessageStore::open(tmp.path().join("w2.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
    s.insert(author, "the film", false, 1_000, Some("sig"), Some("pk"), Some("m1"), None, Some("f1"), Some(1_000_000), None, RowV4::new(Some(PIN), None)).unwrap();
    s.insert_file_metadata("f1", "film.mkv", "mkv", "video/x-matroska", LIMIT + 1, 0, false, None, None, Some("m1"), "dm", author, author, false, 1_000, None, None, None).unwrap();
    s
}

fn store(tmp: &crate::test_tmp::TestDir) -> crate::storage::MessageStore {
    store_by(tmp, "friend")
}

fn claim<'a>(sender: &'a str) -> Claim<'a> {
    Claim { fid: "f1", mid: Some("m1"), sid: None, size: LIMIT + 1, share_backed: false, pin: Some(PIN), author: Some("friend"), sender }
}

fn pinned(s: &crate::storage::MessageStore) -> bool {
    s.get_file_metadata("f1").unwrap().unwrap().node_pinned
}

fn kp(tag: u8) -> NativeKeypair {
    let mut b = [0u8; 32];
    for (i, slot) in b.iter_mut().enumerate() {
        *slot = tag.wrapping_add(i as u8).wrapping_mul(29).wrapping_add(3);
    }
    NativeKeypair::from_secret_bytes(&b)
}

/// `master`'s roster counting `devices`, held in `s` (the resolver follows it).
fn counted(s: &crate::storage::MessageStore, master: &NativeKeypair, devices: &[&NativeKeypair]) {
    let r = crate::identity::roster::Roster::legacy_for_test(master, devices);
    crate::node::roster_book::merge_for_test(s, &r, "local-unused", "");
}

#[test]
fn w2_a_blob_slot_is_kept_as_it_came_and_never_refuses_its_header() {
    let held = held_of(blob()).expect("a well-shaped ref is kept");
    let back: serde_json::Value = serde_json::from_str(held.json()).unwrap();
    assert_eq!(back, blob(), "kept as the same JSON");
    for junk in [serde_json::json!("a string"), serde_json::json!([1, 2]), serde_json::json!(7), serde_json::Value::Null, serde_json::json!(true)] {
        assert!(held_of(junk.clone()).is_none(), "{junk}: only an object is kept, and the header still parses");
    }
    assert!(header(serde_json::json!({})).held_ref.is_none());
    // A field a later 0.16 may add rides along; the ref stays under the cap.
    let mut more = blob();
    more["hint"] = serde_json::json!("abc");
    more["n"] = serde_json::json!(4);
    more["list"] = serde_json::json!(["x", "y"]);
    let kept: serde_json::Value = serde_json::from_str(held_of(more.clone()).expect("kept").json()).unwrap();
    assert_eq!(kept, more);
    let mut big = blob();
    big["pad"] = serde_json::json!("x".repeat(MAX_HELD_REF_BYTES));
    assert!(held_of(big).is_none(), "an oversized slot is dropped");
    // Exactly at the cap is kept, one byte more is not.
    let base = serde_json::to_string(&blob()).unwrap().len();
    let pad = |n: usize| {
        let mut b = blob();
        b["p"] = serde_json::json!("x".repeat(n));
        b
    };
    let at_cap = MAX_HELD_REF_BYTES - base - r#","p":"""#.len();
    assert_eq!(held_of(pad(at_cap)).map(|h| h.json().len()), Some(MAX_HELD_REF_BYTES), "a slot at the cap is kept");
    assert!(held_of(pad(at_cap + 1)).is_none());
    // Inside the tagged envelope, as it rides Olm.
    let mut env = header_json(serde_json::json!({ "blob": blob() }));
    env["t"] = serde_json::json!("file_hdr");
    match serde_json::from_value::<crate::node::types::MessageEnvelope>(env).expect("the envelope parses") {
        crate::node::types::MessageEnvelope::FileHeader { inner } => assert!(inner.held_ref.is_some()),
        _ => panic!("a file header"),
    }
}

/// Only a ref with a 0.16 `BlobRef`'s shape is kept; anything else keeps nothing and never
/// refuses its header.
#[test]
fn w2_only_a_well_shaped_ref_is_kept() {
    let with = |k: &str, v: serde_json::Value| {
        let mut b = blob();
        b[k] = v;
        b
    };
    let without = |k: &str| {
        let mut b = blob();
        b.as_object_mut().unwrap().remove(k);
        b
    };
    assert!(held_of(without("nodes")).is_some(), "the node hint is optional");
    let refused = [
        ("no id", without("id")),
        ("no key", without("key")),
        ("no nonce", without("nonce")),
        ("no salt", without("salt")),
        ("no size", without("size")),
        ("no scope", without("scope")),
        ("a short id", with("id", serde_json::json!("ab"))),
        ("an upper-case key", with("key", serde_json::json!("CD".repeat(32)))),
        ("a long nonce", with("nonce", serde_json::json!("ef".repeat(9)))),
        ("a salt of the wrong kind", with("salt", serde_json::json!(7))),
        ("a size of zero", with("size", serde_json::json!(0))),
        ("a size past a node's largest", with("size", serde_json::json!(MAX_NODE_FILE_BYTES + 1))),
        ("a negative size", with("size", serde_json::json!(-1))),
        ("a size as text", with("size", serde_json::json!("5"))),
        ("another scope", with("scope", serde_json::json!("server"))),
        ("a bad node id", with("nodes", serde_json::json!(["zz"]))),
        ("too many nodes", with("nodes", serde_json::json!(vec!["23".repeat(16); 17]))),
        ("nodes as an object", with("nodes", serde_json::json!({ "a": 1 }))),
        ("a nested unknown field", with("x", serde_json::json!({ "a": 1 }))),
        ("an unknown field of null", with("x", serde_json::Value::Null)),
        ("an escaped string", with("x", serde_json::json!("a\"b"))),
    ];
    for (why, slot) in refused {
        assert!(held_of(slot).is_none(), "{why}: kept");
    }
    assert!(held_of(with("nodes", serde_json::json!(vec!["23".repeat(16); 16]))).is_some(), "16 node ids");
    let dup = format!(r#"{{"fid":"f1","name":"a","ext":"mkv","mime":"v","size":1,"chunks":0,"ts":1,"blob":{},"x":1}}"#, {
        let mut t = serde_json::to_string(&blob()).unwrap();
        t.pop();
        t + &format!(r#","id":"{}"}}"#, "ef".repeat(32))
    });
    let h: FileHeaderPayload = serde_json::from_str(&dup).expect("the header parses");
    assert!(h.held_ref.is_none(), "a repeated field is no ref");
}

/// Review F3: a huge slot is counted as it is read; nothing past the cap is ever buffered,
/// and the header around it still parses.
#[test]
fn w2_a_huge_slot_buffers_nothing_past_the_cap() {
    let mut text = String::from(r#"{"fid":"f1","name":"a","ext":"mkv","mime":"v","size":1,"chunks":0,"ts":1,"blob":{"#);
    for i in 0..60_000 {
        text.push_str(&format!(r#""k{i}":"v","#));
    }
    text.push_str(&format!(r#""huge":"{}"}}}}"#, "x".repeat(1 << 20)));
    assert!(text.len() > 1 << 20);
    PEAK.with(|p| p.set(0));
    let h: FileHeaderPayload = serde_json::from_str(&text).expect("the header parses");
    assert!(h.held_ref.is_none(), "an oversized slot keeps nothing");
    assert!(PEAK.with(|p| p.get()) <= MAX_HELD_REF_BYTES, "the capture buffered past the cap");
    // One value larger than the cap is measured before it is copied.
    let one = format!(r#"{{"fid":"f1","name":"a","ext":"mkv","mime":"v","size":1,"chunks":0,"ts":1,"blob":{{"id":"{}"}}}}"#, "a".repeat(1 << 20));
    PEAK.with(|p| p.set(0));
    assert!(serde_json::from_str::<FileHeaderPayload>(&one).unwrap().held_ref.is_none());
    assert!(PEAK.with(|p| p.get()) <= MAX_HELD_REF_BYTES);
}

#[test]
fn w2_this_build_never_sends_or_prints_a_held_ref() {
    let h = header(serde_json::json!({ "blob": blob() }));
    let wire = serde_json::to_string(&h).unwrap();
    assert!(!wire.contains("\"blob\"") && !wire.contains(&"cd".repeat(32)), "a re-serialized header carries no ref");
    let shown = format!("{h:?}");
    assert!(!shown.contains(&"cd".repeat(32)), "Debug shows no key");
    let card: SyncFileMetaItem = serde_json::from_value(serde_json::json!({
        "fid": "f1", "name": "a", "ext": "mkv", "mime": "v", "size": 1, "img": false, "ts": 1, "sender": "friend", "blob": blob(),
    }))
    .unwrap();
    assert!(card.held_ref.is_some(), "a synced card keeps its slot");
    assert!(!serde_json::to_string(&card).unwrap().contains("\"blob\""), "and never re-serves it");
}

#[test]
fn w2_a_node_card_needs_the_authors_pinned_post() {
    let _g = crate::node::resolver::test_lock();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let s = store(&tmp);
    assert!(lands(&s, "me", &claim("friend")));
    let refused: [(&str, Claim<'_>); 10] = [
        ("a channel file", Claim { sid: Some("srv"), ..claim("friend") }),
        ("a Share delivers it", Claim { share_backed: true, ..claim("friend") }),
        ("within the send limit", Claim { size: LIMIT, ..claim("friend") }),
        ("past what a node holds", Claim { size: MAX_NODE_FILE_BYTES + 1, ..claim("friend") }),
        ("no pin", Claim { pin: None, ..claim("friend") }),
        ("another pin", Claim { pin: Some("bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22bb22"), ..claim("friend") }),
        ("no post", Claim { mid: None, ..claim("friend") }),
        ("another post", Claim { mid: Some("m2"), ..claim("friend") }),
        ("no author", Claim { author: None, ..claim("friend") }),
        ("another author", Claim { author: Some("mallory"), ..claim("friend") }),
    ];
    for (why, c) in refused {
        assert!(!lands(&s, "me", &c), "{why}: lands as a node card");
    }
    assert!(lands(&s, "me", &Claim { size: MAX_NODE_FILE_BYTES, ..claim("friend") }), "a node's largest file");
    s.set_dm_message_hidden("m1", 9_000).unwrap();
    assert!(!lands(&s, "me", &claim("friend")), "a deleted post");
}

/// Review F4: only a device the author's (or our own) roster COUNTS hands us a ref; a device
/// the resolver links but the roster does not count leaves the slot open for the author.
#[test]
fn w2_only_a_counted_device_of_the_author_or_ours_hands_us_a_ref() {
    let _g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    let (fm, fd, linked) = (kp(41), kp(42), kp(43));
    let (author, dev, loose) = (fm.peer_id(), fd.peer_id(), linked.peer_id());
    let tmp = crate::test_tmp::tempdir().unwrap();
    let s = store_by(&tmp, &author);
    counted(&s, &fm, &[&fd]);
    crate::node::resolver::update(&loose, &author);
    assert_eq!(crate::node::resolver::resolve(&loose), author, "the resolver links it");
    let held = held_of(blob()).unwrap();
    let c = |sender| Claim { author: Some(author.as_str()), ..claim(sender) };
    for (why, sender) in [("a linked device the roster does not count", loose.as_str()), ("the bare master", author.as_str()), ("a stranger", "mallory")] {
        assert!(land(&s, "me", &c(sender), Some(&held)), "{why}: the card is marked whoever delivered it");
        assert!(s.held_blob_ref("f1").is_none(), "{why}: handed us a ref");
    }
    assert!(pinned(&s));
    assert!(land(&s, "me", &c(&dev), Some(&held)));
    assert_eq!(s.held_blob_supplier("f1"), Some(dev), "the author's counted device fills the slot");
    crate::node::resolver::clear_all();
}

/// Review F4: a ref from the author's counted device replaces one from anyone else (our own
/// device included), never the other way round, and the first of the author's stays.
#[test]
fn w2_the_authors_ref_replaces_any_other() {
    let _g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    let (fm, fd, fd2, mm, md, md2) = (kp(51), kp(52), kp(53), kp(54), kp(55), kp(56));
    let (author, me) = (fm.peer_id(), mm.peer_id());
    let (ours, ours2, first, second) = (md.peer_id(), md2.peer_id(), fd.peer_id(), fd2.peer_id());
    let tmp = crate::test_tmp::tempdir().unwrap();
    let s = store_by(&tmp, &author);
    counted(&s, &fm, &[&fd, &fd2]);
    counted(&s, &mm, &[&md, &md2]);
    let held = held_of(blob()).unwrap();
    let c = |sender| Claim { author: Some(author.as_str()), ..claim(sender) };
    assert!(land(&s, &me, &c(&ours), Some(&held)));
    assert_eq!(s.held_blob_supplier("f1").as_deref(), Some(ours.as_str()), "our own counted device may");
    land(&s, &me, &c(&ours2), Some(&held));
    assert_eq!(s.held_blob_supplier("f1").as_deref(), Some(ours.as_str()), "only the author's device replaces a held ref");
    land(&s, &me, &c(&first), Some(&held));
    assert_eq!(s.held_blob_supplier("f1").as_deref(), Some(first.as_str()), "the author's ref replaces ours");
    land(&s, &me, &c(&ours), Some(&held));
    land(&s, &me, &c(&second), Some(&held));
    assert_eq!(s.held_blob_supplier("f1").as_deref(), Some(first.as_str()), "nothing replaces the author's first");
    crate::node::resolver::clear_all();
}

/// Review F1, adapted to the lead's decision: a card with or without a ref is an ordinary
/// card here. Nothing marks it so that a pull is refused, and the pulled bytes pass the gate.
#[test]
fn w2_review_a_refless_card_is_not_marked_node_only() {
    let _g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let s = store(&tmp);
    assert!(land(&s, "me", &claim("friend"), None), "a ref-less card is pinned");
    let row = s.get_file_metadata("f1").unwrap().unwrap();
    assert!(row.node_pinned && row.completed_at.is_none());
    let column: i64 = s
        .conn_for_test()
        .query_row("SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = 'node_only'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(column, 0, "0.15 never creates 0.16's node_only mark");
    // The bytes a pull from the author brings land through the self-certifying id.
    let bytes = b"the real bytes";
    let sha = crate::node::file_commit::sha256_hex(bytes);
    let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
        author: "friend", mid: "m1", size: bytes.len() as u64, sha256: &sha, name: "film.mkv", ext: "mkv", vthumb: None,
    });
    let committed = crate::storage::StoredFile { file_id: fid, size_bytes: bytes.len() as u64, sha256: Some(sha.clone()), ..row };
    assert_eq!(crate::node::file_commit::content_refused(&committed, bytes.len() as u64, &sha), None, "a pinned card takes its own bytes");
    assert!(crate::node::file_commit::content_refused(&committed, bytes.len() as u64, &"00".repeat(32)).is_some(), "and only them");
}

/// Review (lead ask b): no ref is held for a card whose author's pinned post is missing,
/// whoever supplies it, on the sync path too.
#[test]
fn w2_review_no_ref_is_held_without_the_pinned_post() {
    let _g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let s = store(&tmp);
    let card: SyncFileMetaItem = serde_json::from_value(serde_json::json!({
        "fid": "f1", "name": "film.mkv", "ext": "mkv", "mime": "video/x-matroska", "size": LIMIT + 1, "img": false,
        "ts": 1, "sender": "friend", "blob": blob(),
    }))
    .unwrap();
    for (why, pin, mid) in [("no pin", None, "m1"), ("another pin", Some(&*"bb".repeat(32)), "m1"), ("another post", Some(PIN), "m9")] {
        assert!(!land_synced(&s, "me", "friend", &card, mid, "friend", pin), "{why}: landed");
        assert!(s.held_blob_ref("f1").is_none(), "{why}: a ref was held");
        assert!(!pinned(&s), "{why}: marked");
    }
    // A channel header never passes the predicate, though the DM store holds the pinned post.
    assert!(!lands(&s, "me", &Claim { sid: Some("srv"), ..claim("friend") }));
}

#[test]
fn w2_the_push_fetch_leaves_only_a_possible_node_card_header_to_the_app() {
    assert!(for_the_app(&header(serde_json::json!({}))));
    for (why, extra) in [
        ("a channel header", serde_json::json!({ "sid": "srv", "cid": "gen" })),
        ("a Share", serde_json::json!({ "share_ref": { "root_hash": "r", "key": "k" } })),
        ("inline bytes", serde_json::json!({ "inline_bytes": "AAAA" })),
        ("no pin", serde_json::json!({ "blob_pin": null })),
        ("within the limit", serde_json::json!({ "size": LIMIT })),
        ("past a node's largest", serde_json::json!({ "size": MAX_NODE_FILE_BYTES + 1 })),
    ] {
        assert!(!for_the_app(&header(extra)), "{why}: kept for the app");
    }
}

/// The Olm header arm: an UNASKED node-pinned header lands its card through the size gate's
/// exemption and takes no bytes past the send limit (no inline write, decline or stream); an
/// explicit pull keeps the ordinary path. These byte paths have no other signal without
/// 34 MiB of real bytes.
#[test]
fn w2_the_olm_arm_lands_an_unasked_node_card_without_bytes() {
    let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs"))
        .expect("read swarm.rs")
        .replace("\r\n", "\n");
    let start = src.find("Ok(MessageEnvelope::FileHeader { inner }) => {").expect("the Olm header arm");
    let arm = &src[start..start + src[start..].find("// -- Vault shard receive handlers --").expect("its end")];
    for wired in [
        "let node_backed = super::node_placeholder::lands(&store, master_peer_str, &node_claim);",
        "if !explicitly_requested\n                        && let Some(reason) = file_handler::header_size_refused(",
        "server_states, sid.as_deref(), size, share_ref.is_some(), node_backed,",
        "let card_only = node_backed && !explicitly_requested;",
        "super::node_placeholder::land(&store, master_peer_str, &node_claim, held_ref.as_deref());",
        "if !already_complete && !card_only && share_ref.is_none() && ctx_type == \"dm\" {",
        "if !already_complete && !inline_done && !auto_ok && !card_only",
        "if !already_complete && !inline_done && auto_ok && !card_only && share_ref.is_none()",
    ] {
        assert!(arm.contains(wired), "swarm.rs Olm FileHeader arm lost: {wired}");
    }
    assert!(!arm.contains("node_only"), "nothing in the arm refuses a node card's pull");
}
