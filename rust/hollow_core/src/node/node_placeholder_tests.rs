use super::*;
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

/// A fresh store holding the friend's pinned post `m1` naming `f1`, with its card.
fn store(tmp: &crate::test_tmp::TestDir) -> crate::storage::MessageStore {
    let s = crate::storage::MessageStore::open(tmp.path().join("w2.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
    s.insert("friend", "the film", false, 1_000, Some("sig"), Some("pk"), Some("m1"), None, Some("f1"), Some(1_000_000), None, RowV4::new(Some(PIN), None)).unwrap();
    s.insert_file_metadata("f1", "film.mkv", "mkv", "video/x-matroska", LIMIT + 1, 0, false, None, None, Some("m1"), "dm", "friend", "friend", false, 1_000, None, None, None).unwrap();
    s
}

fn claim<'a>(sender: &'a str) -> Claim<'a> {
    Claim { fid: "f1", mid: Some("m1"), sid: None, size: LIMIT + 1, share_backed: false, pin: Some(PIN), author: Some("friend"), sender }
}

#[test]
fn w2_a_blob_slot_is_kept_as_it_came_and_never_refuses_its_header() {
    let h = header(serde_json::json!({ "blob": blob() }));
    let held = h.held_ref.as_deref().expect("an object slot is kept");
    let back: serde_json::Value = serde_json::from_str(held.json()).unwrap();
    assert_eq!(back, blob(), "kept as the same JSON");
    for junk in [serde_json::json!("a string"), serde_json::json!([1, 2]), serde_json::json!(7), serde_json::Value::Null, serde_json::json!(true)] {
        let h = header(serde_json::json!({ "blob": junk }));
        assert!(h.held_ref.is_none(), "{junk}: only an object is kept, and the header still parses");
    }
    let big = serde_json::json!({ "pad": "x".repeat(MAX_HELD_REF_BYTES) });
    assert!(header(serde_json::json!({ "blob": big })).held_ref.is_none(), "an oversized slot is dropped");
    let edge = serde_json::json!({ "p": "x".repeat(MAX_HELD_REF_BYTES - 8) });
    assert_eq!(serde_json::to_string(&edge).unwrap().len(), MAX_HELD_REF_BYTES);
    assert!(header(serde_json::json!({ "blob": edge })).held_ref.is_some(), "a slot at the cap is kept");
    assert!(header(serde_json::json!({})).held_ref.is_none());
    // Inside the tagged envelope (flattened), as it rides Olm.
    let mut env = header_json(serde_json::json!({ "blob": blob() }));
    env["t"] = serde_json::json!("file_hdr");
    match serde_json::from_value::<crate::node::types::MessageEnvelope>(env).expect("the envelope parses") {
        crate::node::types::MessageEnvelope::FileHeader { inner } => assert!(inner.held_ref.is_some()),
        _ => panic!("a file header"),
    }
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
fn w2_a_placeholder_needs_the_authors_pinned_post() {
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
        assert!(!lands(&s, "me", &c), "{why}: lands as a placeholder");
    }
    assert!(lands(&s, "me", &Claim { size: MAX_NODE_FILE_BYTES, ..claim("friend") }), "a node's largest file");
    s.set_dm_message_hidden("m1", 9_000).unwrap();
    assert!(!lands(&s, "me", &claim("friend")), "a deleted post");
}

#[test]
fn w2_only_the_author_or_our_own_devices_hand_us_a_ref() {
    let _g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let s = store(&tmp);
    let held = header(serde_json::json!({ "blob": blob() })).held_ref.unwrap();
    assert!(land(&s, "me", &claim("mallory"), Some(&held)), "the card is marked whoever delivered it");
    assert!(s.held_blob_ref("f1").is_none(), "a device not speaking for the author hands no ref");
    assert!(land(&s, "me", &claim("me"), Some(&held)));
    assert_eq!(s.held_blob_ref("f1").map(|(_, from)| from).as_deref(), Some("me"), "our own device may");
    let tmp2 = crate::test_tmp::tempdir().unwrap();
    let s2 = store(&tmp2);
    assert!(land(&s2, "me", &claim("friend"), Some(&held)));
    let (json, from) = s2.held_blob_ref("f1").expect("the author's ref is held");
    assert_eq!((serde_json::from_str::<serde_json::Value>(&json).unwrap(), from.as_str()), (blob(), "friend"));
    assert!(s2.get_file_metadata("f1").unwrap().unwrap().node_only);
}

#[test]
fn w2_a_node_only_card_takes_no_bytes_even_its_own() {
    let bytes = b"the real bytes";
    let sha = crate::node::file_commit::sha256_hex(bytes);
    let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
        author: "friend", mid: "m1", size: bytes.len() as u64, sha256: &sha, name: "a.bin", ext: "bin", vthumb: None,
    });
    let mut row = crate::storage::StoredFile {
        file_id: fid, file_name: "a.bin".into(), file_ext: "bin".into(), mime_type: "x".into(),
        size_bytes: bytes.len() as u64, chunk_count: 0, chunks_received: 0, is_image: false, width: None, height: None,
        message_id: Some("m1".into()), context_type: "dm".into(), context_id: "friend".into(), sender_id: "friend".into(),
        is_mine: false, created_at: 1, completed_at: None, disk_path: None, hidden_at: None, expired_at: None,
        video_thumb: None, share_ref: None, thumb_b64: None, sha256: Some(sha.clone()), node_only: false,
    };
    assert_eq!(crate::node::file_commit::content_refused(&row, bytes.len() as u64, &sha), None);
    row.node_only = true;
    assert!(crate::node::file_commit::content_refused(&row, bytes.len() as u64, &sha).is_some());
}

#[test]
fn w2_the_push_fetch_leaves_only_a_possible_node_only_header_to_the_app() {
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

/// The Olm header arm gives a node-only card no inline write, no decline, no stream, no
/// Share and no pulled exemption from the size gate; its byte paths have no other signal.
#[test]
fn w2_the_olm_arm_gives_a_node_only_card_no_bytes() {
    let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs"))
        .expect("read swarm.rs")
        .replace("\r\n", "\n");
    let start = src.find("Ok(MessageEnvelope::FileHeader { inner }) => {").expect("the Olm header arm");
    let arm = &src[start..start + src[start..].find("// -- Vault shard receive handlers --").expect("its end")];
    for wired in [
        "let node_backed = super::node_placeholder::lands(&store, master_peer_str, &node_claim);",
        "let node_only_card = node_backed || store.file_node_only(&fid, file_transfer::DEFAULT_MAX_FILE_SIZE);",
        "if (!explicitly_requested || node_only_card)",
        "server_states, sid.as_deref(), size, share_ref.is_some(), node_backed,",
        "share_ref.as_ref().filter(|_| !node_only_card)",
        "super::node_placeholder::land(&store, master_peer_str, &node_claim, held_ref.as_deref());",
        "if node_only_card {\n                        pending_file_streams.remove(&fid);",
        "if !already_complete && !node_only_card && share_ref.is_none() && ctx_type == \"dm\" {",
        "if !already_complete && !inline_done && !auto_ok && !node_only_card",
        "if !already_complete && !inline_done && auto_ok && !node_only_card && share_ref.is_none()",
        "share_ref: share_ref.filter(|_| meta_written && !node_only_card),",
    ] {
        assert!(arm.contains(wired), "swarm.rs Olm FileHeader arm lost: {wired}");
    }
}
