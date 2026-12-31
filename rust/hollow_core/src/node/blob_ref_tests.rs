use super::*;
use crate::node::types::{DmSyncItem, FileHeaderPayload, SyncFileMetaItem};
use crate::storage::messages::{BlobBind, RowV4};
use crate::storage::MessageStore;

const AUTHOR: &str = "12D3KooWAuthor";
const ME: &str = "12D3KooWMe";
const MID: &str = "0123456789abcdef0123456789abcdef";

fn node() -> super::super::node_offer::NodeAddr {
    super::super::node_offer::NodeAddr { key: "11".repeat(32), endpoint: "https://node.example".into() }
}

/// A real sealed ref over `data`, as the sender builds it.
fn sealed_ref(data: &[u8]) -> (BlobRef, super::super::blob_send::SealedSend) {
    let (_, sealed) = super::super::blob_send::seal_for_send(data, true);
    let sealed = sealed.expect("sealed");
    (super::super::blob_send::blob_ref_for(&sealed, &node()).expect("a shaped ref"), sealed)
}

fn json_of(r: &BlobRef) -> serde_json::Value {
    serde_json::to_value(r).unwrap()
}

fn header_json(blob: serde_json::Value) -> String {
    serde_json::json!({
        "fid": "f".repeat(64), "name": "a.bin", "ext": "bin", "mime": "application/octet-stream",
        "size": 5, "chunks": 0, "ts": 1, "blob": blob,
    })
    .to_string()
}

fn card_json(blob: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "fid": "f".repeat(64), "name": "a.bin", "ext": "bin", "mime": "x", "size": 5, "img": false,
        "ts": 1, "sender": AUTHOR, "blob": blob,
    })
}

#[test]
fn s5_blobref_pin_is_w1s_kat() {
    // W1's independent Python vector (crypto_handler::tests::w1_blob_pin_kat).
    let r = BlobRef {
        id: "b10b".repeat(16), key: Zeroizing::new("22".repeat(32)), nonce: "33".repeat(8),
        salt: hex::encode(std::array::from_fn::<u8, 16, _>(|i| i as u8)), size: 1_048_576,
        scope: SCOPE_PERSONAL.into(), nodes: vec![],
    };
    let pin = r.pin().expect("a pin");
    assert_eq!(pin, "5fbbb498795d48b052d4bb2d36cf9bdf979d52bd527e92b2f7a1707100d95740");
    // ...and it signs to W1's blob-only v4 payload vector.
    let f = "f1".repeat(32);
    let x = crate::node::crypto_handler::SignedExtras { mid: Some("m1"), file_id: Some(&f), blob_pin: Some(&pin), ..Default::default() };
    assert_eq!(crate::node::crypto_handler::signature_version(&x), 4);
    assert_eq!(
        crate::node::crypto_handler::message_signing_payload_v2("dm", "rcpt", "snd", 5, &x, "[file:f1]"),
        "hollow-msg4:dm:rcpt:snd:5:m1:32a8bfc437b42195cd0d193a6e40d76e5c94a3b4dca3d417ab3455ce7f24c18d:[file:f1]",
    );
}

#[test]
fn s5_a_ref_from_a_seal_round_trips_and_opens() {
    let data = b"the bytes of one sent file".to_vec();
    let (r, sealed) = sealed_ref(&data);
    let wire = header_json(json_of(&r));
    let h: FileHeaderPayload = serde_json::from_str(&wire).unwrap();
    let back = *h.blob.expect("kept");
    assert_eq!(back, r);
    let opener = crate::node::blob::BlobOpener::new(
        &crate::node::blob::BlobId::parse(&back.id).unwrap(),
        &crate::node::blob::BlobKey::parse(&back.key).unwrap(),
        &crate::node::blob::NoncePrefix::parse(&back.nonce).unwrap(),
        back.size,
        sealed.sealed.index.as_bytes().to_vec(),
    )
    .expect("the parsed key and nonce open the sealed index");
    assert_eq!(opener.reseal_matches(&data[..]).unwrap(), sealed.sealed.plain_sha256);
    assert_eq!(sealed.sealed.size, data.len() as u64);
}

#[test]
fn s5_the_file_id_hashes_the_bytes_that_were_sealed() {
    let data = vec![7u8; 3 * 1024 * 1024 + 5];
    let (sha, sealed) = super::super::blob_send::seal_for_send(&data, true);
    assert_eq!(sha, hex::encode(sealed.expect("sealed").sealed.plain_sha256));
    assert_eq!(sha, crate::node::file_commit::sha256_hex(&data));
    let (plain, none) = super::super::blob_send::seal_for_send(&data, false);
    assert!(none.is_none());
    assert_eq!(plain, sha);
}

fn malformed_cases(good: &serde_json::Value) -> Vec<(&'static str, serde_json::Value)> {
    let with = |k: &str, v: serde_json::Value| {
        let mut g = good.clone();
        g[k] = v;
        g
    };
    let without = |k: &str| {
        let mut g = good.clone();
        g.as_object_mut().unwrap().remove(k);
        g
    };
    vec![
        ("a number", serde_json::json!(5)),
        ("a string", serde_json::json!("blob")),
        ("an array", serde_json::json!([1, 2])),
        ("size as text", with("size", serde_json::json!("5"))),
        ("negative size", with("size", serde_json::json!(-1))),
        ("fractional size", with("size", serde_json::json!(1.5))),
        ("zero size", with("size", serde_json::json!(0))),
        ("size over the cap", with("size", serde_json::json!(crate::node::blob::MAX_SIZE + 1))),
        ("id 63", with("id", serde_json::json!("a".repeat(63)))),
        ("id 65", with("id", serde_json::json!("a".repeat(65)))),
        ("id uppercase", with("id", serde_json::json!("A".repeat(64)))),
        ("key short", with("key", serde_json::json!("a".repeat(62)))),
        ("nonce 14", with("nonce", serde_json::json!("a".repeat(14)))),
        ("salt 30", with("salt", serde_json::json!("a".repeat(30)))),
        ("no scope", without("scope")),
        ("server scope", with("scope", serde_json::json!("server"))),
        ("history scope", with("scope", serde_json::json!("history"))),
        ("17 nodes", with("nodes", serde_json::json!(vec!["a".repeat(32); 17]))),
        ("a bad node id", with("nodes", serde_json::json!(["xyz"]))),
        ("a node that is no string", with("nodes", serde_json::json!([1]))),
        ("no id", without("id")),
        ("key as object", with("key", serde_json::json!({"k": 1}))),
    ]
}

#[test]
fn s5_a_malformed_blobref_strips_and_its_carrier_parses() {
    let (r, _) = sealed_ref(b"x");
    let good = json_of(&r);
    for (what, bad) in malformed_cases(&good) {
        let h: FileHeaderPayload = serde_json::from_str(&header_json(bad.clone()))
            .unwrap_or_else(|e| panic!("{what}: the header must parse: {e}"));
        assert!(h.blob.is_none(), "{what}: stripped");
        assert_eq!(h.size, 5, "{what}: the rest stays");
        let v: serde_json::Value = serde_json::from_str(&header_json(bad.clone())).unwrap();
        let h2: FileHeaderPayload = serde_json::from_value(v).unwrap_or_else(|e| panic!("{what}: from_value: {e}"));
        assert!(h2.blob.is_none(), "{what}: stripped under from_value");
        let c: SyncFileMetaItem = serde_json::from_value(card_json(bad.clone())).unwrap_or_else(|e| panic!("{what}: card: {e}"));
        assert!(c.blob.is_none(), "{what}: card stripped");
        let item = serde_json::json!({"t": "", "ts": 1, "mine": false, "file_meta": card_json(bad)});
        let d: DmSyncItem = serde_json::from_value(item).unwrap_or_else(|e| panic!("{what}: item: {e}"));
        assert!(d.file_meta.unwrap().blob.is_none(), "{what}: item stripped");
    }
    // The good one, both ways, is kept.
    let h: FileHeaderPayload = serde_json::from_str(&header_json(good.clone())).unwrap();
    assert_eq!(h.blob.as_deref(), Some(&r));
    let c: SyncFileMetaItem = serde_json::from_value(card_json(good)).unwrap();
    assert_eq!(c.blob.as_deref(), Some(&r));
}

