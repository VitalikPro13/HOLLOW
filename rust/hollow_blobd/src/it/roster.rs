//! Claim, roster pushes and reads, and the device / lineage / scope budgets, over HTTP.

use super::*;
use crate::identity::roster::{sign_recovery, sign_removal};

fn status_used(r: &Resp) -> u64 {
    r.json()["used_bytes"].as_u64().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_claim_consumes_the_setup_token_once() {
    let n = TestNode::start_unclaimed(config("claim")).await;
    let roster = owner_roster();
    // Unclaimed: no writes, and no claim without a token the operator minted.
    assert_eq!(n.put(&kp(3), &blob_of_plain(10, 1)).await.error(), "unclaimed");
    assert_eq!(n.claim(&kp(3), &"00".repeat(32), &roster).await.error(), "bad_token");
    let token = n.mint_token().await;
    assert_eq!(n.claim(&kp(3), &"11".repeat(32), &roster).await.error(), "bad_token");
    // The master key alone, or a device the roster does not count, cannot claim.
    assert_eq!(n.claim(&master(), &token, &roster).await.error(), "not_counted");
    assert_eq!(n.claim(&kp(200), &token, &roster).await.error(), "not_counted");
    let legacy = Roster::legacy_for_test(&master(), &[&kp(3)]);
    assert_eq!(n.claim(&kp(3), &token, &legacy).await.error(), "bad_pass");
    // The raw token is no claim (S8 F4): only a proof of it is read.
    let raw = serde_json::to_vec(&serde_json::json!({ "token": token, "roster": roster })).unwrap();
    let h = n.signed_body(&kp(3), &n.pass(&kp(3)), "POST", "/admin/claim", &raw);
    assert_eq!(n.req("POST", "/admin/claim", &h, &raw).await.error(), "body");
    // A proof another device made does not claim for this one.
    let theirs = n.claim_body(&kp(200), &token, &roster);
    let h = n.signed_body(&kp(3), &n.pass(&kp(3)), "POST", "/admin/claim", &theirs);
    assert_eq!(n.req("POST", "/admin/claim", &h, &theirs).await.error(), "bad_token");
    // A body that does not hash to its binding.
    let body = n.claim_body(&kp(3), &token, &roster);
    let mut h = n.signed_body(&kp(3), &n.pass(&kp(3)), "POST", "/admin/claim", &body);
    h.retain(|(k, _)| k != "Hbp-Body");
    h.push(("Hbp-Body".into(), "00".repeat(32)));
    assert_eq!(n.req("POST", "/admin/claim", &h, &body).await.error(), "bad_signature");
    let r = n.claim(&kp(3), &token, &roster).await;
    assert_eq!(r.status, 200, "{}", r.error());
    assert_eq!(r.json()["digest"].as_str().unwrap(), roster.verified((T0 * 1000) as i64).digest());
    assert!(r.h("hbp-roster").is_some());
    assert_eq!(n.claim(&kp(3), &token, &roster).await.error(), "claimed");
    // Once claimed, the CLI refuses a new token.
    {
        let store = n.node.store.lock().unwrap();
        assert!(crate::mint_setup_token(&store, &n.node_key()).is_err());
    }
    assert_eq!(n.put(&device(1), &blob_of_plain(10, 2)).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_pushed_to_the_node_refuses_the_device_and_survives_a_restart() {
    let cfg = config("removal");
    let n = TestNode::start(cfg.clone()).await;
    let thief = device(5);
    assert_eq!(n.put(&thief, &blob_of_plain(10, 3)).await.status, 201);
    let mut r = owner_roster();
    let base = r.base();
    r.add_removal(sign_removal(&kp(3), &master().peer_id(), &base, &thief.peer_id(), &[]));
    let p = n.push(&kp(3), &r).await;
    assert_eq!(p.status, 200, "{}", p.error());
    assert_eq!(p.h("hbp-roster"), Some(p.json()["digest"].as_str().unwrap()));
    assert_eq!(n.put(&thief, &blob_of_plain(10, 4)).await.error(), "not_counted");
    // Its own pushes are refused too, and an older roster never brings it back.
    assert_eq!(n.push(&thief, &owner_roster()).await.error(), "push_refused");
    assert_eq!(n.push(&kp(3), &owner_roster()).await.status, 200);
    assert_eq!(n.put(&thief, &blob_of_plain(10, 5)).await.error(), "not_counted");
    n.stop().await;
    let n = TestNode::start_unclaimed(cfg).await;
    assert_eq!(n.put(&thief, &blob_of_plain(10, 6)).await.error(), "not_counted", "persisted");
    assert_eq!(n.put(&device(1), &blob_of_plain(10, 7)).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roster_pushes_from_strangers_and_bad_bodies_change_nothing() {
    let n = TestNode::start(config("pushjunk")).await;
    let before = n.get("/status", &[]).await;
    let _ = before;
    let digest = n.node.authority().digest();
    assert_eq!(n.push(&kp(200), &owner_roster()).await.error(), "push_refused");
    let h = n.signed_body(&kp(3), &n.pass(&kp(3)), "POST", "/admin/roster", b"not json");
    assert_eq!(n.req("POST", "/admin/roster", &h, b"not json").await.error(), "body");
    // Larger than a roster may be: refused whole before it is read.
    let big = vec![b' '; crate::identity::roster::MAX_ROSTER_BYTES + 1];
    let h = n.signed_body(&kp(3), &n.pass(&kp(3)), "POST", "/admin/roster", &big);
    assert_eq!(n.req("POST", "/admin/roster", &h, &big).await.status, 413);
    // A recovery under another phrase key is refused even from a counted device's push.
    let mut evil = owner_roster();
    let other = kp(99);
    evil.r_pub = crate::identity::roster::r_pub_of(&other);
    evil.recoveries = vec![sign_recovery(&master(), &other, (T0 as i64) * 1000, &[kp(200).peer_id()], false)];
    let _ = n.push(&kp(3), &evil).await;
    assert_eq!(n.put(&kp(200), &blob_of_plain(10, 8)).await.error(), "not_counted");
    assert_eq!(n.push(&kp(3), &owner_roster()).await.status, 200);
    assert_eq!(n.node.authority().digest(), digest);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_roster_read_is_for_counted_devices_at_the_push_rate() {
    let n = TestNode::start(config("rosterread")).await;
    let read = |dev: &NativeKeypair| {
        let h = n.signed(dev, &n.pass(dev), "GET", "/admin/roster", 0);
        let n = &n;
        async move { n.req("GET", "/admin/roster", &h, b"").await }
    };
    assert_eq!(read(&kp(200)).await.error(), "not_counted");
    let r = read(&device(1)).await;
    assert_eq!(r.status, 200);
    let held: Roster = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(held.master, master().peer_id());
    for _ in 1..crate::limits::BUCKET_SIZE {
        assert_eq!(read(&device(1)).await.status, 200);
    }
    let spent = read(&device(1)).await;
    assert_eq!((spent.status, spent.error().as_str()), (429, "slow_down"));
    assert_eq!(n.push(&device(1), &owner_roster()).await.status, 429, "pushes share the bucket");
    assert_eq!(read(&device(2)).await.status, 200, "per device");
    n.set_now(n.now() + 10);
    assert_eq!(read(&device(1)).await.status, 200);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cli_token_reaches_a_running_node() {
    let n = TestNode::start_unclaimed(config("clitoken")).await;
    let first = n.mint_token().await;
    let second = n.mint_token().await;
    // Only the newest token counts.
    assert_eq!(n.claim(&kp(3), &first, &owner_roster()).await.error(), "bad_token");
    assert_eq!(n.claim(&kp(3), &second, &owner_roster()).await.status, 200);
    // release-owner, written by the CLI, is picked up and frees the node for a new claim.
    {
        let store = n.node.store.lock().unwrap();
        crate::release_owner(&store, &n.node_key()).unwrap();
    }
    n.node.reload_authority_if_changed().await;
    assert_eq!(n.put(&device(1), &blob_of_plain(10, 9)).await.error(), "unclaimed");
    n.stop().await;
}

fn budget_cfg(tag: &str) -> Config {
    let mut cfg = config(tag);
    cfg.budgets = crate::config::Budgets {
        device_bytes: 5 * MIB,
        device_writes: 4,
        lineage_bytes: 8 * MIB,
        lineage_writes: 6,
        scope_bytes: 12 * MIB,
        scope_writes: 9,
    };
    cfg.quota_bytes = 256 * MIB;
    cfg
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_new_passes_do_not_reset_the_daily_limit() {
    let n = TestNode::start(budget_cfg("newpass")).await;
    let dev = device(1);
    assert_eq!(n.put(&dev, &blob_of_plain(3 * MIB, 40)).await.status, 201);
    // Every put mints a fresh pass: the budget is the device's, never the pass's.
    let r = n.put(&dev, &blob_of_plain(3 * MIB, 41)).await;
    assert_eq!((r.status, r.error().as_str()), (429, "daily_bytes"));
    // The refused put still counted as a write: two more fit in the day's four.
    for i in 0..2 {
        assert_eq!(n.put(&dev, &blob_of_plain(10, 42 + i)).await.status, 201);
    }
    let r = n.put(&dev, &blob_of_plain(10, 46)).await;
    assert_eq!((r.status, r.error().as_str()), (429, "daily_writes"));
    // The next node-UTC day starts fresh.
    n.set_now(T0 + 86_400);
    assert_eq!(n.put(&dev, &blob_of_plain(3 * MIB, 47)).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_puppets_share_their_vouchers_daily_limit() {
    let mut cfg = budget_cfg("puppets");
    cfg.budgets.scope_writes = 100;
    cfg.budgets.scope_bytes = 100 * MIB;
    let n = TestNode::start(cfg).await;
    // device(1) (vouched by the root) vouches puppets 60..=62; they share device(1)'s lineage.
    let mut r = owner_roster();
    vouch_all(&mut r, &device(1), 60..=62);
    assert_eq!(n.push(&device(1), &r).await.status, 200);
    let mut ok = 0;
    for (i, d) in [1u8, 60, 61, 62, 60, 61, 62].iter().enumerate() {
        if n.put(&device(*d), &blob_of_plain(10, 100 + i as u8)).await.status == 201 {
            ok += 1;
        }
    }
    assert_eq!(ok, 6, "the lineage allows 6 writes a day across the voucher and its puppets");
    // A device of another lineage is unaffected.
    assert_eq!(n.put(&device(2), &blob_of_plain(10, 120)).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_puppets_share_the_scope_daily_limit() {
    let n = TestNode::start(budget_cfg("scope")).await;
    let mut ok = 0;
    for d in 1..=12u8 {
        if n.put(&device(d), &blob_of_plain(10, 130 + d)).await.status == 201 {
            ok += 1;
        }
    }
    assert_eq!(ok, 9, "the scope allows 9 writes a day across every device");
    let r = n.put(&device(20), &blob_of_plain(10, 200)).await;
    assert_eq!((r.status, r.error().as_str()), (429, "daily_writes"));
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_a_reput_never_takes_over_a_blob() {
    let n = TestNode::start(config("reput")).await;
    let (a, b) = (device(1), device(2));
    let x = blob_of_plain(MIB, 50);
    assert_eq!(n.put(&a, &x).await.status, 201);
    n.fresh_status();
    let used = status_used(&n.get("/status", &[]).await);
    assert_eq!(n.put(&b, &x).await.status, 200);
    // b deleting removes only b; a's upload stands, bytes unchanged.
    let path = format!("/b/{}", x.id);
    let r = n.req("DELETE", &path, &n.signed(&b, &n.pass(&b), "DELETE", &path, 0), b"").await;
    assert_eq!(r.json()["deleted"], false);
    assert_eq!(n.get(&path, &[]).await.body, x.body);
    n.fresh_status();
    assert_eq!(status_used(&n.get("/status", &[]).await), used);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_a_device_deletes_only_its_own_uploads() {
    let n = TestNode::start(config("owndel")).await;
    let x = blob_of_plain(MIB, 51);
    assert_eq!(n.put(&device(1), &x).await.status, 201);
    let path = format!("/b/{}", x.id);
    for d in [device(2), kp(3), master()] {
        let r = n.req("DELETE", &path, &n.signed(&d, &n.pass(&d), "DELETE", &path, 0), b"").await;
        assert!(r.status == 403, "{}", r.error());
    }
    assert_eq!(n.get(&path, &[]).await.status, 200);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pre_auth_refusals_from_one_address_are_bounded() {
    let mut cfg = config("preauth");
    cfg.conns_per_ip = Some(64);
    let n = TestNode::start(cfg).await;
    let path = format!("/b/{}", "0".repeat(64));
    for _ in 0..crate::limits::PREAUTH_PER_HOUR {
        let h = n.signed(&kp(200), &n.pass(&kp(200)), "DELETE", &path, 0);
        assert_eq!(n.req("DELETE", &path, &h, b"").await.error(), "not_counted");
    }
    // The share is spent: even a valid request from it is refused before any work, in words
    // that tell an hour's wait from the roster bucket's ten seconds.
    let h = n.signed(&device(1), &n.pass(&device(1)), "DELETE", &path, 0);
    assert_eq!(n.req("DELETE", &path, &h, b"").await.error(), "too_many_refused");
    let push = n.push(&device(1), &owner_roster()).await;
    assert_eq!((push.status, push.error().as_str()), (429, "too_many_refused"));
    assert_eq!(n.get(&path, &[]).await.status, 404, "reads are never refused for it");
    n.set_now(n.now() + 3600);
    let h = n.signed(&device(1), &n.pass(&device(1)), "DELETE", &path, 0);
    assert_eq!(n.req("DELETE", &path, &h, b"").await.status, 404);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_claim_two_racing_claims_take_the_node_once_and_it_survives_a_restart() {
    let cfg = config("revclaim");
    let n = TestNode::start_unclaimed(cfg.clone()).await;
    let roster = owner_roster();
    let token = n.mint_token().await;
    let (d3, d1) = (kp(3), device(1));
    let (a, b) = tokio::join!(n.claim(&d3, &token, &roster), n.claim(&d1, &token, &roster));
    let codes = [a.status, b.status];
    assert_eq!(codes.iter().filter(|c| **c == 200).count(), 1, "{codes:?} {} {}", a.error(), b.error());
    n.stop().await;
    let n = TestNode::start_unclaimed(cfg).await;
    assert_eq!(n.claim(&device(2), &token, &roster).await.error(), "claimed");
    assert_eq!(n.put(&device(1), &blob_of_plain(10, 2)).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_claim_a_token_reminted_before_the_reload_is_void_at_once() {
    let n = TestNode::start_unclaimed(config("revclaim2")).await;
    let roster = owner_roster();
    let t1 = n.mint_token().await;
    {
        let store = n.node.store.lock().unwrap();
        crate::mint_setup_token(&store, &n.node_key()).unwrap();
    }
    let r = n.claim(&kp(3), &t1, &roster).await;
    assert_eq!(r.status, 503, "an old token after a re-mint is never a claim: {}", r.error());
    assert_eq!(r.error(), "retry");
    n.stop().await;
}
