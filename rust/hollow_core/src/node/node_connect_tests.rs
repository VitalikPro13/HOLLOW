//! Connecting our own node (S8, Q12): only the key the person compared is ever claimed or
//! adopted, against nodes that judge with the real `RosterAuthority`.

use super::*;
use crate::node::node_offer::tests::{guard, world, Ident};
use crate::node::storage_nodes::tests::FakeNodes;

fn now() -> i64 {
    crate::node::types::now_ms()
}

fn token(seed: u8) -> String {
    hex::encode([seed; 32])
}

fn id_of(n: &NodeAddr) -> String {
    n.node_id().unwrap()
}

/// The person's path: probe, compare the fingerprint, connect with the token.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s8_a_compared_node_is_claimed_and_becomes_ours() {
    let _g = guard();
    let w = world(Ident::new(60, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let node = nodes.add("https://own.s8.example.com/", 61, 0);
    let probed = probe(&nodes, "https://own.s8.example.com", now()).await.unwrap();
    assert_eq!(probed, Probed { addr: node.clone(), claimed: false });
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), &token(61), now()).await;
    assert_eq!(got, Ok(node.clone()));
    assert!(nodes.counts(&node.endpoint, &w.me.dev(0)), "the node holds our roster");
    assert_eq!(
        connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), "", now()).await,
        Err(ConnectRefused::NotChecked),
        "a probe is spent by its connect",
    );
}

/// The fingerprint shown was another key's: nothing is claimed.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_a_connect_naming_another_node_id_claims_nothing() {
    let _g = guard();
    let w = world(Ident::new(62, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let node = nodes.add("https://other.s8.example.com/", 63, 0);
    let elsewhere = nodes.add("https://elsewhere.s8.example.com/", 64, 0);
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&elsewhere), &token(63), now()).await;
    assert_eq!(got, Err(ConnectRefused::KeyMoved));
    assert!(!nodes.counts(&node.endpoint, &w.me.dev(0)), "nothing claimed");
}

/// Nothing was compared: no probe of this address, or one too old.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_a_connect_without_a_fresh_probe_is_refused() {
    let _g = guard();
    let w = world(Ident::new(65, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let node = nodes.add("https://unprobed.s8.example.com/", 66, 0);
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), &token(66), now()).await;
    assert_eq!(got, Err(ConnectRefused::NotChecked));
    probe(&nodes, &node.endpoint, now() - PROBE_FRESH_MS - 1).await.unwrap();
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), &token(66), now()).await;
    assert_eq!(got, Err(ConnectRefused::NotChecked), "a stale probe counts for nothing");
    assert!(!nodes.counts(&node.endpoint, &w.me.dev(0)));
}

/// The address answers with another key after the person compared: refused, whatever
/// the new key signs.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_a_key_swapped_after_the_compare_is_refused() {
    let _g = guard();
    let w = world(Ident::new(67, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let node = nodes.add("https://swap.s8.example.com/", 68, 0);
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    let swapped = nodes.add(&node.endpoint, 69, 0);
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), &token(69), now()).await;
    assert_eq!(got, Err(ConnectRefused::KeyMoved));
    assert!(!nodes.counts(&swapped.endpoint, &w.me.dev(0)), "the swapped node was not claimed");
}

/// An unclaimed node needs its token; a malformed one is refused before anything is sent.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_an_unclaimed_node_needs_its_setup_token() {
    let _g = guard();
    let w = world(Ident::new(70, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let node = nodes.add("https://token.s8.example.com/", 71, 0);
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    let id = id_of(&node);
    assert_eq!(connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id, " ", now()).await, Err(ConnectRefused::NeedsToken));
    assert_eq!(connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id, "abc", now()).await, Err(ConnectRefused::BadToken));
    assert!(matches!(
        connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id, &token(72), now()).await,
        Err(ConnectRefused::Failed(_))
    ));
    assert!(!nodes.counts(&node.endpoint, &w.me.dev(0)));
    let upper = token(71).to_ascii_uppercase();
    assert_eq!(connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id, &upper, now()).await, Ok(node.clone()));
}

/// A claimed node is adopted only when it already serves our roster (a new address for
/// our node); another identity's node is refused and never claimed over.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_a_claimed_node_is_adopted_only_when_it_is_ours() {
    let _g = guard();
    let theirs_id = Ident::new(73, 1);
    let w = world(Ident::new(76, 1), &[&theirs_id]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let theirs = nodes.add("https://theirs.s8.example.com/", 79, 0);
    crate::node::storage_nodes::claim(&nodes, &theirs_id.d[0], &theirs.endpoint, &token(79), &theirs_id.roster()).await.unwrap();
    let p = probe(&nodes, &theirs.endpoint, now()).await.unwrap();
    assert!(p.claimed);
    let got = connect(&nodes, &w.me.d[0], &roster, &theirs.endpoint, &id_of(&theirs), &token(79), now()).await;
    assert_eq!(got, Err(ConnectRefused::NotOurs));
    assert!(!nodes.counts(&theirs.endpoint, &w.me.dev(0)));

    let ours = nodes.add("https://ours.s8.example.com/", 80, 0);
    crate::node::storage_nodes::claim(&nodes, &w.me.d[0], &ours.endpoint, &token(80), &roster).await.unwrap();
    probe(&nodes, &ours.endpoint, now()).await.unwrap();
    let got = connect(&nodes, &w.me.d[0], &roster, &ours.endpoint, &id_of(&ours), "", now()).await;
    assert_eq!(got, Ok(ours), "our own node at a new address needs no token");
}