#[test]
fn s5_shape_checks_bind_both_ends() {
    let (r, _) = sealed_ref(b"y");
    assert!(r.refused().is_none());
    for (what, bad) in malformed_cases(&json_of(&r)).into_iter().skip(3) {
        // What a receiver strips, the sender's own check refuses too.
        let shaped = BlobRef {
            id: bad["id"].as_str().unwrap_or("").into(),
            key: Zeroizing::new(bad["key"].as_str().unwrap_or("").into()),
            nonce: bad["nonce"].as_str().unwrap_or("").into(),
            salt: bad["salt"].as_str().unwrap_or("").into(),
            size: bad["size"].as_u64().unwrap_or(0),
            scope: bad["scope"].as_str().unwrap_or("").into(),
            nodes: bad["nodes"].as_array().map(|a| a.iter().map(|n| n.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default(),
        };
        assert!(shaped.refused().is_some(), "{what}: the sender refuses it too");
    }
}

#[test]
fn s5_unknown_blobref_keys_are_ignored_not_stripped() {
    let (r, _) = sealed_ref(b"z");
    let mut v = json_of(&r);
    v["later_field"] = serde_json::json!({"deep": [1, 2, {"x": "y"}]});
    let h: FileHeaderPayload = serde_json::from_str(&header_json(v)).unwrap();
    assert_eq!(h.blob.as_deref(), Some(&r));
}

#[test]
fn s5_a_carrier_without_a_blob_serializes_as_before() {
    let h: FileHeaderPayload = serde_json::from_str(&header_json(serde_json::Value::Null)).unwrap();
    assert!(h.blob.is_none());
    let out = serde_json::to_string(&h).unwrap();
    assert!(!out.contains("\"blob\""), "no blob key on the wire: {out}");
    let c: SyncFileMetaItem = serde_json::from_value(card_json(serde_json::Value::Null)).unwrap();
    assert!(!serde_json::to_string(&c).unwrap().contains("\"blob\""));
}

#[test]
fn s5_an_out_of_range_number_fails_the_carrier() {
    // Rev 2 F9 residual: serde_json refuses the number before any field sees it, as it
    // would in any other field; only the frame's own builder can write one.
    let wire = header_json(serde_json::Value::Null).replace("\"blob\":null", "\"blob\":1e400");
    assert!(serde_json::from_str::<FileHeaderPayload>(&wire).is_err());
}

#[test]
fn s5_the_key_never_prints() {
    let (r, sealed) = sealed_ref(b"secret file");
    let printed = format!("{r:?}");
    for secret in [r.key.as_str(), r.salt.as_str(), r.id.as_str(), r.nonce.as_str()] {
        assert!(!printed.contains(secret), "Debug leaks: {printed}");
    }
    let job = super::super::blob_send::PlaceJob {
        fid: "f".into(), node: node(), id: sealed.sealed.id, index: sealed.sealed.index, key: sealed.sealed.key,
        prefix: sealed.sealed.prefix, size: 1, source: "/x".into(), local_master: ME.into(), device: "d".into(),
        db_path: "p".into(), db_passphrase: "secret-pass".into(),
    };
    let printed = format!("{job:?}");
    assert!(!printed.contains(r.key.as_str()) && !printed.contains(&r.id) && !printed.contains("secret-pass"), "{printed}");
}

/// Public channels are gone (0.14.4): an old client's guest page, whatever file card and blob
/// slot it carries, parses as the retired frame and is dropped by its lane before any reader.
#[test]
fn s5_a_retired_public_page_reads_no_blob() {
    let (r, _) = sealed_ref(b"public");
    let page = serde_json::json!({
        "type": "pub_ch_sync_resp", "server_id": "s", "channel_id": "c", "has_more": false,
        "messages": [{"s": AUTHOR, "t": "", "ts": 1, "file_meta": card_json(json_of(&r))}],
    });
    let msg: crate::node::types::HavenMessage = serde_json::from_value(page).unwrap();
    assert!(matches!(msg, crate::node::types::HavenMessage::RetiredPublic {}));
    assert_eq!(msg.lane(), crate::node::types::Lane::Retired);
}

fn src(rel: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}


#[test]
fn s5_only_bound_blob_reads_blob_json() {
    let messages = src("storage/messages.rs");
    let cols_line = messages.lines().find(|l| l.starts_with("const FILE_COLS")).unwrap();
    assert!(!cols_line.contains("blob"), "FILE_COLS never loads the key");
    let stored = &messages[messages.find("pub(crate) struct StoredFile {").unwrap()..];
    let stored = &stored[..stored.find("\n}").unwrap()];
    assert!(!stored.contains("blob"), "StoredFile carries no key");
    // In node/, only blob_ref.rs names the column.
    for entry in std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with("blob_ref") || name == "test_harness.rs" || !name.ends_with(".rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("blob_json"), "{name} reads blob_json; only blob_ref.rs may");
    }
}

// -- Storage binding --

fn store() -> MessageStore {
    MessageStore::open(":memory:", &"ab".repeat(32)).expect("store")
}

fn card(s: &MessageStore, fid: &str, size: u64, mid: &str, author: &str) {
    s.insert_file_metadata(fid, "a.bin", "bin", "x", size, 0, false, None, None, Some(mid), "dm", author, author, false, 1, None, None, None)
        .unwrap();
}

fn row(s: &MessageStore, mid: &str, author_peer: &str, mine: bool, pin: Option<&str>) {
    s.insert(author_peer, "[file:x]", mine, 2, Some("sig"), Some("pk"), Some(mid), None, None, Some(2_000), None, RowV4::new(pin, None))
        .unwrap();
}

fn bind<'a>(r: &'a BlobRef, json: &'a str, pin: &'a str, fid: &'a str, author: &'a str, from_author: bool) -> BlobBind<'a> {
    BlobBind { fid, json, size: r.size, mid: MID, author, pin, local_master: ME, from_author, lender: None }
}

#[test]
fn s5_a_blob_binds_only_to_the_committed_mid_by_the_ids_author() {
    let (r, _) = sealed_ref(b"abc");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    // A row by another author under the right mid binds nothing.
    row(&s, MID, "12D3KooWOther", false, Some(&pin));
    assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap());
    // The right author but another mid binds nothing either.
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    row(&s, "ffffffffffffffffffffffffffffffff", AUTHOR, false, Some(&pin));
    assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap());
    // The author's own row for the committed mid binds, and bound_blob reads it back.
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap());
    assert_eq!(bound_blob(&s, ME, "fid1"), Some(r.clone()));
    // Our own post: is_mine and the local master.
    let s = store();
    card(&s, "fid2", r.size, MID, ME);
    row(&s, MID, AUTHOR, true, Some(&pin));
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid2", ME, false)).unwrap());
    assert_eq!(bound_blob(&s, ME, "fid2"), Some(r));
}

#[test]
fn s5_a_blob_with_another_size_never_binds() {
    let (r, _) = sealed_ref(b"abcd");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size + 1, MID, AUTHOR);
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, true)).unwrap());
    assert_eq!(bound_blob(&s, ME, "fid1"), None);
}

#[test]
fn s5_a_blob_needs_a_v4_row_with_its_pin() {
    let (r, _) = sealed_ref(b"pin me");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let (other, _) = sealed_ref(b"pin me");
    for held_pin in [None, Some(other.pin().unwrap())] {
        let s = store();
        card(&s, "fid1", r.size, MID, AUTHOR);
        row(&s, MID, AUTHOR, false, held_pin.as_deref());
        assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, true)).unwrap(), "{held_pin:?}");
        assert_eq!(bound_blob(&s, ME, "fid1"), None);
    }
}

#[test]
fn s5_with_no_row_only_the_author_supplies() {
    let (r, _) = sealed_ref(b"early");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap(), "not the author: refused");
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, true)).unwrap(), "the author's device: kept");
    assert_eq!(bound_blob(&s, ME, "fid1"), None, "unusable until the row lands");
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert_eq!(bound_blob(&s, ME, "fid1"), Some(r));
}

#[test]
fn s5_bound_blob_recomputes_the_pin_at_every_read() {
    let (r, _) = sealed_ref(b"tamper");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap());
    let mut swapped = r.clone();
    swapped.salt = "00".repeat(16);
    s.conn_for_test()
        .execute("UPDATE files SET blob_json = ?1 WHERE file_id = 'fid1'", [serde_json::to_string(&swapped).unwrap()])
        .unwrap();
    assert_eq!(bound_blob(&s, ME, "fid1"), None, "a salt edited in place no longer binds");
}

#[test]
fn s5_set_file_blob_is_one_statement_across_two_handles() {
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("race.db").to_str().unwrap().to_string();
    let pass = "cd".repeat(32);
    let (good, _) = sealed_ref(b"race");
    let (bad, _) = sealed_ref(b"race");
    {
        let s = MessageStore::open(&path, &pass).unwrap();
        row(&s, MID, AUTHOR, false, Some(&good.pin().unwrap()));
    }
    for round in 0..50 {
        let fid = format!("fid{round}");
        MessageStore::open(&path, &pass).unwrap().insert_file_metadata(
            &fid, "a.bin", "bin", "x", good.size, 0, false, None, None, Some(MID), "dm", AUTHOR, AUTHOR, false, 1, None, None, None,
        ).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run = |r: BlobRef, fid: String| {
            let (path, pass, barrier) = (path.clone(), pass.clone(), barrier.clone());
            std::thread::spawn(move || {
                let s = MessageStore::open(&path, &pass).unwrap();
                let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
                barrier.wait();
                // A busy database is retried, as the node's lease would.
                for _ in 0..50 {
                    match s.set_file_blob(&BlobBind { fid: &fid, json: &json, size: r.size, mid: MID, author: AUTHOR, pin: &pin, local_master: ME, from_author: true, lender: None }) {
                        Ok(done) => return done,
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                    }
                }
                false
            })
        };
        let a = run(good.clone(), fid.clone());
        let b = run(bad.clone(), fid.clone());
        let (wa, wb) = (a.join().unwrap(), b.join().unwrap());
        assert!(!wb, "round {round}: a ref the row does not pin is never written");
        assert!(wa, "round {round}: the binding ref lands");
        let s = MessageStore::open(&path, &pass).unwrap();
        assert_eq!(bound_blob(&s, ME, &fid), Some(good.clone()), "round {round}");
    }
}

#[test]
fn s5_blob_json_dies_with_a_hidden_message() {
    let (r, _) = sealed_ref(b"hide");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    for hide_by_sync in [false, true] {
        let s = store();
        card(&s, "fid1", r.size, MID, ME);
        assert!(s.set_own_file_blob("fid1", &json, "aa", b"idx").unwrap());
        row(&s, MID, AUTHOR, true, Some(&pin));
        assert!(bound_blob(&s, ME, "fid1").is_some());
        if hide_by_sync {
            s.set_dm_message_hidden(MID, 9).unwrap();
        } else {
            s.hide_dm_message(MID, 9, Some("sig"), Some("pk"), crate::storage::messages::StampLimit::stored_now()).unwrap();
        }
        assert_eq!(bound_blob(&s, ME, "fid1"), None);
        assert!(s.blob_candidate("fid1").is_none(), "the column itself is cleared");
        assert!(s.blob_placement("fid1").is_none(), "a hidden post is never placed");
        assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", ME, true)).unwrap(), "a hidden row binds no ref again");
    }
}

#[test]
fn s5_blob_json_dies_with_an_expired_file() {
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("exp.db").to_str().unwrap().to_string();
    let pass = "ef".repeat(32);
    let (r, _) = sealed_ref(b"expire");
    let s = MessageStore::open(&path, &pass).unwrap();
    card(&s, "fid1", r.size, MID, ME);
    s.set_own_file_blob("fid1", &serde_json::to_string(&r).unwrap(), "aa", b"idx").unwrap();
    row(&s, MID, AUTHOR, true, Some(&r.pin().unwrap()));
    let vault = dir.path().join("vault");
    let cs = crate::vault::content_store::ContentStore::open(&path, &pass, &vault).unwrap();
    assert!(cs.mark_file_expired("fid1", 5).unwrap());
    let held: Option<String> = s.conn_for_test().query_row("SELECT blob_json FROM files WHERE file_id = 'fid1'", [], |r| r.get(0)).unwrap();
    assert_eq!(held, None, "the key itself is gone");
    assert!(s.blob_candidate("fid1").is_none());
    assert!(s.blob_placement("fid1").is_none());
}

