//! The storage node client against the node's own authority (`hbp_auth::RosterAuthority`)
//! behind a fake transport: clock, passes, claim, the pusher and served rosters.

use super::*;
use crate::node::hbp_auth::{AdminOp, HbpRequest, RosterAuthority, WriteAuthority};
use crate::node::node_offer::tests::{guard, kp, now, world, Ident, World};
use crate::node::node_offer::{ingest_own, sign_own, OwnBody};

/// In-process nodes by endpoint, each judging requests with the real `RosterAuthority`.
#[derive(Default)]
pub(crate) struct FakeNodes(pub Mutex<HashMap<String, FakeNode>>);

pub(crate) struct FakeNode {
    pub key: ed25519_dalek::SigningKey,
    pub auth: RosterAuthority,
    /// The node's clock minus ours, in seconds.
    pub skew_s: i64,
    /// A captured status served in place of a fresh one.
    pub replay_status: Option<NodeReply>,
    /// Admin changes still to answer 503 "retry" (a race with the operator's CLI).
    pub races: u32,
}

fn hdr<'a>(req: &'a NodeRequest, name: &str) -> Option<&'a str> {
    req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn answer(status: u16, body: impl Into<Vec<u8>>) -> NodeReply {
    NodeReply { status, headers: Vec::new(), body: body.into() }
}

impl FakeNodes {
    /// A fresh, unclaimed node at `endpoint` whose setup token is `[seed; 32]`.
    pub(crate) fn add(&self, endpoint: &str, seed: u8, skew_s: i64) -> NodeAddr {
        let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        let mut auth = RosterAuthority::new(key.verifying_key().to_bytes(), None);
        auth.set_setup_token(&[seed; 32]);
        let node = NodeAddr { key: hex::encode(key.verifying_key().to_bytes()), endpoint: endpoint.to_string() };
        self.0.lock().unwrap().insert(endpoint.to_string(), FakeNode { key, auth, skew_s, replay_status: None, races: 0 });
        node
    }

    /// Whether the node at `endpoint` would take a write from `device` now.
    pub(crate) fn counts(&self, endpoint: &str, device: &str) -> bool {
        self.0.lock().unwrap().get(endpoint).and_then(|n| n.auth.roster().map(|r| r.authority().counts(device))).unwrap_or(false)
    }