#[test]
fn s8_the_probe_book_is_bounded() {
    let _g = guard();
    for i in 0..(PROBE_CAP + 4) {
        note_probe(&format!("https://n{i}.s8cap.example.com/"), [i as u8; 32], 1_000 + i as i64);
    }
    assert!(probes().lock().unwrap().len() <= PROBE_CAP);
}

/// A node that answers our roster read with another identity's roster is not ours.
struct ServesOther(FakeNodes, String);

impl NodeTransport for ServesOther {
    fn send(&self, req: storage_nodes::NodeRequest) -> storage_nodes::NodeFuture<'_> {
        if req.method == "GET" && req.path == "/admin/roster" {
            let body = self.1.clone().into_bytes();
            return Box::pin(async move { Ok(storage_nodes::NodeReply { status: 200, headers: Vec::new(), body }) });
        }
        self.0.send(req)
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_a_node_serving_another_identitys_roster_is_not_ours() {
    let _g = guard();
    let other = Ident::new(82, 1);
    let w = world(Ident::new(85, 1), &[&other]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let fake = FakeNodes::default();
    let node = fake.add("https://liar.s8.example.com/", 88, 0);
    crate::node::storage_nodes::claim(&fake, &other.d[0], &node.endpoint, &token(88), &other.roster()).await.unwrap();
    let nodes = ServesOther(fake, serde_json::to_string(&other.roster()).unwrap());
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), "", now()).await;
    assert_eq!(got, Err(ConnectRefused::NotOurs));
}

/// Every request a connect sends, kept for a look afterwards.
struct Recording(FakeNodes, std::sync::Mutex<Vec<String>>);

impl NodeTransport for Recording {
    fn send(&self, req: storage_nodes::NodeRequest) -> storage_nodes::NodeFuture<'_> {
        let mut seen = String::from_utf8_lossy(&req.body).into_owned();
        for (k, v) in &req.headers {
            seen.push_str(&format!("\n{k}: {v}"));
        }
        seen.push_str(&format!("\n{}?{}", req.path, req.query));
        self.1.lock().unwrap().push(seen.to_ascii_lowercase());
        self.0.send(req)
    }
}

/// F4 (S8 review): whoever terminates TLS for the address sees no setup token, only a
/// proof bound to the compared key and this device, so it cannot claim the node first.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s8_the_setup_token_never_travels() {
    let _g = guard();
    let w = world(Ident::new(90, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = Recording(FakeNodes::default(), Default::default());
    let node = nodes.0.add("https://wire.s8.example.com/", 91, 0);
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    let got = connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), &token(91), now()).await;
    assert_eq!(got, Ok(node.clone()));
    let sent = nodes.1.lock().unwrap();
    assert!(sent.iter().any(|r| r.contains("/admin/claim")), "a claim was sent");
    assert!(sent.iter().all(|r| !r.contains(&token(91))), "the token never leaves the device");
}

fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).expect("read src").flatten() {
        let p = entry.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            let name = p.to_string_lossy().replace('\\', "/");
            let text = std::fs::read_to_string(&p).unwrap_or_default().replace("\r\n", "\n");
            out.push((name, text));
        }
    }
}

/// The body of `fn name` in `text` (from its line to the next line that closes at column
/// zero), or empty.
fn fn_body<'a>(text: &'a str, name: &str) -> &'a str {
    let Some(at) = text.find(&format!("fn {name}(")) else { return "" };
    let rest = &text[at..];
    &rest[..rest.find("\n}\n").map_or(rest.len(), |e| e + 2)]
}

/// F1 (S8 review): only the connect path, after the person compared the fingerprint,
/// sets a node as ours. No other non-test code names `OwnBody::Node` but the type's own
/// module, the store reads, the removal, and `spawn_connect` itself; a new site is a new
/// way to trust a key and fails here until it is judged.
#[test]
fn s8_only_the_connect_path_sets_a_node_as_ours() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let site = "OwnBody::Node";
    let mut found = Vec::new();
    for (name, text) in &files {
        let rel = name.split("/src/").last().unwrap_or(name);
        let test_file = rel.ends_with("_tests.rs") || rel.contains("test_harness") || rel.ends_with("_scan.rs");
        // Non-test code only: anything after a `#[cfg(test)]` module line is a test.
        let live = text.split("#[cfg(test)]\nmod ").next().unwrap_or(text);
        if test_file || rel == "frb_generated.rs" || !live.contains(site) {
            continue;
        }
        found.push((rel.to_string(), live.matches(site).count()));
    }
    found.sort();
    let want = [
        ("api/storage_node.rs".to_string(), 1),
        ("node/node_offer.rs".to_string(), 7),
        ("node/node_offer_wire.rs".to_string(), 1),
        ("node/storage_nodes.rs".to_string(), 1),
    ];
    assert_eq!(found, want, "a new place names OwnBody::Node: only spawn_connect may set our node");
    let text = |rel: &str| files.iter().find(|(n, _)| n.ends_with(rel)).map(|(_, t)| t.clone()).unwrap();
    let api = text("/src/api/storage_node.rs");
    let at = api.find(site).unwrap();
    assert!(api[at..].starts_with("OwnBody::Node { endpoint: String::new(), key: String::new(), removed: true }"), "the FFI only removes");
    let wire = text("/src/node/node_offer_wire.rs");
    assert!(fn_body(&wire, "spawn_connect").contains(site), "the one setter lives in spawn_connect");
    let reads = text("/src/node/storage_nodes.rs");
    let at = reads.find(site).unwrap();
    assert!(reads[at..].starts_with("OwnBody::Node { endpoint, key, removed: false } => "), "the store read only matches");
}