#[test]
fn s5_blob_json_dies_with_a_pruned_row() {
    let (r, _) = sealed_ref(b"prune");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap());
    // A card waiting for its row (the no-row branch) in the same conversation is not touched.
    let (w, _) = sealed_ref(b"waiting");
    let (wjson, wpin) = (serde_json::to_string(&w).unwrap(), w.pin().unwrap());
    s.insert_file_metadata("fid2", "a.bin", "bin", "x", w.size, 0, false, None, None, Some("feedfeedfeedfeedfeedfeedfeedfeed"), "dm", AUTHOR, AUTHOR, false, 1, None, None, None)
        .unwrap();
    let wait = BlobBind { mid: "feedfeedfeedfeedfeedfeedfeedfeed", ..bind(&w, &wjson, &wpin, "fid2", AUTHOR, true) };
    assert!(s.set_file_blob(&wait).unwrap());
    s.prune_dm_messages_before(AUTHOR, 10).unwrap();
    assert_eq!(bound_blob(&s, ME, "fid1"), None);
    assert!(s.blob_candidate("fid1").is_none());
    assert!(
        !s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, true)).unwrap(),
        "a replayed author header writes no key back for a pruned post"
    );
    assert!(s.blob_candidate("fid2").is_some(), "a ref waiting for its row outlives another row's prune");
}

#[test]
fn s5_a_hide_lands_even_when_its_blob_cleanup_fails() {
    let (r, _) = sealed_ref(b"hide anyway");
    let s = store();
    card(&s, "fid1", r.size, MID, ME);
    row(&s, MID, AUTHOR, true, Some(&r.pin().unwrap()));
    s.conn_for_test().execute_batch("DROP TABLE blob_placements;").unwrap();
    assert_eq!(s.hide_dm_message(MID, 9, Some("sig"), Some("pk"), crate::storage::messages::StampLimit::stored_now()), Ok(true), "the hide is reported as landed");
    assert_eq!(s.set_dm_message_hidden(MID, 10), Ok(()));
}

/// Store, rosters and friends for the identity-aware rules (node_offer's test world).
fn identity_world(others: &[&crate::node::node_offer::tests::Ident]) -> crate::node::node_offer::tests::World {
    crate::node::node_offer::tests::world(crate::node::node_offer::tests::Ident::new(30, 2), others)
}

fn committed_card(s: &MessageStore, author: &str, mid: &str, size: u64, convo: &str) -> String {
    let sha = "ab".repeat(32);
    let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
        author, mid, size, sha256: &sha, name: "big.bin", ext: "bin", vthumb: None,
    });
    s.insert_file_metadata(&fid, "big.bin", "bin", "x", size, 0, false, None, None, Some(mid), "dm", convo, author, false, 1, None, None, Some(&sha))
        .unwrap();
    fid
}

fn sized_ref(size: u64) -> BlobRef {
    let (mut r, _) = sealed_ref(b"sized");
    r.size = size;
    r
}

fn synced(fid: &str, author: &str, size: u64, r: &BlobRef) -> SyncFileMetaItem {
    SyncFileMetaItem {
        dev: None, vm: None, blob: Some(Box::new(r.clone())), fid: fid.into(), name: "big.bin".into(), ext: "bin".into(), mime: "x".into(),
        size, img: false, w: None, h: None, mid: None, ts: 1, sender: author.into(), vthumb: None, thumb: None, sha256: None,
    }
}

#[test]
fn s5_node_only_is_recorded_only_where_a_ref_landed_the_card() {
    let _g = crate::node::node_offer::tests::guard();
    let author = crate::node::node_offer::tests::Ident::new(10, 1);
    let third = crate::node::node_offer::tests::Ident::new(50, 1);
    let w = identity_world(&[&author, &third]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let mids = ["aa".repeat(16), "bb".repeat(16), "cc".repeat(16), "dd".repeat(16), "ee".repeat(16), "ff".repeat(16)];
    let post = |mid: &str, size: u64, pinned: bool| {
        let fid = committed_card(s, &a, mid, size, &a);
        let r = sized_ref(size);
        let pin = if pinned { r.pin().unwrap() } else { sized_ref(size).pin().unwrap() };
        s.insert(&a, "[file:x]", false, 2, Some("sig"), Some("pk"), Some(mid), None, None, Some(2_000), None, RowV4::new(Some(&pin), None))
            .unwrap();
        (fid, r)
    };
    // Synced: a card lands whatever it carries, so only a ref that binds makes it node-only.
    let (fid, r) = post(&mids[0], over, true);
    ingest_synced(s, &me, &author.dev(0), &synced(&fid, &a, over, &r));
    assert!(bound_blob(s, &me, &fid).is_some() && node_only(s, &fid), "a synced over-limit ref that binds");
    let (fid, r) = post(&mids[1], over, false);
    ingest_synced(s, &me, &author.dev(0), &synced(&fid, &a, over, &r));
    assert!(bound_blob(s, &me, &fid).is_none() && !node_only(s, &fid), "a synced ref that binds nothing marks nothing");
    // Header: the card landed through the size gate's exemption, so it is node-only even when
    // the ref does not bind, if its sender may supply one at all.
    let (fid, r) = post(&mids[2], over, false);
    ingest_header(s, &me, &author.dev(0), &fid, None, over, &Some(Box::new(r)), true);
    assert!(bound_blob(s, &me, &fid).is_none() && node_only(s, &fid), "the author's header landed it");
    let (fid, r) = post(&mids[3], over, true);
    ingest_header(s, &me, &third.dev(0), &fid, None, over, &Some(Box::new(r)), true);
    assert!(!node_only(s, &fid), "a third identity's header marks nothing");
    let (fid, r) = post(&mids[4], over, true);
    ingest_header(s, &me, &author.dev(0), &fid, None, over, &Some(Box::new(r)), false);
    assert!(!node_only(s, &fid), "a header whose card did not land marks nothing");
    let (fid, r) = post(&mids[5], 10, true);
    ingest_header(s, &me, &author.dev(0), &fid, None, 10, &Some(Box::new(r)), true);
    assert!(bound_blob(s, &me, &fid).is_some() && !node_only(s, &fid), "a card within the limit is never node-only");
}

#[test]
fn s5_serve_for_hands_a_ref_only_to_the_rows_own_partner() {
    use crate::node::node_offer::{ingest_own, sign_own, OwnBody};
    let _g = crate::node::node_offer::tests::guard();
    let p1 = crate::node::node_offer::tests::Ident::new(10, 1);
    let p2 = crate::node::node_offer::tests::Ident::new(50, 1);
    let w = identity_world(&[&p1, &p2]);
    let (s, me) = (&w.store, w.me.master());
    let t = crate::node::node_offer::tests::now();
    ingest_own(s, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None }, t), t);
    let granted = crate::node::node_offer::grantees(s, &me);
    assert!(granted.contains(&p1.master()) && granted.contains(&p2.master()), "premise: both partners are granted");
    // R-SN-27: the partner gets the ref only where the live send would (our node offered).
    live_offer(s, &w, &p1.master());
    // Our post to p1, its card filed under p1 (as sent) or under our own id (a sibling echo's).
    for (mid, filed_under) in [("ab".repeat(16), p1.master()), ("cd".repeat(16), me.clone())] {
        let (r, _) = sealed_ref(mid.as_bytes());
        let fid = format!("{mid}{mid}");
        s.insert_file_metadata(&fid, "a.bin", "bin", "x", r.size, 0, false, None, None, Some(&mid), "dm", &filed_under, &me, true, 1, None, None, None)
            .unwrap();
        assert!(s.set_own_file_blob(&fid, &serde_json::to_string(&r).unwrap(), "aa", b"idx").unwrap());
        s.insert(&p1.master(), "[file:x]", true, 2, Some("sig"), Some("pk"), Some(&mid), None, Some(&fid), Some(2_000), None, RowV4::new(Some(&r.pin().unwrap()), None))
            .unwrap();
        let msg = s.get_dm_messages_since(&p1.master(), 0, 100).unwrap().into_iter().find(|m| m.message_id.as_deref() == Some(&mid)).unwrap();
        let file = s.get_file_metadata(&fid).unwrap().unwrap();
        let what = format!("card filed under {}", if filed_under == me { "us" } else { "p1" });
        assert_eq!(serve_for(s, &me, &file, &msg, &p1.dev(0)).as_deref(), Some(&r), "{what}: to the row's partner");
        assert!(serve_for(s, &me, &file, &msg, &p2.dev(0)).is_none(), "{what}: never to another granted partner");
        assert_eq!(serve_for(s, &me, &file, &msg, &w.me.dev(1)).as_deref(), Some(&r), "{what}: to our own counted device");
    }
}

#[test]
fn s5_a_dead_blob_never_binds_again() {
    let (r, _) = sealed_ref(b"dead");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, false)).unwrap());
    assert_eq!(strip_blob(&s, "fid1", &crate::node::blob_fill::part_tag(&r), "test"), Stripped::Dead);
    assert_eq!(bound_blob(&s, ME, "fid1"), None);
    assert!(!s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, true)).unwrap(), "a dead file takes no ref again");
}

#[test]
fn s5_a_crash_between_the_blob_and_the_row_binds_nothing() {
    let (r, _) = sealed_ref(b"crash");
    let s = store();
    card(&s, "fid1", r.size, MID, ME);
    assert!(s.set_own_file_blob("fid1", &serde_json::to_string(&r).unwrap(), "aa", b"idx").unwrap());
    // The process died before the DM row: the ref and its job are there together, and bind nothing.
    assert!(s.blob_placement("fid1").is_some());
    assert_eq!(bound_blob(&s, ME, "fid1"), None);
    row(&s, MID, AUTHOR, true, Some(&r.pin().unwrap()));
    assert!(bound_blob(&s, ME, "fid1").is_some(), "a row that pins it binds it");
}

