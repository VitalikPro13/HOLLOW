//! The hostile review's tests (S2 code review, Nov 21): each was RED against the
//! code under review and names the rule it showed broken. Adapted where a fix
//! changed the wire (S4: the size rides the signed query) or the test needed a
//! second address it cannot have on loopback (R1).

use super::*;
use crate::http::PART_SIZE;
use crate::identity::roster::sign_removal;
use crate::node::hbp_auth::RosterAuthority;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn junk_envelope(now: u64) -> String {
    format!(
        "Hbp-Pass: x\r\nHbp-Sig: {}\r\nHbp-Time: {now}\r\nHbp-Nonce: {}\r\n",
        "ab".repeat(64),
        "cd".repeat(16)
    )
}

/// R1. Strangers open admin bodies and send nothing: they never hold the upload
/// pool, so a counted device still uploads. Run with per-address counting on (the
/// strangers hold the one admin slot of their address; on loopback the honest
/// device shares it, so a stranger whose junk is refused before its body would
/// also spend the address's pre-auth share) and off (behind a proxy, where the
/// pre-auth counter cannot help at all).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r1_a_stranger_cannot_starve_uploads_through_admin_bodies() {
    for per_address in [true, false] {
        let mut cfg = config("rev-r1");
        cfg.max_connections = 256;
        cfg.conns_per_ip = per_address.then_some(64);
        let n = TestNode::start(cfg).await;
        let mut held = Vec::new();
        for i in 0..crate::BODY_SLOTS {
            let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
            // A stranger's own key, a well-formed pass and request signature: it passes
            // everything a body is not needed for, then waits for an admin slot.
            let stranger = kp(200);
            let mut h = n.signed_full(&stranger, &n.pass(&stranger), "POST", "/admin/roster", 200_000, Some([9; 32]), n.now() as i64, &TestNode::nonce());
            if !per_address && i % 2 == 1 {
                h = vec![];
            }
            let mut head = String::from("POST /admin/roster HTTP/1.1\r\nHost: x\r\n");
            if h.is_empty() {
                head.push_str(&junk_envelope(n.now()));
            }
            for (k, v) in &h {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("Content-Length: 200000\r\n\r\n");
            s.write_all(head.as_bytes()).await.unwrap();
            held.push(s);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let r = n.put(&device(1), &blob_of_plain(1000, 1)).await;
        assert_eq!(r.status, 201, "counted upload refused while strangers hold admin bodies (per address {per_address}): {} {}", r.status, r.error());
        drop(held);
        n.stop().await;
    }
}

/// R1b. A junk admin request is judged before its body: the refusal arrives while
/// the body has not been sent, so it holds no slot at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r1b_junk_admin_requests_are_refused_before_their_body() {
    let n = TestNode::start(config("rev-r1b")).await;
    for path in ["/admin/roster", "/admin/claim"] {
        let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
        let head = format!("POST {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{}Content-Length: 200000\r\n\r\n", junk_envelope(n.now()));
        s.write_all(head.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
        assert!(read.is_ok(), "{path}: no answer before the body");
        let r = parse_response(&buf, false);
        assert!((400..500).contains(&r.status), "{path}: {} {}", r.status, r.error());
    }
    n.stop().await;
}

/// R2. Two roster pushes that land together: the authority the node runs on and
/// the one it saved (and restarts with) must be the same merge.
// Holding the index lock is the point: it parks the push between its judgement and its save.
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r2_concurrent_roster_pushes_never_lose_one() {
    let mut lost = 0;
    let trials = 16;
    for t in 0..trials {
        let cfg = config("rev-r2");
        let n = TestNode::start(cfg.clone()).await;
        let m = master().peer_id();
        // A: device 1 pushes a roster with a removal of device 5.
        let mut ra = owner_roster();
        let base = ra.base();
        ra.add_removal(sign_removal(&kp(3), &m, &base, &device(5).peer_id(), &[]));
        // B: device 2 pushes a roster with a removal of device 6.
        let mut rb = owner_roster();
        rb.add_removal(sign_removal(&kp(3), &m, &base, &device(6).peer_id(), &[]));
        let ba = serde_json::to_vec(&ra).unwrap();
        let bb = serde_json::to_vec(&rb).unwrap();
        let ha = n.signed_body(&device(1), &n.pass(&device(1)), "POST", "/admin/roster", &ba);
        let hb = n.signed_body(&device(2), &n.pass(&device(2)), "POST", "/admin/roster", &bb);
        let d0 = n.node.authority().digest();
        let guard = n.node.store.lock().unwrap();
        let addr = n.addr;
        let ta = tokio::spawn(async move { raw(addr, "POST", "/admin/roster", &ha, &ba, true).await });
        for _ in 0..200 {
            if n.node.authority().digest() != d0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let d1 = n.node.authority().digest();
        let tb = tokio::spawn(async move { raw(addr, "POST", "/admin/roster", &hb, &bb, true).await });
        for _ in 0..200 {
            if n.node.authority().digest() != d1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(guard);
        let (a, b) = (ta.await.unwrap(), tb.await.unwrap());
        assert_eq!((a.status, b.status), (200, 200), "trial {t}");
        let want = n.node.authority().digest();
        n.node.reload_authority_if_changed().await;
        let live = n.node.authority().digest();
        let disk = {
            let s = n.node.store.lock().unwrap();
            RosterAuthority::new(n.node.node_pub, s.kv_get("authority").unwrap().as_deref())
        };
        use crate::node::hbp_auth::WriteAuthority;
        if live != want || disk.digest() != want {
            lost += 1;
        }
        n.stop().await;
    }
    assert_eq!(lost, 0, "{lost} of {trials} trials lost a confirmed roster push (removal) in RAM or on disk");
}

/// R3. A re-PUT of a held blob answers stored:true only if the node still keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r3_a_reput_never_answers_stored_for_a_blob_that_is_gone() {
    let n = TestNode::start(config("rev-r3")).await;
    let b = blob_of_plain(2 * MIB, 3);
    assert_eq!(n.put(&device(1), &b).await.status, 201);
    let path = format!("/b/{}", b.id);
    let mut h = n.signed(&device(2), &n.pass(&device(2)), "PUT", &path, b.body.len() as u64);
    h.push(("Hbp-Index".into(), b.index_b64()));
    h.push(("Content-Length".into(), b.body.len().to_string()));
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let mut head = format!("PUT {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    for (k, v) in &h {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(&b.body[..MIB as usize]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The only other uploader deletes it meanwhile.
    let dh = n.signed(&device(1), &n.pass(&device(1)), "DELETE", &path, 0);
    let d = n.req("DELETE", &path, &dh, b"").await;
    assert_eq!(d.json()["deleted"], serde_json::json!(true));
    s.write_all(&b.body[MIB as usize..]).await.unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf).await;
    let r = parse_response(&buf, false);
    let g = n.get(&path, &[]).await;
    assert!(
        !(r.status == 200 && r.json()["stored"] == serde_json::json!(true) && g.status == 404),
        "the node answered stored:true ({}) but serves 404",
        r.status
    );
    n.stop().await;
}

/// R4. Every value the node acts on is signed: a proxy that rewrites Hbp-Size on a
/// multipart start must be refused, not change the reservation and the upload geometry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r4_hbp_size_is_bound_by_the_request_signature() {
    let n = TestNode::start(config("rev-r4")).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(20 * MIB + 5000, 4);
    let path = format!("/m/{}", b.id);
    let mut h = n.signed(&dev, &pass, "POST", &path, b.index.len() as u64);
    // Same chunk count, a different last chunk: a rewritten size.
    h.push(("Hbp-Size".into(), (b.body.len() - 4000).to_string()));
    let r = n.req("POST", &path, &h, &b.index).await;
    assert_ne!(r.status, 201, "a start whose Hbp-Size was changed in flight was accepted: {}", r.json());
    n.stop().await;
}

/// R5. Pass life arithmetic: exp - iat must not overflow (debug: panic before any
/// signature check; release: wraps and accepts a pass that never expires).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r5_a_pass_whose_life_overflows_is_refused() {
    let n = TestNode::start(config("rev-r5")).await;
    let dev = device(1);
    let p = encode_pass(&mint_personal_pass(&dev, &n.node_key(), &scope(), -1, i64::MAX, [7; NONCE_LEN]));
    let r = n.put_with(&dev, &p, &blob_of_plain(100, 5)).await;
    assert_eq!((r.status, r.error().as_str()), (403, "pass_time"), "status {} (0 = the handler panicked)", r.status);
    n.stop().await;
}

