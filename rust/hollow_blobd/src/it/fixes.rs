//! The S2 review fix round over HTTP: what a stranger can make the node hold, the
//! signed multipart size, re-PUTs of a blob that left, devices removed mid-stream,
//! the authority saved under one lock, and HEAD signed as HEAD.

use super::*;
use crate::identity::roster::sign_removal;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Opens a signed PUT of `b` by `dev` and sends the head plus `first` body bytes.
async fn open_put(n: &TestNode, dev: &NativeKeypair, b: &Blob, first: usize) -> tokio::net::TcpStream {
    let path = format!("/b/{}", b.id);
    let mut h = n.signed(dev, &n.pass(dev), "PUT", &path, b.body.len() as u64);
    h.push(("Hbp-Index".into(), b.index_b64()));
    h.push(("Content-Length".into(), b.body.len().to_string()));
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let mut head = format!("PUT {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    for (k, v) in &h {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(&b.body[..first]).await.unwrap();
    s
}

async fn finish(mut s: tokio::net::TcpStream, rest: &[u8]) -> Resp {
    let _ = s.write_all(rest).await;
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf).await;
    parse_response(&buf, false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reput_of_a_blob_that_left_answers_gone_and_a_retry_stores_it() {
    let n = TestNode::start(config("gone")).await;
    let b = blob_of_plain(2 * MIB, 3);
    assert_eq!(n.put(&device(1), &b).await.status, 201);
    let s = open_put(&n, &device(2), &b, MIB as usize).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let path = format!("/b/{}", b.id);
    let d = n.req("DELETE", &path, &n.signed(&device(1), &n.pass(&device(1)), "DELETE", &path, 0), b"").await;
    assert_eq!(d.json()["deleted"], serde_json::json!(true));
    let r = finish(s, &b.body[MIB as usize..]).await;
    assert_eq!((r.status, r.error().as_str()), (409, "gone"));
    assert_eq!(n.put(&device(2), &b).await.status, 201, "a retry is a fresh upload");
    assert_eq!(n.get(&path, &[]).await.body, b.body);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_multipart_size_is_signed() {
    let n = TestNode::start(config("mpsize")).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(20 * MIB + 5000, 4);
    // Signed for one size, sent with another (same chunk count): the signature breaks.
    let signed = format!("/m/{}?size={}", b.id, b.body.len());
    let sent = format!("/m/{}?size={}", b.id, b.body.len() - 4000);
    let h = n.signed(&dev, &pass, "POST", &signed, b.index.len() as u64);
    let r = n.req("POST", &sent, &h, &b.index).await;
    assert_eq!((r.status, r.error().as_str()), (401, "bad_signature"));
    // A size header, signed or not, is refused; so is a query that is not exactly size=N.
    let mut h = n.signed(&dev, &pass, "POST", &signed, b.index.len() as u64);
    h.push(("Hbp-Size".into(), b.body.len().to_string()));
    assert_eq!(n.req("POST", &signed, &h, &b.index).await.error(), "size");
    for q in ["", "?size=01", "?size=", "?size=5&x=1", "?n=5"] {
        let p = format!("/m/{}{q}", b.id);
        let h = n.signed(&dev, &pass, "POST", &p, b.index.len() as u64);
        assert_eq!(n.req("POST", &p, &h, &b.index).await.error(), "size", "{q}");
    }
    n.fresh_status();
    assert_eq!(n.get("/status", &[]).await.json()["reserved_bytes"], 0, "nothing reserved by a refused start");
    let h = n.signed(&dev, &pass, "POST", &signed, b.index.len() as u64);
    let r = n.req("POST", &signed, &h, &b.index).await;
    assert_eq!(r.status, 201, "{}", r.error());
    assert_eq!(r.json()["parts"], 2);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_removed_while_its_body_streams_commits_nothing() {
    let n = TestNode::start(config("midstream")).await;
    let thief = device(5);
    let removal = || {
        let mut r = owner_roster();
        let base = r.base();
        r.add_removal(sign_removal(&kp(3), &master().peer_id(), &base, &thief.peer_id(), &[]));
        r
    };
    // A fresh upload, and a re-upload that would join a held blob's set.
    let fresh = blob_of_plain(2 * MIB, 20);
    let held = blob_of_plain(2 * MIB, 21);
    assert_eq!(n.put(&device(1), &held).await.status, 201);
    let a = open_put(&n, &thief, &fresh, MIB as usize).await;
    let b = open_put(&n, &thief, &held, MIB as usize).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(n.push(&kp(3), &removal()).await.status, 200);
    let ra = finish(a, &fresh.body[MIB as usize..]).await;
    let rb = finish(b, &held.body[MIB as usize..]).await;
    assert_eq!((ra.status, ra.error().as_str()), (403, "not_counted"));
    assert_eq!((rb.status, rb.error().as_str()), (403, "not_counted"));
    assert_eq!(n.get(&format!("/b/{}", fresh.id), &[]).await.status, 404);
    // The thief never joined the held blob's set: it cannot delete it later either way,
    // and the bytes stay device(1)'s.
    let still = n.node.store.lock().unwrap().is_uploader(&crate::blobfmt::BlobId::parse(&held.id).unwrap(), &crate::crypto::safety_number::pubkey_from_peer_id(&thief.peer_id()).unwrap()).unwrap();
    assert!(!still);
    n.fresh_status();
    assert_eq!(n.get("/status", &[]).await.json()["reserved_bytes"], 0);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_part_from_a_device_removed_mid_stream_is_not_counted() {
    let mut cfg = config("midpart");
    cfg.quota_bytes = 128 * MIB;
    let n = TestNode::start(cfg).await;
    let thief = device(6);
    let b = blob_of_plain(20 * MIB, 22);
    let path = format!("/m/{}?size={}", b.id, b.body.len());
    let r = n.req("POST", &path, &n.signed(&thief, &n.pass(&thief), "POST", &path, b.index.len() as u64), &b.index).await;
    let up = r.json()["upload"].as_str().unwrap().to_string();
    let part0 = &b.body[..crate::http::PART_SIZE as usize];
    let ppath = format!("/m/{}/{up}/0", b.id);
    let h = n.signed(&thief, &n.pass(&thief), "PUT", &ppath, part0.len() as u64);
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let mut head = format!("PUT {ppath} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", part0.len());
    for (k, v) in &h {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(&part0[..MIB as usize]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut r = owner_roster();
    let base = r.base();
    r.add_removal(sign_removal(&kp(3), &master().peer_id(), &base, &thief.peer_id(), &[]));
    assert_eq!(n.push(&kp(3), &r).await.status, 200);
    let r = finish(s, &part0[MIB as usize..]).await;
    assert_eq!((r.status, r.error().as_str()), (403, "not_counted"));
    let upload: [u8; 16] = hex::decode(&up).unwrap().try_into().unwrap();
    let res = n.node.store.lock().unwrap().reservation(&upload).unwrap().unwrap();
    assert_eq!(res.parts[0], 0, "the part does not count as received");
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn upload_slots_are_capped_per_lineage() {
    let mut cfg = config("lineslots");
    cfg.quota_bytes = 512 * MIB;
    let n = TestNode::start(cfg).await;
    // device(1) (vouched by the root) vouches puppets 60..=63: one lineage.
    let mut r = owner_roster();
    vouch_all(&mut r, &device(1), 60..=63);
    assert_eq!(n.push(&device(1), &r).await.status, 200);
    let mut open = Vec::new();
    for (i, d) in [60u8, 60, 60, 60, 61, 61, 61, 61].iter().enumerate() {
        open.push(open_put(&n, &device(*d), &blob_of_plain(2 * MIB, 140 + i as u8), 1000).await);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let r = n.put(&device(62), &blob_of_plain(10, 160)).await;
    assert_eq!((r.status, r.error().as_str()), (429, "too_many_uploads"), "a ninth body of one lineage waits");
    assert_eq!(n.put(&device(2), &blob_of_plain(10, 161)).await.status, 201, "another lineage is unaffected");
    drop(open);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(n.put(&device(62), &blob_of_plain(10, 162)).await.status, 201, "freed with the bodies");
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_counted_push_with_a_bad_signature_is_refused_before_its_body() {
    let n = TestNode::start(config("prebody")).await;
    let body = serde_json::to_vec(&owner_roster()).unwrap();
    let mut h = n.signed_body(&device(1), &n.pass(&device(1)), "POST", "/admin/roster", &body);
    for (k, v) in h.iter_mut() {
        if k == "Hbp-Sig" {
            *v = "00".repeat(64);
        }
    }
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let mut head = format!("POST /admin/roster HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in &h {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await.expect("answered before the body");
    assert_eq!(parse_response(&buf, false).error(), "bad_signature");
    // A push with no body binding at all is refused before its body too.
    let mut h = n.signed_body(&device(1), &n.pass(&device(1)), "POST", "/admin/roster", &body);
    h.retain(|(k, _)| k != "Hbp-Body");
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let mut head = format!("POST /admin/roster HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in &h {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await.expect("answered before the body");
    assert_eq!(parse_response(&buf, false).error(), "body_hash");
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn head_on_the_roster_is_signed_as_head() {
    let n = TestNode::start(config("headroster")).await;
    let dev = device(1);
    let as_get = n.signed(&dev, &n.pass(&dev), "GET", "/admin/roster", 0);
    let r = n.req("HEAD", "/admin/roster", &as_get, b"").await;
    assert_eq!(r.status, 401, "a GET signature does not serve a HEAD");
    let as_head = n.signed(&dev, &n.pass(&dev), "HEAD", "/admin/roster", 0);
    let r = n.req("HEAD", "/admin/roster", &as_head, b"").await;
    assert_eq!(r.status, 200);
    assert!(r.h("hbp-roster").is_some());
    n.stop().await;
}

/// The operator's CLI (another process, its own connection to the index) writes
/// while a push is between its judgement and its save: the CLI's change stands, the
/// push is not made, and the live authority is the saved one.
// Holding the index lock is the point: it parks the push between its judgement and its save.
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_write_during_a_push_wins_and_live_equals_saved() {
    use crate::node::hbp_auth::WriteAuthority;
    let cfg = config("clirace");
    let n = TestNode::start(cfg.clone()).await;
    let mut r = owner_roster();
    let base = r.base();
    r.add_removal(sign_removal(&kp(3), &master().peer_id(), &base, &device(7).peer_id(), &[]));
    let body = serde_json::to_vec(&r).unwrap();
    let h = n.signed_body(&kp(3), &n.pass(&kp(3)), "POST", "/admin/roster", &body);
    let guard = n.node.store.lock().unwrap();
    let addr = n.addr;
    let push = tokio::spawn(async move { raw(addr, "POST", "/admin/roster", &h, &body, true).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The CLI, as its own process would: its own store on the same data directory.
    let cli = crate::store::Store::open(&cfg.data, cfg.quota_bytes).unwrap();
    crate::release_owner(&cli, &n.node_key()).unwrap();
    drop(guard);
    let p = push.await.unwrap();
    assert_eq!((p.status, p.error().as_str()), (503, "retry"));
    assert_eq!(n.node.authority().scope(), None, "the release stands in RAM");
    let disk = n.node.store.lock().unwrap().kv_get("authority").unwrap().unwrap();
    let live = crate::node::hbp_auth::RosterAuthority::new(n.node_key(), Some(&disk));
    assert_eq!(live.scope(), None, "and on disk");
    assert_eq!(*n.node.authority_saved.lock().await, disk);
    n.stop().await;
}

#[test]
fn the_cli_waits_for_the_authority_lock() {
    let root = test_root("flock");
    let store = crate::store::Store::open(&root, 64 * MIB).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let holder = {
        let root = root.clone();
        std::thread::spawn(move || {
            crate::with_authority_lock(&root, || {
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(400));
                Ok(std::time::Instant::now())
            })
            .unwrap()
        })
    };
    rx.recv().unwrap();
    crate::mint_setup_token(&store, &[7; 32]).unwrap();
    let after = std::time::Instant::now();
    let released = holder.join().unwrap();
    assert!(after >= released, "the CLI's read-modify-write ran inside another holder's lock");
}

/// An HTTP/2 connection that opens no stream, an HTTP/1 connection between requests,
/// and a connection past its age are all closed; a slow body in flight is not idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_and_old_connections_close_and_busy_ones_stay() {
    let mut cfg = config("connidle");
    cfg.conn_idle = Duration::from_secs(2);
    cfg.conn_max_age = Duration::from_secs(6);
    let n = TestNode::start(cfg).await;
    // h2 with prior knowledge, answering pings, no stream.
    let mut h2 = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    h2.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await.unwrap();
    h2.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).await.unwrap();
    let h2_task = tokio::spawn(async move {
        // Answer SETTINGS and PING like any h2 stack; a GOAWAY or the close ends it.
        let started = std::time::Instant::now();
        let mut settings = std::collections::BTreeMap::new();
        loop {
            let mut hd = [0u8; 9];
            if h2.read_exact(&mut hd).await.is_err() {
                return (started.elapsed(), settings);
            }
            let len = u32::from_be_bytes([0, hd[0], hd[1], hd[2]]) as usize;
            let mut p = vec![0u8; len];
            if h2.read_exact(&mut p).await.is_err() {
                return (started.elapsed(), settings);
            }
            match (hd[3], hd[4] & 1) {
                (4, 0) => {
                    for kv in p.as_chunks::<6>().0 {
                        settings.insert(u16::from_be_bytes([kv[0], kv[1]]), u32::from_be_bytes([kv[2], kv[3], kv[4], kv[5]]));
                    }
                    let _ = h2.write_all(&[0, 0, 0, 4, 1, 0, 0, 0, 0]).await;
                }
                (6, 0) => {
                    let mut f = vec![0, 0, 8, 6, 1, 0, 0, 0, 0];
                    f.extend_from_slice(&p);
                    let _ = h2.write_all(&f).await;
                }
                (7, _) => return (started.elapsed(), settings),
                _ => {}
            }
        }
    });
    // A slow upload: one byte a second, longer than the idle limit, shorter than the age.
    let b = blob_of_plain(100, 30);
    let mut slow = open_put(&n, &device(1), &b, 0).await;
    let body = b.body.clone();
    let slow_task = tokio::spawn(async move {
        let (head, rest) = body.split_at(4);
        for byte in head {
            slow.write_all(&[*byte]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(900)).await;
        }
        finish(slow, rest).await
    });
    let (closed_after, settings) = tokio::time::timeout(Duration::from_secs(10), h2_task).await.expect("idle h2 closed").unwrap();
    assert!(closed_after < Duration::from_secs(5), "{closed_after:?}");
    // What one connection may park: 16 streams, 256 KiB windows (SETTINGS 0x3, 0x4).
    assert_eq!(settings.get(&3), Some(&16));
    assert_eq!(settings.get(&4), Some(&(256 * 1024)));
    let r = slow_task.await.unwrap();
    assert_eq!(r.status, 201, "a body in flight is never idle: {}", r.error());
    // Keep-alive GETs every second: never idle, closed at its age.
    let mut ka = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let started = std::time::Instant::now();
    let mut answers = 0;
    let mut buf = vec![0u8; 65536];
    loop {
        if ka.write_all(b"GET /status HTTP/1.1\r\nHost: x\r\n\r\n").await.is_err() {
            break;
        }
        match tokio::time::timeout(Duration::from_secs(3), ka.read(&mut buf)).await {
            Ok(Ok(k)) if k > 0 => answers += 1,
            _ => break,
        }
        if started.elapsed() > Duration::from_secs(12) {
            panic!("an old connection was never closed");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(answers >= 4 && started.elapsed() >= Duration::from_secs(5), "{answers} answers in {:?}", started.elapsed());
    n.stop().await;
}

#[test]
fn a_body_has_at_most_the_rate_floor_s_time() {
    // 512 kbit/s: a whole single PUT gets under half an hour, a part about five minutes.
    let single = crate::http::body_budget(crate::http::SINGLE_PUT_MAX, crate::http::BODY_IDLE);
    let part = crate::http::body_budget(crate::http::PART_SIZE, crate::http::BODY_IDLE);
    assert!(single <= Duration::from_secs(27 * 60), "{single:?}");
    assert!(part <= Duration::from_secs(6 * 60), "{part:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bytes_a_crash_left_outside_the_index_are_removed_when_the_node_starts() {
    let cfg = config("startsweep");
    let n = TestNode::start(cfg.clone()).await;
    let kept = blob_of_plain(MIB, 90);
    assert_eq!(n.put(&device(1), &kept).await.status, 201);
    n.stop().await;
    // Renamed into place, then the crash before the row.
    let orphan = crate::store::blob_path(&cfg.data, &crate::blobfmt::BlobId::parse(&blob_of_plain(MIB, 91).id).unwrap());
    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, vec![1u8; 4096]).unwrap();
    let n = TestNode::start_unclaimed(cfg).await;
    assert!(!orphan.exists(), "swept at start, not a week later");
    assert_eq!(n.get(&format!("/b/{}", kept.id), &[]).await.body, kept.body);
    n.stop().await;
}