#[test]
fn s5_storage_migrates_an_old_db() {
    let dir = crate::test_tmp::tempdir().unwrap();
    let old = dir.path().join("old.db");
    let pass = "01".repeat(32);
    {
        let s = MessageStore::open(old.to_str().unwrap(), &pass).unwrap();
        card(&s, "fid1", 5, MID, AUTHOR);
        s.conn_for_test()
            .execute_batch(
                "ALTER TABLE files DROP COLUMN blob_json; ALTER TABLE files DROP COLUMN blob_dead;
                 ALTER TABLE files DROP COLUMN node_only; ALTER TABLE files DROP COLUMN blob_lent; DROP TABLE blob_placements;",
            )
            .unwrap();
    }
    let copy = dir.path().join("copy.db");
    std::fs::copy(&old, &copy).unwrap();
    let s = MessageStore::open(copy.to_str().unwrap(), &pass).unwrap();
    assert!(s.get_file_metadata("fid1").unwrap().is_some(), "old rows read");
    assert!(s.blob_candidate("fid1").is_none());
    assert!(s.blob_placement("fid1").is_none());
    assert!(s.set_own_file_blob("fid1", "{}", "aa", b"i").unwrap(), "the new columns and table exist");
    assert!(!node_only(&s, "fid1"), "an old row is no node-only card");
    assert!(!s.file_blob_lent("fid1"), "and its ref is nobody's loan");
}

#[test]
fn s5_a_node_backed_card_over_the_limit_lands_without_bytes() {
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let (mut r, _) = sealed_ref(b"big");
    r.size = over;
    let some = Some(Box::new(r));
    assert!(node_backed(&some, None, over));
    assert!(!node_backed(&some, None, over + 1), "a ref of another size backs nothing");
    assert!(!node_backed(&some, Some("srv"), over), "never on a channel carrier");
    assert!(!node_backed(&None, None, over));
    let none = std::collections::HashMap::new();
    let refused = |node_backed: bool, sid: Option<&str>| {
        crate::node::file_handler::header_size_refused(&none, sid, over, node_backed, 0, false)
    };
    assert_eq!(refused(true, None), None, "the card lands");
    assert!(refused(false, None).is_some(), "no ref: refused as before");
    assert!(refused(true, Some("srv")).is_some(), "a channel header never takes the exemption");
    assert!(
        crate::node::file_handler::header_size_refused(&none, None, over, true, usize::MAX / 8, false).is_some(),
        "inline bytes stay capped"
    );
    // Node-only is what a landing recorded, never the size alone.
    let s = store();
    card(&s, "big", over, MID, AUTHOR);
    assert!(!node_only(&s, "big"), "an over-limit card no ref landed stays pullable");
    assert!(s.mark_file_node_only("big", crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE).unwrap());
    assert!(node_only(&s, "big"));
    card(&s, "small", 10, MID, AUTHOR);
    assert!(!s.mark_file_node_only("small", crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE).unwrap());
    s.conn_for_test().execute("UPDATE files SET node_only = 1 WHERE file_id = 'small'", []).unwrap();
    assert!(!node_only(&s, "small"), "a card within the send limit is never node-only");
}

#[test]
fn s5_a_held_ref_is_never_replaced() {
    let (r, _) = sealed_ref(b"held");
    let (json, pin) = (serde_json::to_string(&r).unwrap(), r.pin().unwrap());
    let s = store();
    card(&s, "fid1", r.size, MID, AUTHOR);
    row(&s, MID, AUTHOR, false, Some(&pin));
    assert!(s.set_file_blob(&bind(&r, &json, &pin, "fid1", AUTHOR, true)).unwrap());
    // Same id, salt and size (so the same pin) under another key: never over the held one.
    let mut other = r.clone();
    other.key = Zeroizing::new("99".repeat(32));
    let other_json = serde_json::to_string(&other).unwrap();
    assert!(!s.set_file_blob(&bind(&other, &other_json, &pin, "fid1", AUTHOR, true)).unwrap());
    assert_eq!(bound_blob(&s, ME, "fid1"), Some(r));
}

#[test]
fn s5_only_the_author_or_we_supply_a_ref() {
    for c in [Carrier::Header, Carrier::Synced, Carrier::Held] {
        assert_eq!(may_supply(AUTHOR, AUTHOR, ME, c), Some(Supplier::Author), "the author's own devices");
        assert_eq!(may_supply(ME, AUTHOR, ME, c), Some(Supplier::Ours), "our own devices");
        assert_eq!(may_supply(ME, ME, ME, c), Some(Supplier::Author), "our own devices, for our own post");
        assert_eq!(may_supply("12D3KooWThird", AUTHOR, ME, c), None, "a third friend, even one our roster counts");
    }
    // R-SN-27: a post of ours, handed back by catch-up alone.
    assert_eq!(may_supply(AUTHOR, ME, ME, Carrier::Synced), Some(Supplier::Partner));
    assert_eq!(may_supply(AUTHOR, ME, ME, Carrier::Header), None, "never by a header of theirs");
    assert_eq!(may_supply(AUTHOR, ME, ME, Carrier::Held), None, "nor one 0.15 held");
}

#[test]
fn s5rev_a_malformed_slot_strips_inside_the_tagged_envelope_too() {
    use crate::node::types::MessageEnvelope;
    let (r, _) = sealed_ref(b"x");
    let good = json_of(&r);
    let mut cases = malformed_cases(&good);
    cases.push(("good", good.clone()));
    for (what, slot) in cases {
        let mut v: serde_json::Value = serde_json::from_str(&header_json(slot.clone())).unwrap();
        v["t"] = serde_json::json!("file_hdr");
        for env in [
            serde_json::from_str::<MessageEnvelope>(&v.to_string()).unwrap_or_else(|e| panic!("{what}: from_str: {e}")),
            serde_json::from_value::<MessageEnvelope>(v.clone()).unwrap_or_else(|e| panic!("{what}: from_value: {e}")),
        ] {
            let MessageEnvelope::FileHeader { inner } = env else { panic!("{what}: not a header") };
            assert_eq!(inner.size, 5, "{what}");
            assert_eq!(inner.blob.is_some(), what == "good", "{what}: header slot");
        }
        let batch = serde_json::json!({"t": "dm_sync", "messages": [{"t": "", "ts": 1, "mine": false, "file_meta": card_json(slot)}]});
        let MessageEnvelope::DmSyncBatch { messages, .. } = serde_json::from_str::<MessageEnvelope>(&batch.to_string())
            .unwrap_or_else(|e| panic!("{what}: batch: {e}")) else { panic!("{what}: not a batch") };
        assert_eq!(messages[0].file_meta.as_ref().unwrap().blob.is_some(), what == "good", "{what}: batch card slot");
    }
}

// -- e16-m015: the refs 0.15 (W2) kept opaque --

/// 0.15's W2 columns and triggers, as integ/0.15 (a86d1038) created them.
pub(crate) const W2_DDL: &str = "ALTER TABLE files ADD COLUMN node_pinned INTEGER;
    ALTER TABLE files ADD COLUMN held_blob_ref TEXT;
    ALTER TABLE files ADD COLUMN held_blob_from TEXT;
    CREATE TRIGGER IF NOT EXISTS held_ref_dies_on_hide AFTER UPDATE OF hidden_at ON messages
      WHEN new.hidden_at IS NOT NULL BEGIN
        UPDATE files SET held_blob_ref = NULL, held_blob_from = NULL
         WHERE message_id = new.message_id AND context_type = 'dm' AND held_blob_ref IS NOT NULL;
      END;
    CREATE TRIGGER IF NOT EXISTS held_ref_dies_with_row AFTER DELETE ON messages BEGIN
        UPDATE files SET held_blob_ref = NULL, held_blob_from = NULL
         WHERE message_id = old.message_id AND context_type = 'dm' AND held_blob_ref IS NOT NULL;
      END;
    CREATE TRIGGER IF NOT EXISTS held_ref_dies_on_expiry AFTER UPDATE OF expired_at ON files
      WHEN new.expired_at IS NOT NULL AND new.held_blob_ref IS NOT NULL BEGIN
        UPDATE files SET held_blob_ref = NULL, held_blob_from = NULL WHERE file_id = new.file_id;
      END;";

/// What 0.15's `pin_node_card` left on a card: the mark and the ref as it came.
fn hold(s: &MessageStore, fid: &str, json: &str, from: &str) {
    s.conn_for_test()
        .execute(
            "UPDATE files SET node_pinned = 1, held_blob_ref = ?2, held_blob_from = ?3 WHERE file_id = ?1",
            rusqlite::params![fid, json, from],
        )
        .unwrap();
}

/// The author's over-limit DM post `mid`, its card, and its v4 row pinning `r` (or another ref).
fn w2m_post(s: &MessageStore, author: &str, mid: &str, r: &BlobRef, pinned: bool) -> String {
    let fid = committed_card(s, author, mid, r.size, author);
    let pin = if pinned { r.pin().unwrap() } else { sized_ref(r.size).pin().unwrap() };
    s.insert(author, "[file:x]", false, 2, Some("sig"), Some("pk"), Some(mid), None, None, Some(2_000), None, RowV4::new(Some(&pin), None))
        .unwrap();
    fid
}

#[test]
fn w2m_a_held_ref_binds_through_the_live_rules() {
    let _g = crate::node::node_offer::tests::guard();
    let author = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&author]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    s.conn_for_test().execute_batch(W2_DDL).unwrap();
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let r = sized_ref(over);
    let fid = w2m_post(s, &a, &"a1".repeat(16), &r, true);
    hold(s, &fid, &serde_json::to_string(&r).unwrap(), &author.dev(0));
    assert!(!node_only(s, &fid), "premise: 0.15's mark is not 0.16's");
    assert_eq!(ingest_held_refs(s, &me), HeldOutcome { bound: 1, dropped: 0 });
    assert_eq!(bound_blob(s, &me, &fid), Some(r), "the held ref is a typed, bound ref now");
    assert!(node_only(s, &fid), "a bound synced ref marks its card node-only");
    assert!(s.held_blob_refs().is_empty(), "the held copy is erased once judged");
}