    fn handle(&self, req: &NodeRequest) -> Result<NodeReply, String> {
        let mut nodes = self.0.lock().unwrap();
        let node = nodes.get_mut(&req.endpoint).ok_or("connection refused")?;
        let now = local_ms() / 1000 + node.skew_s;
        if (req.method, req.path.as_str()) == ("GET", "/status") {
            if let Some(r) = &node.replay_status {
                return Ok(r.clone());
            }
            let c = req.query.strip_prefix("c=").and_then(|h| hex::decode(h).ok()).unwrap_or_default();
            let body = serde_json::json!({ "v": 1, "node": hex::encode(node.key.verifying_key().to_bytes()), "claimed": node.auth.claimed() })
                .to_string()
                .into_bytes();
            let sig = hbp_auth::sign_status(&node.key, &c, now, &body);
            return Ok(NodeReply {
                status: 200,
                headers: vec![("hbp-time".into(), now.to_string()), ("hbp-sig".into(), hex::encode(sig))],
                body,
            });
        }
        let time: i64 = hdr(req, "Hbp-Time").and_then(|t| t.parse().ok()).ok_or("no time")?;
        if (now - time).abs() > hbp_auth::CLOCK_WINDOW_S {
            return Ok(answer(401, r#"{"error":"time"}"#));
        }
        let binding = hdr(req, "Hbp-Body").and_then(lower_hex::<32>);
        let r = HbpRequest {
            method: req.method,
            path: &req.path,
            query: &req.query,
            content_length: req.body.len() as u64,
            body_binding: binding,
            body_hash: binding.map(|_| Sha256::digest(&req.body).into()),
            hbp_time: time,
            nonce: hdr(req, "Hbp-Nonce").and_then(lower_hex::<16>).ok_or("no nonce")?,
            pass: hdr(req, "Hbp-Pass").ok_or("no pass")?,
            sig: hdr(req, "Hbp-Sig").and_then(lower_hex::<64>).ok_or("no sig")?,
        };
        let op = match (req.method, req.path.as_str()) {
            ("GET", "/admin/roster") => {
                return Ok(match node.auth.judge(&r, now) {
                    Ok(_) => answer(200, serde_json::to_vec(node.auth.roster().unwrap()).unwrap()),
                    // As hollow-blobd words it: connect acts on this very code.
                    Err(crate::node::hbp_auth::Refusal::NotCounted) => answer(403, r#"{"error":"not_counted"}"#),
                    Err(e) => answer(403, format!("{e:?}")),
                });
            }
            ("POST", "/admin/roster") => AdminOp::Push { roster: serde_json::from_slice(&req.body).map_err(|e| e.to_string())? },
            ("POST", "/admin/claim") => {
                let v: serde_json::Value = serde_json::from_slice(&req.body).map_err(|e| e.to_string())?;
                AdminOp::Claim {
                    proof: v["proof"].as_str().and_then(lower_hex::<64>).ok_or("proof")?,
                    roster: serde_json::from_value(v["roster"].clone()).map_err(|e| e.to_string())?,
                }
            }
            _ => return Ok(answer(404, "")),
        };
        if node.races > 0 {
            node.races -= 1;
            return Ok(answer(503, r#"{"error":"retry"}"#));
        }
        Ok(match node.auth.admin(op, &r, now) {
            Ok(o) => answer(200, serde_json::json!({ "digest": o.digest }).to_string()),
            Err(crate::node::hbp_auth::Refusal::BadToken) => answer(403, r#"{"error":"bad_token"}"#),
            Err(e) => answer(403, format!("{e:?}")),
        })
    }
}

impl NodeTransport for FakeNodes {
    fn send(&self, req: NodeRequest) -> NodeFuture<'_> {
        let r = self.handle(&req);
        Box::pin(async move { r })
    }
}

fn token(seed: u8) -> String {
    hex::encode([seed; 32])
}

fn own(w: &World, dev: usize, node: &NodeAddr, at: i64) {
    let s = sign_own(&w.me.d[dev], &w.me.master(), OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false }, at);
    assert!(matches!(ingest_own(&w.store, &w.me.master(), &w.me.dev(dev), &s, now()), node_offer::Ingested::Stored { .. }));
}

fn paths(w: &World) -> (String, String) {
    (w._tmp.path().join("node_offer.db").to_string_lossy().into_owned(), "ab".repeat(32))
}

fn channels() -> (mpsc::Sender<NetworkEvent>, mpsc::Receiver<NetworkEvent>, tokio::sync::mpsc::UnboundedSender<super::super::ws_client::WsCommand>) {
    let (tx, rx) = mpsc::channel(256);
    let (ws, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
    (tx, rx, ws)
}

/// F6: a status counts only for the challenge this client sent; a captured one, signed
/// by the real node for someone else's challenge, never does.
#[tokio::test]
async fn s3_a_replayed_status_is_not_fresh() {
    let nodes = FakeNodes::default();
    let node = nodes.add("https://replay.s3.example.com/", 41, 0);
    assert!(fresh_status(&nodes, &node, true).await.is_ok(), "control: a live status is fresh");
    let captured = nodes.handle(&NodeRequest {
        endpoint: node.endpoint.clone(),
        method: "GET",
        path: "/status".into(),
        query: format!("c={}", "00".repeat(16)),
        headers: Vec::new(),
        body: Vec::new(),
        own: true,
    });
    nodes.0.lock().unwrap().get_mut(&node.endpoint).unwrap().replay_status = captured.ok();
    assert!(fresh_status(&nodes, &node, true).await.is_err());
}

/// F6, Q11: a device whose clock is hours off still writes: every stamp is node time.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_skewed_device_still_writes_through_the_node_offset() {
    let _g = guard();
    let w = world(Ident::new(30, 1), &[]);
    let nodes = FakeNodes::default();
    let node = nodes.add("https://skew.s3.example.com/", 42, 3 * 3600);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    let claimed = claim(&nodes, &w.me.d[0], &node.endpoint, &token(42), &roster).await;
    assert_eq!(claimed, Ok(node.clone()));
    assert!(push_roster(&nodes, &w.me.d[0], &node, &roster).await.is_ok());
    assert!(nodes.counts(&node.endpoint, &w.me.dev(0)));
}

/// A2: the node's key comes from its own signed status; a wrong token claims nothing.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_claim_needs_the_setup_token() {
    let _g = guard();
    let w = world(Ident::new(30, 1), &[]);
    let nodes = FakeNodes::default();
    let node = nodes.add("https://claim.s3.example.com/", 43, 0);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    assert!(claim(&nodes, &w.me.d[0], &node.endpoint, &token(44), &roster).await.is_err());
    assert!(!nodes.0.lock().unwrap()[&node.endpoint].auth.claimed());
    assert!(claim(&nodes, &w.me.d[0], &node.endpoint, &token(43), &roster).await.is_ok());
}

/// A3, F4: once our roster removes a sibling that had moved our node, the pusher takes
/// the removal to the node we used before, and our node stops counting the removed
/// device; the sibling's own node, which only it named, hears nothing more from us.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_removed_siblings_node_change_is_undone_and_the_removal_reaches_the_real_node() {
    let _g = guard();
    let w = world(Ident::new(30, 2), &[]);
    let (me, honest, thief) = (w.me.master(), w.me.dev(0), w.me.dev(1));
    let (db, pass) = paths(&w);
    let (event_tx, _rx, ws) = channels();
    let nodes = FakeNodes::default();
    let real = nodes.add("https://real.s3.example.com/", 45, 0);
    let evil = nodes.add("https://evil.s3.example.com/", 46, 0);
    let roster = crate::node::roster_book::load(&w.store, &me).unwrap();
    claim(&nodes, &w.me.d[0], &real.endpoint, &token(45), &roster).await.unwrap();
    claim(&nodes, &w.me.d[1], &evil.endpoint, &token(46), &roster).await.unwrap();
    let t = now();
    own(&w, 0, &real, t - 10);
    own(&w, 1, &evil, t - 5);
    assert_eq!(node_offer::own_node(&w.store, &me), Some(evil.clone()), "the thief's change is in effect while it counts");
    assert!(nodes.counts(&real.endpoint, &thief));

    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &honest);
    assert_eq!(node_offer::own_node(&w.store, &me), Some(real.clone()), "back to the node a counted device set");
    let plan = push_plan(&w.store, &me, &honest, local_ms()).unwrap();
    let targets: Vec<(String, bool)> = plan.targets.iter().map(|t| (t.node.endpoint.clone(), t.current)).collect();
    assert_eq!(targets, vec![(real.endpoint.clone(), true)]);
    assert_eq!(run_pusher(&nodes, &w.me.d[0], &me, &event_tx, &ws, &db, &pass).await, 1);
    assert!(!nodes.counts(&real.endpoint, &thief), "the real node no longer takes the thief's writes");
    assert!(nodes.counts(&real.endpoint, &honest));
    assert!(nodes.counts(&evil.endpoint, &thief), "the thief's own node never heard from us again");
    assert!(push_plan(&w.store, &me, &honest, local_ms()).unwrap().targets.is_empty(), "confirmed, nothing due");
}

/// A3: a node we used within 30 days but no longer use gets a removal and nothing else;
/// one older than that is not a target.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_removal_reaches_every_node_used_within_thirty_days() {
    let _g = guard();
    let w = world(Ident::new(30, 2), &[]);
    let (me, honest) = (w.me.master(), w.me.dev(0));
    let nodes = FakeNodes::default();
    let old = nodes.add("https://old.s3.example.com/", 47, 0);
    let stale = nodes.add("https://stale.s3.example.com/", 48, 0);
    let now_node = nodes.add("https://now.s3.example.com/", 49, 0);
    let t = now();
    own(&w, 0, &stale, t - node_offer::ENDPOINT_KEEP_MS - 60_000);
    own(&w, 0, &old, t - 20);
    own(&w, 0, &now_node, t - 10);
    let plan = push_plan(&w.store, &me, &honest, local_ms()).unwrap();
    assert_eq!(plan.targets.iter().map(|t| t.node.endpoint.clone()).collect::<Vec<_>>(), vec![now_node.endpoint.clone()], "no removal yet: only our node");
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &honest);
    let mut due: Vec<String> = push_plan(&w.store, &me, &honest, local_ms()).unwrap().targets.into_iter().map(|t| t.node.endpoint).collect();
    due.sort();
    assert_eq!(due, vec![now_node.endpoint.clone(), old.endpoint.clone()]);
}

