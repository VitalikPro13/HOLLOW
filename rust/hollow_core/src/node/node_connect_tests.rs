//! Connecting our own node (S8, Q12): only the key the person compared is ever claimed or
//! adopted, against nodes that judge with the real `RosterAuthority`.

use super::*;
use crate::node::hbp_client::HbpError;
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
    assert_eq!(
        connect(&nodes, &w.me.d[0], &roster, &node.endpoint, &id, &token(72), now()).await,
        Err(ConnectRefused::Failed(say::TOKEN.into()))
    );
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
        seen.push_str(&format!("\n{} {}?{}", req.method, req.path, req.query));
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

// -- e16-refback: a node of ours that does not know this device yet (R-SN-33) --

use crate::identity::roster;
use crate::node::node_offer::tests::kp;

impl Recording {
    fn posts(&self) -> Vec<String> {
        self.1.lock().unwrap().iter().filter(|r| r.contains("post /admin/roster?")).cloned().collect()
    }
}

/// A node at `endpoint` that `owner`'s first device claimed under `held`.
async fn rb_claimed(endpoint: &str, seed: u8, owner: &Ident, held: &Roster) -> (Recording, NodeAddr) {
    let nodes = Recording(FakeNodes::default(), Default::default());
    let node = nodes.0.add(endpoint, seed, 0);
    storage_nodes::claim(&nodes.0, &owner.d[0], &node.endpoint, &token(seed), held).await.unwrap();
    (nodes, node)
}

/// The person's press, the compare included.
async fn rb_press(nodes: &dyn NodeTransport, dev: &NativeKeypair, r: &Roster, node: &NodeAddr) -> Result<NodeAddr, ConnectRefused> {
    probe(nodes, &node.endpoint, now()).await.unwrap();
    connect(nodes, dev, r, &node.endpoint, &id_of(node), "", now()).await
}

/// `held` with `f` taken in by the phrase: admitted beside the others, or alone.
fn rb_by_phrase(me: &Ident, held: &Roster, f: &NativeKeypair, alone: bool) -> Roster {
    let mut r = held.clone();
    r.add_consent(roster::sign_consent(f, &me.master()));
    let (rec, admit) = if alone {
        (Some(roster::sign_recovery(&me.m, &me.r, now(), &[f.peer_id()], true)), None)
    } else {
        (None, Some(roster::sign_phrase_admit(&me.m, &me.r, now(), &f.peer_id())))
    };
    r.add_phrase_statement(&roster::r_pub_of(&me.r), rec, admit).unwrap();
    r
}

/// A device the phrase took in connects the node its lost sibling claimed, with no token:
/// the node is shown only the statements that count this device, once, and judges them. A
/// recovery that dropped the lost device drops it at the node too.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn e16rb_a_restored_device_connects_its_own_node_without_a_token() {
    let _g = guard();
    let me = Ident::new(100, 3);
    let held = me.roster();
    let f = kp(109);
    for alone in [false, true] {
        let (nodes, node) = rb_claimed("https://back.rb.example.com/", 110, &me, &held).await;
        let ours = rb_by_phrase(&me, &held, &f, alone);
        assert_eq!(rb_press(&nodes, &f, &ours, &node).await, Ok(node.clone()), "alone={alone}");
        assert!(nodes.0.counts(&node.endpoint, &f.peer_id()), "the node counts it now");
        assert_eq!(nodes.0.counts(&node.endpoint, &me.dev(0)), !alone, "alone={alone}: the lost device");
        let posts = nodes.posts();
        assert_eq!(posts.len(), 1, "shown once");
        for d in [me.dev(1), me.dev(2)] {
            assert!(!posts[0].contains(&d.to_ascii_lowercase()), "a device its own statements do not name was shown");
        }
        assert_eq!(rb_press(&nodes, &f, &ours, &node).await, Ok(node.clone()), "and connects again");
        assert_eq!(nodes.posts().len(), 1, "a node that serves us is shown nothing");
    }
}

/// Another identity's node, typed and confirmed by mistake: refused, unchanged, and shown
/// nothing of our roster.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn e16rb_a_strangers_claimed_node_is_never_shown_our_devices() {
    let _g = guard();
    let (me, them) = (Ident::new(112, 2), Ident::new(118, 1));
    let (nodes, node) = rb_claimed("https://theirs.rb.example.com/", 124, &them, &them.roster()).await;
    assert_eq!(rb_press(&nodes, &me.d[0], &me.roster(), &node).await, Err(ConnectRefused::NotOurs));
    assert!(nodes.posts().is_empty(), "our roster went to a stranger's node");
    assert!(nodes.0.counts(&node.endpoint, &them.dev(0)) && !nodes.0.counts(&node.endpoint, &me.dev(0)), "and it stays theirs");
    let sent = nodes.1.lock().unwrap();
    for id in [me.master(), me.dev(1)] {
        assert!(sent.iter().all(|r| !r.contains(&id.to_ascii_lowercase())), "{id} was named to it");
    }
}