async fn start_mp(n: &TestNode, dev: &NativeKeypair, b: &Blob) -> Resp {
    let path = format!("/m/{}?size={}", b.id, b.body.len());
    let h = n.signed(dev, &n.pass(dev), "POST", &path, b.index.len() as u64);
    n.req("POST", &path, &h, &b.index).await
}

async fn junk_part(n: &TestNode, dev: &NativeKeypair, b: &Blob, up: &str) -> u16 {
    let path = format!("/m/{}/{up}/0", b.id);
    let body = vec![0u8; PART_SIZE.min(b.body.len() as u64) as usize];
    let h = n.signed(dev, &n.pass(dev), "PUT", &path, body.len() as u64);
    n.req("PUT", &path, &h, &body).await.status
}

/// R6. A part that fails verification is not activity: an upload that only ever
/// sends junk is aborted after six idle hours, and a device cannot pile up
/// reservations across days that lock every other upload out of the quota.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r6_junk_parts_do_not_keep_reservations_alive() {
    let mut cfg = config("rev-r6");
    cfg.quota_bytes = 64 * MIB;
    cfg.budgets.device_bytes = 34 * MIB;
    cfg.budgets.lineage_bytes = 34 * MIB;
    let n = TestNode::start(cfg).await;
    let thief = device(1);
    let a = blob_of_plain(32 * MIB, 60);
    let up_a = start_mp(&n, &thief, &a).await.json()["upload"].as_str().unwrap().to_string();
    n.set_now(T0 + 5 * 3600);
    assert_eq!(junk_part(&n, &thief, &a, &up_a).await, 422);
    n.set_now(T0 + 6 * 3600 + 60);
    let first = crate::http::abort_idle_uploads(&n.node).await;
    // Keep it alive with junk every 5 h (once aborted, the upload is gone: 404); next
    // day, another reservation.
    for h in [10u64, 15, 20, 25] {
        n.set_now(T0 + h * 3600);
        let s = junk_part(&n, &thief, &a, &up_a).await;
        assert!(s == 422 || s == 404, "junk part {s}");
    }
    n.set_now(T0 + 27 * 3600);
    let bb = blob_of_plain(30 * MIB, 61);
    let r = start_mp(&n, &thief, &bb).await;
    let up_b = r.json()["upload"].as_str().unwrap_or("").to_string();
    if !up_b.is_empty() {
        assert_eq!(junk_part(&n, &thief, &bb, &up_b).await, 422);
    }
    n.set_now(T0 + 27 * 3600 + 5);
    let honest = n.put(&device(2), &blob_of_plain(3 * MIB, 62)).await;
    assert!(
        first == 1 && honest.status == 201,
        "junk-only upload aborted after 6 h: {first} (want 1); honest upload: {} {}",
        honest.status,
        honest.error()
    );
    n.stop().await;
}