/// A3: only a device our roster counts pushes; the node would refuse anyone else.
#[test]
fn s3_only_a_counted_device_pushes() {
    let _g = guard();
    let w = world(Ident::new(30, 1), &[]);
    assert!(push_plan(&w.store, &w.me.master(), &w.me.dev(0), local_ms()).is_some());
    assert!(push_plan(&w.store, &w.me.master(), &kp(99).peer_id(), local_ms()).is_none());
}

/// A3: a failed push waits out its backoff unless our roster moved since.
#[test]
fn s3_a_failed_push_waits_unless_the_roster_moved() {
    let k = "dev|https://backoff.s3.example.com/|ab";
    let t = 1_000_000;
    assert!(may_try(k, 5, t));
    tried(k, 5, t, false);
    assert!(!may_try(k, 5, t + 1));
    assert!(may_try(k, 5, t + RETRY_FIRST_MS));
    assert!(may_try(k, 6, t + 1), "our roster moved: at once");
    tried(k, 5, t, false);
    assert!(!may_try(k, 5, t + RETRY_FIRST_MS), "the backoff doubles");
    tried(k, 5, t, true);
    assert!(may_try(k, 5, t + 1));
}

/// A4: a pass is held and reused until a week before its end, then minted again.
#[test]
fn s3_a_pass_is_reused_until_a_week_is_left() {
    let d = kp(61);
    let key = [61u8; 32];
    let scope = hbp_auth::personal_scope(&kp(62).peer_id());
    let t = 1_800_000_000;
    let first = pass_for(&d, &scope, &key, t).unwrap();
    assert_eq!(pass_for(&d, &scope, &key, t + 22 * 86_400).unwrap(), first);
    let renewed = pass_for(&d, &scope, &key, t + 24 * 86_400).unwrap();
    assert_ne!(renewed, first);
    let p = hbp_auth::parse_pass(&renewed).unwrap();
    assert_eq!((p.iat, p.exp), (t + 24 * 86_400, t + 24 * 86_400 + PASS_LIFE_S));
}