/// A device our node removed, whose own copy of the roster never heard of it, and one that
/// only asked to join: neither gets the node, and the second sends nothing.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn e16rb_a_removed_or_waiting_device_never_connects_our_node() {
    let _g = guard();
    let me = Ident::new(130, 2);
    let mut removed = me.roster();
    me.remove(&mut removed, 0, 1);
    let (nodes, node) = rb_claimed("https://removed.rb.example.com/", 136, &me, &removed).await;
    assert!(me.roster().authority().counts(&me.dev(1)), "premise: its own copy still counts it");
    assert_eq!(rb_press(&nodes, &me.d[1], &me.roster(), &node).await, Err(ConnectRefused::NotOurs));
    assert_eq!(nodes.posts().len(), 1, "the node judged it, once");
    assert!(!nodes.0.counts(&node.endpoint, &me.dev(1)));

    let p = kp(139);
    let mut waiting = me.roster();
    waiting.add_consent(roster::sign_consent(&p, &me.master()));
    waiting.add_pending(roster::sign_pending(&me.m, &waiting.base(), &p.peer_id()));
    let (nodes, node) = rb_claimed("https://waiting.rb.example.com/", 137, &me, &me.roster()).await;
    assert_eq!(rb_press(&nodes, &p, &waiting, &node).await, Err(ConnectRefused::NotOurs));
    assert!(nodes.posts().is_empty(), "a device its own roster does not count sends nothing");
    assert!(!nodes.0.counts(&node.endpoint, &p.peer_id()));
}

/// Answers `req` matching `method` on `/admin/roster` with a fixed reply.
struct Fixed(Recording, &'static str, u16, &'static str);

impl NodeTransport for Fixed {
    fn send(&self, req: storage_nodes::NodeRequest) -> storage_nodes::NodeFuture<'_> {
        if req.method == self.1 && req.path == "/admin/roster" {
            let (status, body) = (self.2, self.3.as_bytes().to_vec());
            drop(self.0.send(req));
            return Box::pin(async move { Ok(storage_nodes::NodeReply { status, headers: Vec::new(), body }) });
        }
        self.0.send(req)
    }
}