#[test]
fn w2m_a_held_ref_that_fails_any_rule_is_dropped() {
    let _g = crate::node::node_offer::tests::guard();
    let author = crate::node::node_offer::tests::Ident::new(10, 1);
    let third = crate::node::node_offer::tests::Ident::new(50, 1);
    let w = identity_world(&[&author, &third]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    s.conn_for_test().execute_batch(W2_DDL).unwrap();
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let mut fids = Vec::new();
    let mut case = |n: u8, what: &'static str, pinned: bool, json: &dyn Fn(&BlobRef) -> String, from: String| {
        let r = sized_ref(over);
        let fid = w2m_post(s, &a, &format!("{n:02x}").repeat(16), &r, pinned);
        hold(s, &fid, &json(&r), &from);
        fids.push((fid, what));
    };
    let good = |r: &BlobRef| serde_json::to_string(r).unwrap();
    case(1, "a ref the author's row does not pin", false, &good, author.dev(0));
    case(2, "a third identity's device", true, &good, third.dev(0));
    case(3, "no supplier", true, &good, String::new());
    case(4, "the bare author master", true, &good, a.clone());
    case(5, "a size that is not the card's", true, &|r: &BlobRef| { let mut o = r.clone(); o.size -= 1; serde_json::to_string(&o).unwrap() }, author.dev(0));
    case(6, "a scope this build does not keep", true, &|r: &BlobRef| { let mut o = r.clone(); o.scope = "server".into(); serde_json::to_string(&o).unwrap() }, author.dev(0));
    case(7, "not an object", true, &|_| "\"text\"".into(), author.dev(0));
    case(8, "trailing bytes", true, &|r: &BlobRef| format!("{} {{}}", serde_json::to_string(r).unwrap()), author.dev(0));
    case(9, "a field of the wrong type", true, &|r: &BlobRef| serde_json::to_string(r).unwrap().replace("\"personal\"", "7"), author.dev(0));
    // A channel card: phase 1 keeps refs on DM carriers only.
    let r = sized_ref(over);
    let chan = w2m_post(s, &a, &"0a".repeat(16), &r, true);
    s.conn_for_test().execute("UPDATE files SET context_type = 'channel', context_id = 'srv:ch' WHERE file_id = ?1", [&chan]).unwrap();
    hold(s, &chan, &serde_json::to_string(&r).unwrap(), &author.dev(0));
    fids.push((chan, "a channel card"));
    let n = fids.len();
    assert_eq!(ingest_held_refs(s, &me), HeldOutcome { bound: 0, dropped: n });
    for (fid, what) in &fids {
        assert!(bound_blob(s, &me, fid).is_none(), "{what}: bound");
        assert!(!node_only(s, fid), "{what}: marked node-only");
    }
    assert!(s.held_blob_refs().is_empty(), "a dropped ref is erased, never kept for a later try");
}

#[test]
fn w2m_the_migration_runs_once_and_keeps_the_database() {
    let _g = crate::node::node_offer::tests::guard();
    let author = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&author]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    // A database 0.15 never opened: nothing to judge, no error.
    assert_eq!(ingest_held_refs(s, &me), HeldOutcome::default());
    s.conn_for_test().execute_batch(W2_DDL).unwrap();
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let r = sized_ref(over);
    let fid = w2m_post(s, &a, &"b1".repeat(16), &r, true);
    hold(s, &fid, &serde_json::to_string(&r).unwrap(), &author.dev(0));
    let plain = committed_card(s, &a, &"b2".repeat(16), 10, &a);
    let before = s.get_file_metadata(&plain).unwrap().unwrap();
    assert_eq!(ingest_held_refs(s, &me).bound, 1);
    assert_eq!(ingest_held_refs(s, &me), HeldOutcome::default(), "a second run judges nothing");
    assert_eq!(bound_blob(s, &me, &fid), Some(r), "and leaves the bound ref bound");
    let after = s.get_file_metadata(&plain).unwrap().unwrap();
    assert_eq!((after.size_bytes, after.message_id, after.context_id), (before.size_bytes, before.message_id, before.context_id));
    let pinned: Option<i64> = s.conn_for_test().query_row("SELECT node_pinned FROM files WHERE file_id = ?1", [&fid], |r| r.get(0)).unwrap();
    assert_eq!(pinned, None, "0.15's mark goes with the held ref");
}

/// Review LOW-2: a start cut after the bind and before the node-only mark leaves the ref
/// bound and still held; the next start judges it again and must still mark its card.
#[test]
fn rv_a_ref_bound_before_a_crash_still_marks_its_card_node_only() {
    let _g = crate::node::node_offer::tests::guard();
    let author = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&author]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    s.conn_for_test().execute_batch(W2_DDL).unwrap();
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let r = sized_ref(over);
    let fid = w2m_post(s, &a, &"c1".repeat(16), &r, true);
    let json = serde_json::to_string(&r).unwrap();
    hold(s, &fid, &json, &author.dev(0));
    s.conn_for_test().execute("UPDATE files SET blob_json = ?1 WHERE file_id = ?2", [&json, &fid]).unwrap();
    assert_eq!(bound_blob(s, &me, &fid), Some(r.clone()), "premise: the ref is bound");
    assert!(!node_only(s, &fid), "premise: the crash came before the mark");
    assert_eq!(ingest_held_refs(s, &me), HeldOutcome { bound: 1, dropped: 0 });
    assert!(s.held_blob_refs().is_empty());
    assert!(node_only(s, &fid), "a ref bound before a crash never marks its card node-only");
}

/// Review LOW-2: the bind, the node-only mark and the held copy's erasure land together. A
/// mark that cannot land (a trigger aborts it) leaves the ref unbound and still held, for
/// the next start to judge.
#[test]
fn w2m_a_held_refs_bind_mark_and_erase_are_one_write() {
    let _g = crate::node::node_offer::tests::guard();
    let author = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&author]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    s.conn_for_test().execute_batch(W2_DDL).unwrap();
    let over = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let r = sized_ref(over);
    let fid = w2m_post(s, &a, &"c2".repeat(16), &r, true);
    hold(s, &fid, &serde_json::to_string(&r).unwrap(), &author.dev(0));
    s.conn_for_test()
        .execute_batch(
            "CREATE TEMP TRIGGER no_mark BEFORE UPDATE OF node_only ON files BEGIN SELECT RAISE(ABORT, 'crash'); END;",
        )
        .unwrap();
    let _ = ingest_held_refs(s, &me);
    assert_eq!(bound_blob(s, &me, &fid), None, "a bind landed without its mark");
    assert_eq!(s.held_blob_refs().len(), 1, "a write the store refused dropped the held ref");
    s.conn_for_test().execute_batch("DROP TRIGGER no_mark;").unwrap();
    assert_eq!(ingest_held_refs(s, &me), HeldOutcome { bound: 1, dropped: 0 });
    assert!(node_only(s, &fid) && bound_blob(s, &me, &fid).is_some() && s.held_blob_refs().is_empty());
}

/// The part pages of a DM catch-up answer (gap and change) carry a card's ref for the device
/// that asked, through `serve_for`: a page packed for no device carries none.
#[test]
fn s5_a_gap_page_carries_the_ref_for_the_device_that_asked() {
    use crate::node::dm_change_asks::DmChangeAsks;
    use crate::node::types::{GapDigest, MessageEnvelope, RowCursor};
    const HOUR: i64 = 3_600_000;
    let _g = crate::node::node_offer::tests::guard();
    let p1 = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&p1]);
    let (s, me) = (&w.store, w.me.master());
    let t = crate::node::node_offer::tests::now();
    let mid = "e5".repeat(16);
    let (r, _) = sealed_ref(mid.as_bytes());
    let fid = format!("{mid}{mid}");
    s.insert_file_metadata(&fid, "a.bin", "bin", "x", r.size, 0, false, None, None, Some(&mid), "dm", &p1.master(), &me, true, 1, None, None, None)
        .unwrap();
    assert!(s.set_own_file_blob(&fid, &serde_json::to_string(&r).unwrap(), "aa", b"idx").unwrap());
    s.insert(&p1.master(), "[file:x]", true, t - HOUR, Some("sig"), Some("pk"), Some(&mid), None, Some(&fid), Some((t - HOUR) * 1000), None, RowV4::new(Some(&r.pin().unwrap()), None))
        .unwrap();
    // A continuation naming only a gap cursor: the answer is the gap part alone.
    let ask = crate::node::dm_sync::SiblingAsk {
        per_convo_since: Vec::new(),
        gaps: std::collections::HashMap::from([(p1.master(), GapDigest { rows_from: None, from: t - 2 * HOUR, until: t, days: Vec::new() })]),
        changes: std::collections::HashMap::new(),
        changes_after: std::collections::HashMap::new(),
        gap_after: std::collections::HashMap::from([(p1.master(), RowCursor { ts: i64::MIN, mid: String::new() })]),
        ask: None,
        tails: false,
        limit: None,
        desc: std::collections::HashMap::new(),
        refs: Vec::new(),
    };
    let pages = crate::node::dm_sync::answer_sibling(s, &mut DmChangeAsks::default(), &w.me.dev(1), &me, &ask, std::time::Instant::now());
    let card = pages.iter().find_map(|p| match p {
        MessageEnvelope::DmSiblingSyncBatch { messages, gap_seen: Some(_), .. } => messages.iter().find_map(|m| m.file_meta.clone()),
        _ => None,
    });
    let card = card.expect("premise: the gap page serves the row");
    assert_eq!(card.fid, fid);
    assert_eq!(card.blob.as_deref(), Some(&r), "a gap page packed for no device");
}