/// N8: a roster our node serves merges as our own, with no transport sender: its
/// removals land, its pending joins start no first sight, and another identity's never lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_node_served_roster_lands_as_ours_without_first_sights() {
    let _g = guard();
    let friend = Ident::new(10, 1);
    let w = world(Ident::new(30, 2), &[&friend]);
    let (me, honest) = (w.me.master(), w.me.dev(0));
    let (db, pass) = paths(&w);
    let (event_tx, _rx, ws) = channels();
    let p = kp(19);
    let mut served = w.me.roster();
    w.me.remove(&mut served, 0, 1);
    served.add_consent(crate::identity::roster::sign_consent(&p, &me));
    served.add_pending(crate::identity::roster::sign_pending(&w.me.m, &served.base(), &p.peer_id()));
    let mut theirs = friend.roster();
    theirs.add_consent(crate::identity::roster::sign_consent(&p, &friend.master()));
    theirs.add_vouch(crate::identity::roster::sign_vouch(&friend.d[0], &friend.master(), &theirs.base(), &p.peer_id()));
    assert!(!ingest_node_served(&event_tx, &ws, &me, &honest, theirs, &db, &pass).await, "a friend's roster, held here, from our node");
    assert!(!crate::node::roster_book::load(&w.store, &friend.master()).unwrap().authority().counts(&p.peer_id()));
    assert!(ingest_node_served(&event_tx, &ws, &me, &honest, served.clone(), &db, &pass).await);
    let held = crate::node::roster_book::load(&w.store, &me).unwrap();
    assert!(!held.authority().counts(&w.me.dev(1)), "the removal landed");
    assert!(held.pendings.is_empty(), "no pending join from a node");
    assert!(!w.store.load_roster_seen(&me, &held.base()).unwrap().contains_key(&p.peer_id()), "no first sight from a node");
}