/// One press shows the statements at most once, whatever the node answers, and only to the
/// key the person compared; a node too busy to judge them is a failure, not someone else's.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn e16rb_a_press_shows_our_statements_once_and_only_to_the_compared_key() {
    let _g = guard();
    let me = Ident::new(142, 1);
    let f = kp(148);
    let ours = rb_by_phrase(&me, &me.roster(), &f, false);
    let (nodes, node) = rb_claimed("https://stuck.rb.example.com/", 149, &me, &me.roster()).await;
    let stuck = Fixed(nodes, "GET", 403, r#"{"error":"not_counted"}"#);
    assert_eq!(rb_press(&stuck, &f, &ours, &node).await, Err(ConnectRefused::NotOurs), "a second no");
    assert_eq!(stuck.0.posts().len(), 1, "never asked in a loop");

    let (nodes, node) = rb_claimed("https://busy.rb.example.com/", 150, &me, &me.roster()).await;
    let busy = Fixed(nodes, "POST", 429, r#"{"error":"slow_down"}"#);
    assert!(matches!(rb_press(&busy, &f, &ours, &node).await, Err(ConnectRefused::Failed(_))));

    // Compared under one key, answered by another: nothing leaves.
    let (nodes, node) = rb_claimed("https://swapped.rb.example.com/", 151, &me, &me.roster()).await;
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    nodes.0.add(&node.endpoint, 152, 0);
    storage_nodes::claim(&nodes.0, &me.d[0], &node.endpoint, &token(152), &me.roster()).await.unwrap();
    assert_eq!(connect(&nodes, &f, &ours, &node.endpoint, &id_of(&node), "", now()).await, Err(ConnectRefused::KeyMoved));
    assert!(nodes.posts().is_empty(), "shown to a key nobody compared");
}

/// Only the person's Connect shows a node our statements: `show_device` has one caller,
/// `connect` one, `spawn_connect` one, the command the dialog sends.
#[test]
fn e16rb_only_the_connect_press_shows_a_node_our_statements() {
    let mut files = Vec::new();
    sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    let callers = |site: &str| -> Vec<(String, usize)> {
        let mut found: Vec<_> = files
            .iter()
            .map(|(n, t)| (n.split("/src/").last().unwrap_or(n).to_string(), t.split("#[cfg(test)]\nmod ").next().unwrap_or(t)))
            .filter(|(n, _)| !n.ends_with("_tests.rs") && !n.contains("test_harness"))
            .map(|(n, t)| (n, t.matches(site).count() - t.matches(&format!("fn {site}")).count()))
            .filter(|(_, c)| *c > 0)
            .collect();
        found.sort();
        found
    };
    assert_eq!(callers("show_device("), [("node/node_connect.rs".to_string(), 1)]);
    assert_eq!(callers("node_connect::connect("), [("node/node_offer_wire.rs".to_string(), 1)]);
    assert_eq!(callers("spawn_connect("), [("node/node_offer_wire.rs".to_string(), 1)]);
    let wire = files.iter().find(|(n, _)| n.ends_with("/node/node_offer_wire.rs")).map(|(_, t)| t.as_str()).unwrap();
    let arm = wire.find("NodeCommand::NodeConnect {").expect("the command's arm");
    assert!(wire[arm..].find("spawn_connect(").is_some_and(|at| at < 600), "spawned by the dialog's command");
}

/// One answer to everything.
struct Says(Result<(u16, &'static str), HbpError>);

impl NodeTransport for Says {
    fn send(&self, _: storage_nodes::NodeRequest) -> storage_nodes::NodeFuture<'_> {
        let r = match &self.0 {
            Ok((status, body)) => Ok(storage_nodes::NodeReply { status: *status, headers: Vec::new(), body: body.as_bytes().to_vec() }),
            Err(e) => Err(e.to_string()),
        };
        Box::pin(async move { r })
    }
}

/// Whatever stands in the way of a connect, the dialog says what happened and what to do,
/// never the client's own word for it.
#[tokio::test]
async fn e16fix2_a_box_that_cannot_be_read_says_what_to_do() {
    for (answer, said) in [
        (Err(HbpError::Unreachable("connect")), say::SILENT),
        (Err(HbpError::Unreachable("transport")), say::SILENT),
        (Err(HbpError::Unreachable("timeout")), say::SLOW),
        (Err(HbpError::Unreachable("name")), say::NO_NAME),
        (Err(HbpError::Refused("redirect")), say::ELSEWHERE),
        (Err(HbpError::Refused("address")), say::ADDRESS),
        (Err(HbpError::Refused(super::super::hbp_client::HOME)), say::HOME),
        (Err(HbpError::BadAnswer("too large")), say::NOT_A_BOX),
        (Ok((404, "")), say::NOT_A_BOX),
        (Ok((200, "<html>")), say::NOT_A_BOX),
        (Ok((200, "{}")), say::NOT_A_BOX),
        (Ok((502, "")), say::BEHIND),
    ] {
        let why = format!("{answer:?}");
        let got = probe(&Says(answer), "https://words.s8.example.com", now()).await;
        assert_eq!(got.map_err(|e| e.to_string()), Err(said.to_string()), "{why}");
    }
    assert_eq!(probe(&Says(Ok((200, ""))), "not an address", now()).await.map_err(|e| e.to_string()), Err(say::ADDRESS.to_string()));
}

/// What a box answers to a claim or a roster read, in words; never its status or code.
#[test]
fn e16fix2_a_box_that_refuses_says_what_to_do() {
    let said = |status, body: &str| {
        storage_nodes::refused(&storage_nodes::NodeReply { status, headers: Vec::new(), body: body.as_bytes().to_vec() })
    };
    assert_eq!(said(403, r#"{"error":"bad_token"}"#), say::TOKEN);
    assert_eq!(said(409, r#"{"error":"claimed"}"#), say::TAKEN);
    let soon = "The storage box was asked too often. Try again in a minute.";
    assert_eq!(said(429, r#"{"error":"too_many_refused"}"#), say::BUSY);
    assert_eq!(said(429, r#"{"error":"slow_down"}"#), soon, "one more every ten seconds");
    assert_eq!(said(429, r#"{"error":"nonce_cache_full"}"#), soon);
    assert_eq!(said(429, "a proxy's own page"), soon);
    for daily in ["daily_writes", "daily_bytes"] {
        assert_eq!(
            said(429, &format!(r#"{{"error":"{daily}"}}"#)),
            "The storage box has reached its limit for today. Try again tomorrow.",
        );
    }
    assert_eq!(said(503, r#"{"error":"retry"}"#), say::TROUBLE);
    assert_eq!(said(400, r#"{"error":"bad_pass"}"#), say::REFUSED);
}

/// A box that went away after the compare is not told as one with another key; either way
/// nothing is claimed.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn e16fix2_a_box_gone_after_the_compare_is_not_called_changed() {
    let _g = guard();
    let w = world(Ident::new(73, 1), &[]);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let nodes = FakeNodes::default();
    let node = nodes.add("https://gone.s8.example.com/", 74, 0);
    probe(&nodes, &node.endpoint, now()).await.unwrap();
    let gone = Says(Err(HbpError::Unreachable("connect")));
    let got = connect(&gone, &w.me.d[0], &roster, &node.endpoint, &id_of(&node), &token(74), now()).await;
    assert_eq!(got, Err(ConnectRefused::Failed(say::SILENT.into())));
    assert!(!nodes.counts(&node.endpoint, &w.me.dev(0)));
}