/// The newest-first pages of 0.15.1 (a sibling's tail and fill, a friend's tail) carry a
/// card's ref for the device that asked: a new device takes its whole DM history through
/// them, and an over-limit card without its ref never lands.
#[test]
fn e16cu_a_newest_first_page_carries_the_ref_for_the_device_that_asked() {
    use crate::node::dm_change_asks::DmChangeAsks;
    use crate::node::dm_sync::{answer_friend, answer_sibling, FriendAsk, SiblingAsk};
    use crate::node::types::{DescCursor, MessageEnvelope};
    use std::collections::HashMap;
    const HOUR: i64 = 3_600_000;
    let _g = crate::node::node_offer::tests::guard();
    let p1 = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&p1]);
    let (s, me) = (&w.store, w.me.master());
    let t = crate::node::node_offer::tests::now();
    crate::node::resolver::update(&p1.dev(0), &p1.master());
    let mid = "e6".repeat(16);
    let (r, _) = sealed_ref(mid.as_bytes());
    let fid = format!("{mid}{mid}");
    s.insert_file_metadata(&fid, "a.bin", "bin", "x", r.size, 0, false, None, None, Some(&mid), "dm", &p1.master(), &me, true, 1, None, None, None)
        .unwrap();
    assert!(s.set_own_file_blob(&fid, &serde_json::to_string(&r).unwrap(), "aa", b"idx").unwrap());
    s.insert(&p1.master(), "[file:x]", true, t - HOUR, Some("sig"), Some("pk"), Some(&mid), None, Some(&fid), Some((t - HOUR) * 1000), None, RowV4::new(Some(&r.pin().unwrap()), None))
        .unwrap();
    let card_of = |pages: Vec<MessageEnvelope>| {
        pages
            .iter()
            .find_map(|p| match p {
                MessageEnvelope::DmSiblingSyncBatch { messages, newest_first: true, .. }
                | MessageEnvelope::DmSyncBatch { messages, newest_first: true, .. } => messages.iter().find_map(|m| m.file_meta.clone()),
                _ => None,
            })
            .expect("premise: the newest-first page serves the row")
    };
    let sibling = |tails: bool, desc: HashMap<String, DescCursor>| {
        let ask = SiblingAsk {
            per_convo_since: Vec::new(), gaps: HashMap::new(), changes: HashMap::new(), changes_after: HashMap::new(),
            gap_after: HashMap::new(), ask: Some(7), tails, limit: None, desc,
            refs: Vec::new(),
        };
        card_of(answer_sibling(s, &mut DmChangeAsks::default(), &w.me.dev(1), &me, &ask, std::time::Instant::now()))
    };
    assert_eq!(sibling(true, HashMap::new()).blob.as_deref(), Some(&r), "a sibling's tail page packed for no device");
    let below = HashMap::from([(p1.master(), DescCursor { since: -1, until: None })]);
    assert_eq!(sibling(false, below).blob.as_deref(), Some(&r), "a sibling's fill page packed for no device");

    let friend = || {
        let ask = FriendAsk {
            since: -1, both: true, gap: None, changes: None, changes_after: None, gap_after: None, ask: Some(8),
            newest_first: true, limit: None, until: None, refs: Vec::new(),
        };
        card_of(answer_friend(s, &mut DmChangeAsks::default(), &p1.dev(0), &me, &ask, std::time::Instant::now()).pages)
    };
    assert!(friend().blob.is_none(), "a friend with no offer of our node gets no ref by a newest-first page (R-SN-27)");
    crate::node::node_offer::ingest_own(
        s, &me, &w.me.dev(0),
        &crate::node::node_offer::sign_own(&w.me.d[0], &me, crate::node::node_offer::OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None }, t),
        t,
    );
    live_offer(s, &w, &p1.master());
    assert_eq!(friend().blob.as_deref(), Some(&r), "an offered friend's newest-first page packed for no device");
}


/// REVIEW (S7 code review): R-SN-27 says the ref reaches a friend's devices only when the
/// route delivers through our node, and that `ref_targets` and the route never disagree.
/// DM catch-up (`serve_for`) still hands the ref to any GRANTED partner: one with no live
/// offer, one who declined.
#[test]
fn s7_rev_sync_serves_the_partner_a_ref_only_when_the_route_does() {
    use crate::node::node_offer::{ingest_own, sign_own, OwnBody};
    let _g = crate::node::node_offer::tests::guard();
    let p1 = crate::node::node_offer::tests::Ident::new(10, 1);
    let w = identity_world(&[&p1]);
    let (s, me) = (&w.store, w.me.master());
    let t = crate::node::node_offer::tests::now();
    ingest_own(s, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None }, t), t);
    crate::node::resolver::update(&p1.dev(0), &p1.master());
    let mid = "ab".repeat(16);
    let (r, _) = sealed_ref(mid.as_bytes());
    let fid = format!("{mid}{mid}");
    s.insert_file_metadata(&fid, "a.bin", "bin", "x", r.size, 0, false, None, None, Some(&mid), "dm", &p1.master(), &me, true, 1, None, None, None)
        .unwrap();
    assert!(s.set_own_file_blob(&fid, &serde_json::to_string(&r).unwrap(), "aa", b"idx").unwrap());
    s.insert(&p1.master(), "[file:x]", true, 2, Some("sig"), Some("pk"), Some(&mid), None, Some(&fid), Some(2_000), None, RowV4::new(Some(&r.pin().unwrap()), None))
        .unwrap();
    let msg = s.get_dm_messages_since(&p1.master(), 0, 100).unwrap().into_iter().find(|m| m.message_id.as_deref() == Some(&mid)).unwrap();
    let file = s.get_file_metadata(&fid).unwrap().unwrap();
    let live = crate::node::blob_send::ref_targets(s, &me, &p1.master(), &vec![p1.dev(0)]).contains(&p1.dev(0));
    assert!(!live, "premise: a grant alone is no offer, so the live send gives no ref");
    assert_eq!(serve_for(s, &me, &file, &msg, &p1.dev(0)).is_some(), live, "catch-up hands the ref the live send withheld");
    // Offered: both hand it; a decline ends both.
    let offer = live_offer(s, &w, &p1.master());
    assert!(serve_for(s, &me, &file, &msg, &p1.dev(0)).is_some(), "an offered partner gets the ref by catch-up too");
    assert!(serve_for(s, &me, &file, &msg, &w.me.dev(1)).is_some(), "our own device still does");
    let no = crate::node::node_offer::tests::now() + 5;
    let decline = crate::node::node_offer::sign_choice(&p1.d[0], &p1.master(), &me, &offer, false, no);
    crate::node::node_offer::ingest_choice(s, &me, &p1.dev(0), &decline, no);
    assert!(serve_for(s, &me, &file, &msg, &p1.dev(0)).is_none(), "a partner who declined gets nothing by catch-up");
}

/// Our own public node, offered to `friend` (the live route's "Node").
fn live_offer(s: &MessageStore, w: &crate::node::node_offer::tests::World, friend: &str) -> crate::node::node_offer::NodeOfferStmt {
    use crate::node::node_offer::{self as no, tests as off, OwnBody};
    let (me, node) = (w.me.master(), off::addr(1));
    if no::own_node(s, &me).is_none() {
        let own = no::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false }, off::now());
        assert!(matches!(no::ingest_own(s, &me, &w.me.dev(0), &own, off::now()), no::Ingested::Stored { .. }));
    }
    let offer = no::sign_offer(&w.me.d[0], &me, friend, off::now(), Some(node));
    no::record_sent_offer(s, &offer);
    offer
}

// -- e16-refback: a post's ref handed back to its author (R-SN-27) --

/// `fid`'s card as on a device no ref ever reached.
pub(crate) fn empty_slot(s: &MessageStore, fid: &str) {
    s.conn_for_test().execute("UPDATE files SET blob_json = NULL WHERE file_id = ?1", [fid]).unwrap();
}

/// A large DM post of `author` between us and `partner`, its card and its row with the pin.
fn rb_dm(s: &MessageStore, me: &str, partner: &str, mid: &str, mine: bool) -> (String, BlobRef) {
    let size = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let author = if mine { me } else { partner };
    let fid = committed_card(s, author, mid, size, partner);
    let r = sized_ref(size);
    s.insert(partner, "[file:x]", mine, 2, Some("sig"), Some("pk"), Some(mid), None, Some(&fid), Some(2_000), None, RowV4::new(Some(&r.pin().unwrap()), None))
        .unwrap();
    (fid, r)
}

fn rb_served(s: &MessageStore, me: &str, partner: &str, mid: &str, to: &str) -> Option<BlobRef> {
    let msg = s.dm_row_of(mid).expect("the row");
    assert_eq!(msg.peer_id, partner);
    let file = s.get_file_metadata(msg.file_id.as_deref().unwrap()).unwrap().unwrap();
    serve_for(s, me, &file, &msg, to).map(|r| *r)
}

/// The friend's side: the ref of a post goes back to its author's own counted devices and to
/// nobody else: not a device that only waited seven days, a removed one, the bare master key,
/// another friend, or the author of another conversation, and never for a channel's card.
#[test]
fn e16rb_a_ref_goes_back_only_to_a_counted_device_of_the_posts_author() {
    use crate::identity::roster::{sign_consent, sign_pending};
    use crate::node::node_offer::tests::{kp, now, Ident};
    let _g = crate::node::node_offer::tests::guard();
    let (author, other) = (Ident::new(10, 3), Ident::new(50, 1));
    let w = identity_world(&[&author, &other]);
    let (s, me, a) = (&w.store, w.me.master(), author.master());
    // Device 1 is removed; `p` joined by the seven quiet days alone.
    let (mut r, p) = (author.roster(), kp(19));
    author.remove(&mut r, 0, 1);
    r.add_consent(sign_consent(&p, &a));
    r.add_pending(sign_pending(&author.m, &r.base(), &p.peer_id()));
    crate::node::roster_book::merge_for_test(s, &r, &me, &w.me.dev(0));
    s.set_roster_seen(&a, &r.base(), &p.peer_id(), now() - 8 * 24 * 60 * 60 * 1000).unwrap();
    crate::node::roster_book::merge_for_test(s, &r, &me, &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&p.peer_id()), a, "premise: our fold places the device that waited");

    let mid = "a1".repeat(16);
    let (fid, r) = rb_dm(s, &me, &a, &mid, false);
    ingest_synced(s, &me, &author.dev(0), &synced(&fid, &a, r.size, &r));
    assert!(bound_blob(s, &me, &fid).is_some(), "premise: we hold the author's ref");
    let to = |d: &str| rb_served(s, &me, &a, &mid, d);
    assert_eq!(to(&author.dev(0)).as_ref(), Some(&r), "the author's own device");
    assert_eq!(to(&author.dev(2)).as_ref(), Some(&r), "any its identity counts");
    assert_eq!(to(&author.dev(1)), None, "a removed device");
    assert_eq!(to(&p.peer_id()), None, "a device that only waited");
    assert_eq!(to(&a), None, "the bare master key");
    assert_eq!(to(&other.dev(0)), None, "another friend");
    assert_eq!(to(&w.me.dev(1)).as_ref(), Some(&r), "our own device still");

    // The other friend's own post is not this author's.
    let mid2 = "a2".repeat(16);
    let (fid2, r2) = rb_dm(s, &me, &other.master(), &mid2, false);
    ingest_synced(s, &me, &other.dev(0), &synced(&fid2, &other.master(), r2.size, &r2));
    assert_eq!(rb_served(s, &me, &other.master(), &mid2, &other.dev(0)).as_ref(), Some(&r2), "premise: it goes back to its own author");
    assert_eq!(rb_served(s, &me, &other.master(), &mid2, &author.dev(0)), None, "never to the author of another conversation");

    // A card a server holds is no DM post, whatever its row says.
    s.conn_for_test().execute("UPDATE files SET context_type = 'channel' WHERE file_id = ?1", [&fid]).unwrap();
    assert_eq!(to(&author.dev(0)), None, "never a channel's card");
}