/// A3, F4: the nodes we used are kept per signer, so a flood of one signer's settings
/// never evicts another's node, and a node unused for 30 days stops being a target.
#[test]
fn s3_one_signers_nodes_never_evict_anothers_and_old_ones_go() {
    let _g = guard();
    let w = world(Ident::new(30, 1), &[]);
    let t = now();
    let keep = node_offer::ENDPOINT_KEEP_MS;
    w.store.node_seen_note("https://honest.s3.example.com/", &"aa".repeat(32), "honest", t, t).unwrap();
    for i in 0..6 {
        w.store.node_seen_note(&format!("https://flood{i}.s3.example.com/"), &"bb".repeat(32), "thief", t + i, t).unwrap();
    }
    let rows = w.store.node_seen_list(t);
    let named_by = |who: &str| rows.iter().filter(|r| r.signers.iter().any(|s| s == who)).count();
    assert_eq!(named_by("honest"), 1, "the honest node survives the flood");
    assert_eq!(named_by("thief"), node_offer::ENDPOINTS_PER_SIGNER);
    assert_eq!(rows.len(), 1 + node_offer::ENDPOINTS_PER_SIGNER, "a node no signer names any more is gone");
    assert!(w.store.node_seen_list(t + keep + 10).is_empty(), "a node unused for 30 days is no target");
    w.store.node_seen_note("https://later.s3.example.com/", &"cc".repeat(32), "honest", t + keep + 10, t + keep + 10).unwrap();
    assert_eq!(w.store.node_seen_list(t).len(), 1, "and its row goes");
}

/// S2's 503 "retry": an admin change raced the operator and changed nothing; the client
/// sends it once more under a new nonce, and gives up after a second race.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_push_raced_by_the_operator_is_sent_again() {
    let _g = guard();
    let w = world(Ident::new(30, 1), &[]);
    let nodes = FakeNodes::default();
    let node = nodes.add("https://race.s3.example.com/", 51, 0);
    let roster = crate::node::roster_book::load(&w.store, &w.me.master()).unwrap();
    claim(&nodes, &w.me.d[0], &node.endpoint, &token(51), &roster).await.unwrap();
    nodes.0.lock().unwrap().get_mut(&node.endpoint).unwrap().races = 1;
    assert!(push_roster(&nodes, &w.me.d[0], &node, &roster).await.is_ok());
    nodes.0.lock().unwrap().get_mut(&node.endpoint).unwrap().races = 2;
    assert!(push_roster(&nodes, &w.me.d[0], &node, &roster).await.is_err());
}

// e16-s3 hostile review (adopted)

