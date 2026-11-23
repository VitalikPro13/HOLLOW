use super::*;
use crate::node::types::{DmSyncItem, FileHeaderPayload, PublicFileMeta, PublicSyncItem, SyncFileMetaItem, SyncMessageItem};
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

#[test]
fn s5_relay_lane_carriers_cannot_hold_a_blob() {
    let (r, _) = sealed_ref(b"public");
    let card: SyncFileMetaItem = serde_json::from_value(card_json(json_of(&r))).unwrap();
    assert!(card.blob.is_some());
    let public = PublicFileMeta::from(card);
    assert!(public.blob.is_none());
    assert!(!serde_json::to_string(&public).unwrap().contains("\"blob\""));
    // An injected key on a Relay frame parses to nothing.
    let injected: PublicFileMeta = serde_json::from_value(card_json(json_of(&r))).unwrap();
    assert!(injected.blob.is_none());
    let item: SyncMessageItem = serde_json::from_value(serde_json::json!({
        "s": AUTHOR, "t": "", "ts": 1, "file_meta": card_json(json_of(&r)),
    })).unwrap();
    assert!(item.file_meta.as_ref().unwrap().blob.is_some());
    let public = PublicSyncItem::from(item.clone());
    assert!(public.file_meta.as_ref().unwrap().blob.is_none());
    let wire = serde_json::to_string(&public).unwrap();
    assert!(!wire.contains(&r.id) && !wire.contains(r.key.as_str()));
    let injected: PublicSyncItem = serde_json::from_str(&serde_json::to_string(&item).unwrap()).unwrap();
    assert!(injected.file_meta.as_ref().unwrap().blob.is_none());
    // A guest sync response built from member items carries none.
    let resp = crate::node::types::HavenMessage::PublicChannelSyncResponse {
        server_id: "s".into(), channel_id: "c".into(), messages: vec![item.into()], has_more: false, sender_cards: Default::default(),
    };
    let wire = serde_json::to_string(&resp).unwrap();
    assert!(!wire.contains(&r.id) && !wire.contains(&r.salt), "{wire}");
}

fn src(rel: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(rel))
        .unwrap()
        .replace("\r\n", "\n")
}

#[test]
fn s5_public_types_offer_no_way_to_write_a_blob() {
    let types = src("node/types.rs");
    for t in ["PublicFileMeta", "PublicSyncItem"] {
        assert!(types.contains(&format!("pub(crate) struct {t}(Sync")), "{t}: its inner field stays private");
        assert!(!types.contains(&format!("DerefMut for {t}")), "{t}: no DerefMut");
        assert!(!types.contains(&format!("Default for {t}")), "{t}: no Default");
        assert!(!types.contains(&format!("From<{t}>")), "{t}: no way back to the inner");
    }
    assert!(!types.contains("fn into_inner"), "no into_inner");
    assert!(!types.contains("#[serde(transparent)]\npub(crate) struct Public"), "no transparent serde on the newtypes");
    let header = &types[types.find("PublicFileHeader {").unwrap()..];
    let header = &header[..header.find("},").unwrap()];
    assert!(!header.contains("blob"), "PublicFileHeader never carries a blob ref");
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
    BlobBind { fid, json, size: r.size, mid: MID, author, pin, local_master: ME, from_author }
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
                    match s.set_file_blob(&BlobBind { fid: &fid, json: &json, size: r.size, mid: MID, author: AUTHOR, pin: &pin, local_master: ME, from_author: true }) {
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
        dev: None, blob: Some(Box::new(r.clone())), fid: fid.into(), name: "big.bin".into(), ext: "bin".into(), mime: "x".into(),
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
    ingest_own(s, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![] }, t), t);
    let granted = crate::node::node_offer::grantees(s, &me);
    assert!(granted.contains(&p1.master()) && granted.contains(&p2.master()), "premise: both partners are granted");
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
    strip_blob(&s, "fid1", "test");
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
                 ALTER TABLE files DROP COLUMN node_only; DROP TABLE blob_placements;",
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
        crate::node::file_handler::header_size_refused(&none, sid, over, false, node_backed, 0)
    };
    assert_eq!(refused(true, None), None, "the card lands");
    assert!(refused(false, None).is_some(), "no ref: refused as before");
    assert!(refused(true, Some("srv")).is_some(), "a channel header never takes the exemption");
    assert!(
        crate::node::file_handler::header_size_refused(&none, None, over, false, true, usize::MAX / 8).is_some(),
        "inline bytes stay capped"
    );
    // Node-only is what a landing recorded, never the size alone.
    let s = store();
    card(&s, "big", over, MID, AUTHOR);
    assert!(!node_only(&s, "big"), "an over-limit card no ref landed stays pullable");
    assert!(s.mark_file_node_only("big", crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE).unwrap());
    assert!(node_only(&s, "big"));
    s.set_file_share_ref("big", &crate::node::ShareRef { root_hash: "ab".repeat(32), key: "cd".repeat(32) }).unwrap();
    assert!(!node_only(&s, "big"), "Share delivers a card that has one");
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
    assert!(may_supply(AUTHOR, AUTHOR, ME), "the author's own devices");
    assert!(may_supply(ME, AUTHOR, ME), "our own devices");
    assert!(!may_supply("12D3KooWThird", AUTHOR, ME), "a third friend, even one our roster counts");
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