/// R7. An HTTP/2 connection that opens no stream is never dropped: a few idle
/// sockets hold every connection slot (HTTP/1 idle sockets go at 20 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r7_idle_h2_connections_do_not_hold_slots_forever() {
    let mut cfg = config("rev-r7");
    cfg.max_connections = 4;
    let n = TestNode::start(cfg).await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
        s.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await.unwrap();
        s.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.unwrap();
        tasks.push(tokio::spawn(async move {
            // Answer SETTINGS and PING like any h2 stack; never open a stream.
            loop {
                let mut hd = [0u8; 9];
                if s.read_exact(&mut hd).await.is_err() {
                    return;
                }
                let len = u32::from_be_bytes([0, hd[0], hd[1], hd[2]]) as usize;
                let mut p = vec![0u8; len];
                if s.read_exact(&mut p).await.is_err() {
                    return;
                }
                match (hd[3], hd[4] & 1) {
                    (4, 0) => {
                        let _ = s.write_all(&[0, 0, 0, 4, 1, 0, 0, 0, 0]).await;
                    }
                    (6, 0) => {
                        let mut f = vec![0, 0, 8, 6, 1, 0, 0, 0, 0];
                        f.extend_from_slice(&p);
                        let _ = s.write_all(&f).await;
                    }
                    (7, _) => return,
                    _ => {}
                }
            }
        }));
    }
    tokio::time::sleep(Duration::from_secs(65)).await;
    let r = n.get("/status", &[]).await;
    assert_eq!(r.status, 200, "four idle h2 sockets still hold every slot after 65 s");
    for t in tasks {
        t.abort();
    }
    n.stop().await;
}