/// The author's side: a friend's word binds only for a post of OURS, in the conversation with
/// exactly them, that we hold without a ref, through a device their roster counts, by
/// catch-up, and it is never the overwriting of a ref.
#[test]
fn e16rb_a_handed_back_ref_binds_only_to_our_own_post_to_that_friend() {
    use crate::node::node_offer::tests::Ident;
    let _g = crate::node::node_offer::tests::guard();
    let (b, c) = (Ident::new(10, 2), Ident::new(50, 1));
    let w = identity_world(&[&b, &c]);
    let (s, me, bm, cm) = (&w.store, w.me.master(), b.master(), c.master());
    let mut roster = b.roster();
    b.remove(&mut roster, 0, 1);
    crate::node::roster_book::merge_for_test(s, &roster, &me, &w.me.dev(0));
    let held = |fid: &str| bound_blob(s, &me, fid);
    let lend = |dev: &str, fid: &str, r: &BlobRef| ingest_synced(s, &me, dev, &synced(fid, &me, r.size, r));

    let (fid, r) = rb_dm(s, &me, &bm, &"b1".repeat(16), true);
    lend(&c.dev(0), &fid, &r);
    assert_eq!(held(&fid), None, "a friend our post never went to");
    lend(&b.dev(1), &fid, &r);
    assert_eq!(held(&fid), None, "a device the friend removed");
    lend(&bm, &fid, &r);
    assert_eq!(held(&fid), None, "the friend's bare master key");
    ingest_header(s, &me, &b.dev(0), &fid, None, r.size, &Some(Box::new(r.clone())), true);
    assert_eq!(held(&fid), None, "a header of theirs");
    assert!(!node_only(s, &fid));
    // A ref our own signed post does not pin.
    lend(&b.dev(0), &fid, &sized_ref(r.size));
    assert_eq!(held(&fid), None, "another blob than our post names");
    lend(&b.dev(0), &fid, &r);
    assert_eq!(held(&fid).as_ref(), Some(&r), "the friend our post went to");
    assert!(node_only(s, &fid) && s.file_blob_lent(&fid), "a node-only card on a lent ref");
    let mut other = r.clone();
    other.key = Zeroizing::new("99".repeat(32));
    lend(&b.dev(0), &fid, &other);
    assert_eq!(held(&fid).as_ref(), Some(&r), "never over a held one");

    // A post of another friend is theirs to restate, never B's.
    let (fid, r) = rb_dm(s, &me, &cm, &"b2".repeat(16), false);
    ingest_synced(s, &me, &b.dev(0), &synced(&fid, &cm, r.size, &r));
    assert_eq!(held(&fid), None, "a third person's post");
    // Our post whose row has not landed is no post we hold.
    let size = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
    let fid = committed_card(s, &me, &"b3".repeat(16), size, &bm);
    lend(&b.dev(0), &fid, &sized_ref(size));
    assert!(s.blob_candidate(&fid).is_none(), "no row, no friend's word");
}

/// A friend's word and ours: a lent ref no fetch has proven gives way to our own device's and is
/// served to nobody (a sibling would take it as ours), a failed one ends the friend's say and
/// not our devices', and one the bytes proved is as good as ours.
#[test]
fn e16rb_a_lent_ref_never_stands_in_the_way_of_our_own() {
    use crate::node::blob_fill::part_tag;
    use crate::node::node_offer::tests::Ident;
    let _g = crate::node::node_offer::tests::guard();
    let b = Ident::new(10, 1);
    let w = identity_world(&[&b]);
    let (s, me, bm) = (&w.store, w.me.master(), b.master());
    let held = |fid: &str| bound_blob(s, &me, fid);
    let take = |dev: &str, fid: &str, r: &BlobRef| ingest_synced(s, &me, dev, &synced(fid, &me, r.size, r));
    // Same id, salt and size, so our post pins it: only a fetch shows the key is wrong.
    let falsed = |r: &BlobRef| {
        let mut f = r.clone();
        f.key = Zeroizing::new("99".repeat(32));
        f
    };

    let mid = "c1".repeat(16);
    let (fid, good) = rb_dm(s, &me, &bm, &mid, true);
    let bad = falsed(&good);
    take(&b.dev(0), &fid, &bad);
    assert_eq!(held(&fid).as_ref(), Some(&bad), "premise: a false ref binds until it is tried");
    assert_eq!(rb_served(s, &me, &bm, &mid, &w.me.dev(1)), None, "never handed on as our word");
    take(&w.me.dev(1), &fid, &good);
    assert_eq!(held(&fid).as_ref(), Some(&good), "our own device's takes its place");
    assert!(!s.file_blob_lent(&fid));
    // The fill of the false one ends only now: it strips nothing.
    assert_eq!(strip_blob(s, &fid, &part_tag(&bad), "late"), Stripped::Replaced);
    assert_eq!(held(&fid).as_ref(), Some(&good));
    take(&b.dev(0), &fid, &bad);
    assert_eq!(held(&fid).as_ref(), Some(&good), "and never the other way round");
    assert_eq!(rb_served(s, &me, &bm, &mid, &w.me.dev(1)).as_ref(), Some(&good));

    let (fid, good) = rb_dm(s, &me, &bm, &"c2".repeat(16), true);
    let bad = falsed(&good);
    take(&b.dev(0), &fid, &bad);
    assert_eq!(strip_blob(s, &fid, &part_tag(&bad), "the key"), Stripped::Lent);
    assert!(held(&fid).is_none() && !s.file_blob_dead(&fid), "gone, and the file is not dead");
    take(&b.dev(0), &fid, &bad);
    take(&b.dev(0), &fid, &good);
    assert_eq!(held(&fid), None, "one failed fetch is all a friend's word costs");
    take(&w.me.dev(1), &fid, &good);
    assert_eq!(held(&fid).as_ref(), Some(&good), "our own device still helps");
    assert_eq!(strip_blob(s, &fid, &part_tag(&good), "ours"), Stripped::Dead, "our own word failing is for good, as ever");

    let mid = "c3".repeat(16);
    let (fid, good) = rb_dm(s, &me, &bm, &mid, true);
    take(&b.dev(0), &fid, &good);
    complete_proven(s, &fid, "/x", &part_tag(&falsed(&good))).unwrap();
    assert!(s.file_blob_lent(&fid), "bytes that came through another ref prove nothing of this one");
    complete_proven(s, &fid, "/x", &part_tag(&good)).unwrap();
    assert_eq!(rb_served(s, &me, &bm, &mid, &w.me.dev(1)).as_ref(), Some(&good), "proven by its bytes, it is ours to hand on");
}

/// The ask that repairs a post held without its ref: our own device is asked for any large one
/// (a friend's unproven word included), the friend only for ours to them, each device once and
/// then not at every connect; the answer carries only posts the asker may have the ref of.
#[test]
fn e16rb_an_ask_names_the_large_posts_without_a_ref_and_not_at_every_connect() {
    use crate::node::dm_change_asks::DmChangeAsks;
    use crate::node::dm_sync::{answer_friend, answer_sibling, dm_sibling_sync_request, dm_sync_request, FriendAsk, SiblingAsk};
    use crate::node::node_offer::tests::Ident;
    use crate::node::types::{HavenMessage, MessageEnvelope};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    let _g = crate::node::node_offer::tests::guard();
    let (b, c) = (Ident::new(10, 1), Ident::new(50, 1));
    let w = identity_world(&[&b, &c]);
    let (s, me, bm, cm) = (&w.store, w.me.master(), b.master(), c.master());
    let [ours, lent, theirs, to_c, small, hidden] = ["d1", "d2", "d3", "d4", "d5", "d6"].map(|m| m.repeat(16));
    let (_, r_ours) = rb_dm(s, &me, &bm, &ours, true);
    let (fid, r) = rb_dm(s, &me, &bm, &lent, true);
    ingest_synced(s, &me, &b.dev(0), &synced(&fid, &me, r.size, &r));
    assert!(s.file_blob_lent(&fid), "premise");
    rb_dm(s, &me, &bm, &theirs, false);
    rb_dm(s, &me, &cm, &to_c, true);
    let fid = committed_card(s, &me, &small, 5, &bm);
    s.insert(&bm, "[file:x]", true, 2, Some("sig"), Some("pk"), Some(&small), None, Some(&fid), Some(2_000), None, RowV4::new(Some(&sized_ref(5).pin().unwrap()), None))
        .unwrap();
    rb_dm(s, &me, &bm, &hidden, true);
    s.conn_for_test().execute("UPDATE messages SET hidden_at = 5 WHERE message_id = ?1", [&hidden]).unwrap();

    let t0 = Instant::now();
    let mut book = DmChangeAsks::default();
    let sib = |book: &mut DmChangeAsks, at: Instant| match dm_sibling_sync_request(s, book, &w.me.dev(1), at) {
        HavenMessage::DmSiblingSyncRequest { mut refs, .. } => {
            refs.sort();
            refs
        }
        _ => unreachable!(),
    };
    let friend = |book: &mut DmChangeAsks, dev: &str, at: Instant| match dm_sync_request(s, book, dev, &bm, true, at) {
        Some(HavenMessage::DmSyncRequest { refs, .. }) => refs,
        _ => unreachable!(),
    };
    assert_eq!(friend(&mut book, &b.dev(0), t0), vec![ours.clone()], "the friend: ours to them, without their word yet");
    let all = vec![ours.clone(), lent.clone(), theirs.clone(), to_c.clone()];
    assert_eq!(sib(&mut book, t0), all, "our own device: every large one");
    let min = Duration::from_secs(60);
    for at in [t0, t0 + 9 * min] {
        assert!(sib(&mut book, at).is_empty() && friend(&mut book, &b.dev(0), at).is_empty(), "asked again at the next connect");
    }
    assert_eq!(sib(&mut book, t0 + 11 * min), all, "once more: the first answer may have been lost");
    for h in [1, 5, 23] {
        assert!(sib(&mut book, t0 + 11 * min + h * 60 * min).is_empty(), "then not for a day");
    }

    crate::node::blocklist::block(&cm);
    assert_eq!(sib(&mut DmChangeAsks::default(), t0), all[..3], "nothing of a conversation we blocked, whose page would be dropped");
    crate::node::blocklist::clear_for_test();

    // The responder's side, over the same store: we hold B's posts and are B's friend.
    let ask = |refs: &[&String]| FriendAsk {
        since: i64::MAX, both: true, gap: None, changes: None, changes_after: None, gap_after: None, ask: Some(3), newest_first: false,
        limit: None, until: None, refs: refs.iter().map(|m| m.to_string()).collect(),
    };
    let served = |pages: Vec<MessageEnvelope>| -> Vec<(String, bool)> {
        pages
            .iter()
            .flat_map(|p| match p {
                MessageEnvelope::DmSyncBatch { messages, .. } | MessageEnvelope::DmSiblingSyncBatch { messages, .. } => messages.as_slice(),
                _ => &[],
            })
            .map(|m| (m.mid.clone().unwrap(), m.file_meta.as_ref().is_some_and(|f| f.blob.is_some())))
            .collect()
    };
    let give = |dev: &str, mine: &str, theirs: &[&String]| served(answer_friend(s, &mut DmChangeAsks::default(), dev, mine, &ask(theirs), t0).pages);
    assert!(give(&b.dev(0), &me, &[&theirs]).is_empty(), "a post we hold no ref of is not served again");
    let fid = s.dm_row_of(&theirs).unwrap().file_id.unwrap();
    let r_theirs = {
        // The very ref B's post pins: bind it as B's device would have.
        let pin = s.dm_row_of(&theirs).unwrap().blob_pin.unwrap();
        let r = sized_ref(r_ours.size);
        s.conn_for_test().execute("UPDATE messages SET blob_pin = ?1 WHERE message_id = ?2", [&r.pin().unwrap(), &theirs]).unwrap();
        assert_ne!(Some(pin), r.pin());
        r
    };
    ingest_synced(s, &me, &b.dev(0), &synced(&fid, &bm, r_theirs.size, &r_theirs));
    assert_eq!(give(&b.dev(0), &me, &[&theirs, &theirs, &to_c]), vec![(theirs.clone(), true)], "B's own post, once, and nothing of another conversation");
    assert!(give(&c.dev(0), &me, &[&theirs]).is_empty(), "never to another friend");
    crate::node::blocklist::block(&bm);
    assert!(give(&b.dev(0), &me, &[&theirs]).is_empty(), "nothing to someone we blocked");
    crate::node::blocklist::clear_for_test();
    let from_sib = |dev: &str| {
        let req = SiblingAsk {
            per_convo_since: s.get_dm_peer_ids().into_iter().map(|c| (c, i64::MAX)).collect(), gaps: HashMap::new(), changes: HashMap::new(),
            changes_after: HashMap::new(), gap_after: HashMap::new(), ask: Some(4), tails: false, limit: None, desc: HashMap::new(),
            refs: vec![theirs.clone(), lent.clone(), ours.clone()],
        };
        served(answer_sibling(s, &mut DmChangeAsks::default(), dev, &me, &req, t0))
    };
    assert_eq!(from_sib(&w.me.dev(1)), vec![(theirs.clone(), true)], "our device gets what we hold on a proven word");
    assert!(from_sib(&b.dev(0)).is_empty(), "a friend's device is no sibling");
    crate::node::blocklist::block(&bm);
    assert!(from_sib(&w.me.dev(1)).is_empty(), "nor anything of a conversation we blocked");
    crate::node::blocklist::clear_for_test();
}