/// F4 is for the REAL node: a node only a since-removed device named gets no more of our
/// roster (nor our devices' addresses every half hour for 30 days).
#[test]
fn s3r_a_removed_thiefs_node_is_no_push_target() {
    let _g = guard();
    let w = world(Ident::new(10, 2), &[]);
    let me = w.me.master();
    let t = now();
    let real = NodeAddr { key: hex::encode([1u8; 32]), endpoint: "https://real.example.com/".into() };
    let evil = NodeAddr { key: hex::encode([9u8; 32]), endpoint: "https://evil.example.com/".into() };
    own(&w, 0, &real, t - 1_000);
    own(&w, 1, &evil, t);
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    let plan = push_plan(&w.store, &me, &w.me.dev(0), now()).expect("a counted device plans");
    let to: Vec<&str> = plan.targets.iter().map(|x| x.node.endpoint.as_str()).collect();
    assert!(to.contains(&real.endpoint.as_str()), "control: the real node gets the removal");
    assert!(!to.contains(&evil.endpoint.as_str()), "the removed device's own node is still a target: {to:?}");
}

// e16-s3 fix round

/// B1: a node keeps EVERY signer that named it, so a removed device naming it as well
/// never takes it off the removal's way while a counted device named it too.
#[test]
fn s3_a_node_two_signers_named_stays_a_target_while_one_counts() {
    let _g = guard();
    let w = world(Ident::new(30, 2), &[]);
    let me = w.me.master();
    let t = now();
    let old = NodeAddr { key: hex::encode([3u8; 32]), endpoint: "https://shared.s3.example.com/".into() };
    let cur = NodeAddr { key: hex::encode([4u8; 32]), endpoint: "https://current.s3.example.com/".into() };
    own(&w, 0, &old, t - 30);
    own(&w, 1, &old, t - 20);
    own(&w, 0, &cur, t - 10);
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    let mut to: Vec<(String, bool)> =
        push_plan(&w.store, &me, &w.me.dev(0), now()).unwrap().targets.into_iter().map(|x| (x.node.endpoint, x.current)).collect();
    to.sort();
    assert_eq!(to, vec![(cur.endpoint.clone(), true), (old.endpoint.clone(), false)], "the node our counted device named too");
}

/// B1: an old node that never answers is pushed to at most three times a day, never on
/// the half-hour backoff for a month; the next day it is a target again.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_an_old_node_is_tried_three_times_a_day() {
    let _g = guard();
    let w = world(Ident::new(30, 2), &[]);
    let (me, honest) = (w.me.master(), w.me.dev(0));
    let (db, pass) = paths(&w);
    let (event_tx, _rx, ws) = channels();
    let nodes = FakeNodes::default(); // nobody answers
    let t = now();
    let old = NodeAddr { key: hex::encode([5u8; 32]), endpoint: "https://gone.s3.example.com/".into() };
    let cur = NodeAddr { key: hex::encode([6u8; 32]), endpoint: "https://down.s3.example.com/".into() };
    own(&w, 0, &old, t - 20);
    own(&w, 0, &cur, t - 10);
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &honest);
    assert_eq!(run_pusher(&nodes, &w.me.d[0], &me, &event_tx, &ws, &db, &pass).await, 0);
    let tries = |n: &NodeAddr| w.store.node_seen_list(now()).into_iter().find(|r| r.endpoint == n.endpoint).map(|r| r.tries);
    assert_eq!(tries(&old), Some(1), "a push to the old node counts as one of its tries");
    assert_eq!(tries(&cur), Some(0), "our current node is never capped");
    for _ in 0..OLD_NODE_TRIES_PER_DAY - 1 {
        w.store.node_seen_tried(&old.endpoint, &old.key, now(), DAY_MS).unwrap();
    }
    let due = |at: i64| push_plan(&w.store, &me, &honest, at).unwrap().targets.into_iter().any(|x| x.node == old);
    assert!(!due(now()), "three tries spent: no more today");
    assert!(due(now() + DAY_MS + 1), "the next day it is a target again");
}

// e16-s4 fix round