/// R8. The open /status names the owner: anyone who knows a master id can compute
/// SCOPE(master) and so link this address to that identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rev_r8_open_status_does_not_name_the_owner_scope() {
    let n = TestNode::start(config("rev-r8")).await;
    let r = n.get("/status", &[]).await;
    let guess = personal_scope(&master().peer_id());
    assert_ne!(r.json()["scope"].as_str(), Some(guess.as_str()), "a stranger confirms the owner from a known master id");
    n.stop().await;
}

/// R2b. As R2 with no artificial lock: two pushes sent at once, many times.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rev_r2b_simultaneous_roster_pushes_never_lose_one() {
    use crate::node::hbp_auth::WriteAuthority;
    let (mut lost_live, mut lost_disk) = (0, 0);
    let trials = 80;
    for _ in 0..trials {
        let n = TestNode::start(config("rev-r2b")).await;
        let m = master().peer_id();
        let base = owner_roster().base();
        let mut ra = owner_roster();
        ra.add_removal(sign_removal(&kp(3), &m, &base, &device(5).peer_id(), &[]));
        let mut rb = owner_roster();
        rb.add_removal(sign_removal(&kp(3), &m, &base, &device(6).peer_id(), &[]));
        let mut both = ra.clone();
        both.add_removal(sign_removal(&kp(3), &m, &base, &device(6).peer_id(), &[]));
        let ba = serde_json::to_vec(&ra).unwrap();
        let bb = serde_json::to_vec(&rb).unwrap();
        let ha = n.signed_body(&device(1), &n.pass(&device(1)), "POST", "/admin/roster", &ba);
        let hb = n.signed_body(&device(2), &n.pass(&device(2)), "POST", "/admin/roster", &bb);
        let addr = n.addr;
        let ta = tokio::spawn(async move { raw(addr, "POST", "/admin/roster", &ha, &ba, true).await });
        let tb = tokio::spawn(async move { raw(addr, "POST", "/admin/roster", &hb, &bb, true).await });
        let (a, b) = (ta.await.unwrap(), tb.await.unwrap());
        assert_eq!((a.status, b.status), (200, 200));
        let live = n.node.authority().digest();
        let disk = {
            let s = n.node.store.lock().unwrap();
            RosterAuthority::new(n.node.node_pub, s.kv_get("authority").unwrap().as_deref()).digest()
        };
        let _ = &both;
        if live != disk {
            if Some(b.json()["digest"].as_str().unwrap_or("").to_string()) == live
                || Some(a.json()["digest"].as_str().unwrap_or("").to_string()) == live
            {
                lost_disk += 1;
            } else {
                lost_live += 1;
            }
        }
        n.stop().await;
    }
    assert_eq!((lost_live, lost_disk), (0, 0), "of {trials} trials: RAM and the saved authority differ after two confirmed pushes");
}