/// Our own storage node, as this identity's settings name it from `at` on.
fn our_node(w: &crate::node::node_offer::tests::World, key: u8, at: i64) -> String {
    use crate::node::node_offer::{self, NodeAddr, OwnBody};
    let addr = NodeAddr { key: format!("{key:02x}").repeat(32), endpoint: "https://own.test/".into() };
    let me = w.me.master();
    let s = node_offer::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr.endpoint.clone(), key: addr.key.clone(), removed: false }, at);
    node_offer::ingest_own(&w.store, &me, &w.me.dev(0), &s, at);
    assert_eq!(node_offer::own_node(&w.store, &me), Some(addr.clone()), "premise: our node is set");
    addr.node_id().unwrap()
}

/// A lent ref that names no node of ours is never tried, so it never fails: the friend's one
/// that does name ours takes its place, and the friend is asked for it. Nothing else of a
/// friend's gives way, and with no node of ours set nothing does.
#[test]
fn p2_a_lent_ref_leading_to_no_node_of_ours_gives_way_to_one_that_does() {
    use crate::node::dm_change_asks::DmChangeAsks;
    use crate::node::node_offer::tests::{now, Ident};
    let _g = crate::node::node_offer::tests::guard();
    let b = Ident::new(10, 1);
    let w = identity_world(&[&b]);
    let (s, me, bm) = (&w.store, w.me.master(), b.master());
    let mid = "e2".repeat(16);
    let (fid, r) = rb_dm(s, &me, &bm, &mid, true);
    let ours = crate::node::node_offer::NodeAddr { key: "21".repeat(32), endpoint: "https://own.test/".into() }.node_id().unwrap();
    let naming = |ids: &[&str], key: &str| BlobRef { nodes: ids.iter().map(|i| i.to_string()).collect(), key: Zeroizing::new(key.repeat(32)), ..r.clone() };
    let (astray, astray2, good, good2) = (naming(&["00".repeat(16).as_str()], "11"), naming(&["01".repeat(16).as_str()], "12"), naming(&[&ours], "13"), naming(&[&ours], "14"));
    let lend = |r: &BlobRef| ingest_synced(s, &me, &b.dev(0), &synced(&fid, &me, r.size, r));
    let held = || bound_blob(s, &me, &fid);
    let asked = || match crate::node::dm_sync::dm_sync_request(s, &mut DmChangeAsks::default(), &b.dev(0), &bm, true, std::time::Instant::now()) {
        Some(crate::node::types::HavenMessage::DmSyncRequest { refs, .. }) => refs.contains(&mid),
        _ => unreachable!(),
    };

    assert!(asked(), "premise: a post without its ref is asked for");
    lend(&astray);
    assert_eq!(held().as_ref(), Some(&astray), "premise: it binds, untried");
    lend(&good);
    assert_eq!(held().as_ref(), Some(&astray), "with no node of ours set neither is known to be the right one");
    assert!(!asked(), "nor is the friend asked again");
    let t = now();
    assert_eq!(our_node(&w, 0x21, t), ours);
    assert!(asked(), "the friend may have a better one");
    lend(&astray2);
    assert_eq!(held().as_ref(), Some(&astray), "one as useless changes nothing");
    lend(&good);
    assert_eq!(held().as_ref(), Some(&good), "the friend's right one was kept out");
    assert!(s.file_blob_lent(&fid), "it is a friend's word all the same");
    assert!(!asked());
    lend(&good2);
    assert_eq!(held().as_ref(), Some(&good), "one a fetch can try stands until it fails");
    // Ours, whatever it names, is never replaced by a friend's.
    ingest_synced(s, &me, &w.me.dev(1), &synced(&fid, &me, r.size, &astray2));
    assert!(held().as_ref() == Some(&astray2) && !s.file_blob_lent(&fid), "premise: our own device's word");
    lend(&good);
    assert_eq!(held().as_ref(), Some(&astray2), "a friend's word replaced our own");
    // A failed one ends the friend's say, however the next one is addressed.
    let (fid, r) = rb_dm(s, &me, &bm, &"e3".repeat(16), true);
    let at = |id: &str| BlobRef { nodes: vec![id.into()], ..r.clone() };
    ingest_synced(s, &me, &b.dev(0), &synced(&fid, &me, r.size, &at(&ours)));
    assert_eq!(strip_blob(s, &fid, &crate::node::blob_fill::part_tag(&r), "the key"), Stripped::Lent);
    ingest_synced(s, &me, &b.dev(0), &synced(&fid, &me, r.size, &at(&ours)));
    assert_eq!(bound_blob(s, &me, &fid), None);
    match crate::node::dm_sync::dm_sync_request(s, &mut DmChangeAsks::default(), &b.dev(0), &bm, true, std::time::Instant::now()) {
        Some(crate::node::types::HavenMessage::DmSyncRequest { refs, .. }) => assert!(refs.is_empty(), "a friend whose word failed is asked again: {refs:?}"),
        _ => unreachable!(),
    }
}

/// The store gives way only to the lender that names exactly the lent ref it holds.
#[test]
fn p2_the_store_replaces_only_the_lent_ref_the_lender_names() {
    use crate::storage::messages::Lender;
    let s = store();
    card(&s, "fid1", 5, MID, ME);
    let r = sized_ref(5);
    let pin = r.pin().unwrap();
    row(&s, MID, "friend", true, Some(&pin));
    let refs = ["1a", "1b", "1c"].map(|k| ref_json(&BlobRef { key: Zeroizing::new(k.repeat(32)), ..r.clone() }).unwrap());
    let set = |json: &str, over: Option<&str>| {
        s.set_file_blob(&BlobBind { lender: Some(Lender { master: "friend", over }), ..bind(&r, json, &pin, "fid1", ME, false) }).unwrap()
    };
    let held = || s.blob_candidate("fid1").map(|c| c.json.to_string());
    assert!(set(&refs[0], None), "premise: a lent ref binds over nothing");
    assert!(!set(&refs[1], None), "unnamed, it gives way to no other lent one");
    assert!(!set(&refs[1], Some(&refs[2])), "nor to one that judged another ref");
    assert!(set(&refs[1], Some(&refs[0])));
    assert_eq!(held().as_deref(), Some(refs[1].as_str()));
    assert!(s.set_file_blob(&bind(&r, &refs[2], &pin, "fid1", ME, true)).unwrap(), "premise: our own device's takes its place");
    assert!(!set(&refs[0], Some(&refs[2])), "never ours");
    assert_eq!(held().as_deref(), Some(refs[2].as_str()));
}

/// The read behind every connect's ask stays on its index: 200,000 messages with 20,000 file
/// cards took a table read per card.
#[test]
fn p2_the_lacking_posts_read_uses_its_index() {
    let s = store();
    let plan: Vec<String> = s
        .conn_for_test()
        .prepare(&format!("EXPLAIN QUERY PLAN {}", crate::storage::messages::dm_posts_without_ref_sql()))
        .unwrap()
        .query_map(rusqlite::params![1, 1], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(plan.iter().any(|p| p.contains("USING INDEX idx_files_dm_unfetched (context_type=? AND size_bytes>?)")), "{plan:?}");
}