/// A friend re-offering new addresses cannot grow the clock book: past the cap, stale
/// clocks go first, then the one read longest ago; a held node's clock is replaced in place.
#[test]
fn s4r_the_clock_book_is_bounded() {
    let now = 10 * CLOCK_FRESH_MS;
    let c = |at_ms| Clock { offset_s: 0, at_ms };
    let mut book = HashMap::new();
    // Stale both ways: read too long ago, and stamped after now (never fresh).
    clock_insert(&mut book, "old".into(), c(now - CLOCK_FRESH_MS - 1), now);
    clock_insert(&mut book, "ahead".into(), c(now + CLOCK_FRESH_MS), now);
    for i in 0..CLOCK_CAP - 2 {
        clock_insert(&mut book, format!("n{i}"), c(now - 1000 + i as i64), now);
    }
    assert_eq!(book.len(), CLOCK_CAP);
    clock_insert(&mut book, "new".into(), c(now), now);
    assert!(book.len() == CLOCK_CAP - 1 && !book.contains_key("old") && !book.contains_key("ahead") && book.contains_key("n0"), "stale clocks go first");
    clock_insert(&mut book, "newer".into(), c(now), now);
    assert!(book.len() == CLOCK_CAP && book.contains_key("n0"));
    clock_insert(&mut book, "newest".into(), c(now), now);
    assert!(book.len() == CLOCK_CAP && !book.contains_key("n0") && book.contains_key("n1"), "then the one read longest ago");
    clock_insert(&mut book, "n5".into(), c(now + 1), now);
    assert!(book.len() == CLOCK_CAP && book.contains_key("n6"), "a held node's clock is replaced in place");
    for i in 0..1000 {
        clock_insert(&mut book, format!("flood{i}"), c(now), now);
    }
    assert_eq!(book.len(), CLOCK_CAP);
}

/// Every fresh status books its clock through the cap: statuses from more nodes than it
/// holds leave the process book at the cap.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s4r_statuses_from_many_nodes_stay_within_the_clock_cap() {
    let _g = guard();
    let nodes = FakeNodes::default();
    for i in 0..CLOCK_CAP + 40 {
        let node = nodes.add(&format!("https://n{i}.s4.example.com/"), 51, 0);
        fresh_status(&nodes, &node, false).await.unwrap();
        assert!(node_now_s(&node).is_some(), "the newest node's clock is held");
    }
    assert!(clocks().lock().unwrap().len() <= CLOCK_CAP);
}

/// A pusher with no node of ours and none used skips its store lease until one of our
/// node settings lands, our roster moves or ten minutes pass; with a node it never idles.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s4r_a_pusher_with_no_node_skips_the_store() {
    let _g = guard();
    let w = world(Ident::new(93, 1), &[]);
    let (me, dev) = (w.me.master(), w.me.dev(0));
    let (db, pass) = paths(&w);
    let (event_tx, _rx, ws) = channels();
    let nodes = FakeNodes::default();
    let rev = || crate::node::roster_book::revision(&me);
    assert!(!idle(&dev, rev(), local_ms()), "nothing known yet");
    assert_eq!(run_pusher(&nodes, &w.me.d[0], &me, &event_tx, &ws, &db, &pass).await, 0);
    assert!(idle(&dev, rev(), local_ms()), "nothing to push: the next ticks skip the store");
    assert!(!idle(&dev, rev() + 1, local_ms()), "a roster change wakes it");
    assert!(!idle(&dev, rev(), local_ms() + IDLE_RECHECK_MS), "ten minutes on, it reads the store again");
    let node = nodes.add("https://mine.s4.example.com/", 52, 0);
    own(&w, 0, &node, now());
    assert!(!idle(&dev, rev(), local_ms()), "a node setting wakes it");
    assert_eq!(run_pusher(&nodes, &w.me.d[0], &me, &event_tx, &ws, &db, &pass).await, 0, "unclaimed: the push fails");
    assert!(!idle(&dev, rev(), local_ms()), "a pusher with a node never idles");
}
