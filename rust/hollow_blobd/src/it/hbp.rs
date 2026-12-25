//! HBP against a live, claimed node on a loopback port.

use super::*;
use crate::http::{PART_SIZE, abort_idle_uploads, db, reserve};
use crate::store::{Ask, Kind, SINGLE_LIFE_S, Store, UPLOADER_COST};

fn status_numbers(r: &Resp) -> (u64, u64, u64) {
    let j = r.json();
    (j["used_bytes"].as_u64().unwrap(), j["reserved_bytes"].as_u64().unwrap(), j["evicted_count"].as_u64().unwrap())
}

async fn used_now(n: &TestNode) -> u64 {
    n.fresh_status();
    status_numbers(&n.get("/status", &[]).await).0
}

fn tmp_files(n: &TestNode) -> usize {
    std::fs::read_dir(n.node.root.join("tmp")).unwrap().count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_put_blob_reads_back_whole_and_by_range() {
    let n = TestNode::start(config("roundtrip")).await;
    let b = blob_of_plain(3 * MIB + 5, 1);
    let r = n.put(&device(1), &b).await;
    assert_eq!(r.status, 201, "{:?}", r.error());
    assert_eq!(r.h("cache-control"), Some("private, no-store"));

    let g = n.get(&format!("/b/{}", b.id), &[]).await;
    assert_eq!(g.status, 200);
    assert_eq!(g.body, b.body);
    assert_eq!(g.h("cache-control"), Some("private, no-store"), "a cache would outlive a delete");
    assert_eq!(g.h("accept-ranges"), Some("bytes"));
    assert_eq!(g.h("etag"), Some(format!("\"{}\"", b.id).as_str()));

    let i = n.get(&format!("/b/{}.idx", b.id), &[]).await;
    assert_eq!(i.status, 200);
    assert_eq!(i.body, b.index);

    let h = n.req("HEAD", &format!("/b/{}", b.id), &[], b"").await;
    assert_eq!(h.status, 200);
    assert_eq!(h.h("content-length"), Some(b.body.len().to_string().as_str()));
    assert!(h.body.is_empty());

    let missing = n.get(&format!("/b/{}", "0".repeat(64)), &[]).await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.h("cache-control"), Some("private, no-store"));
    for bad in ["/b/xyz", "/b/ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB", "/b/..%2F..%2Fetc%2Fpasswd", "/nope"] {
        assert_eq!(n.get(bad, &[]).await.status, 404, "{bad}");
    }
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ranges_follow_rfc_7233_with_one_range_only() {
    let n = TestNode::start(config("ranges")).await;
    let b = blob_of_plain(2 * MIB, 2);
    assert_eq!(n.put(&device(1), &b).await.status, 201);
    let path = format!("/b/{}", b.id);
    let len = b.body.len();

    let r = n.get(&path, &[("Range", "bytes=0-99")]).await;
    assert_eq!(r.status, 206);
    assert_eq!(r.body, b.body[0..100]);
    assert_eq!(r.h("content-range"), Some(format!("bytes 0-99/{len}").as_str()));
    assert_eq!(r.h("content-length"), Some("100"));

    let r = n.get(&path, &[("Range", "bytes=-10")]).await;
    assert_eq!((r.status, r.body.as_slice()), (206, &b.body[len - 10..]));
    let r = n.get(&path, &[("Range", &format!("bytes={}-", len - 3))]).await;
    assert_eq!((r.status, r.body.as_slice()), (206, &b.body[len - 3..]));
    let r = n.get(&path, &[("Range", &format!("bytes=5-{}", len + 1000))]).await;
    assert_eq!((r.status, r.body.as_slice()), (206, &b.body[5..]));

    for (h, code) in [("bytes=0-1,4-5", 416), ("bytes=5-1", 416), ("bytes=abc", 416), (&format!("bytes={len}-") as &str, 416), ("bytes=-0", 416)] {
        let r = n.get(&path, &[("Range", h)]).await;
        assert_eq!(r.status, code, "{h}");
        assert_eq!(r.h("content-range"), Some(format!("bytes */{len}").as_str()), "{h}");
        assert!(r.body.len() < 100, "a refusal never carries the blob");
    }
    // Two Range headers are a multi-range request too.
    let two = vec![("Range".to_string(), "bytes=0-1".to_string()), ("Range".to_string(), "bytes=4-5".to_string())];
    assert_eq!(n.req("GET", &path, &two, b"").await.status, 416);
    assert_eq!(n.get(&path, &[("Range", "items=0-1")]).await.status, 200);
    // If-Range: the range only for our own validator.
    let etag = format!("\"{}\"", b.id);
    assert_eq!(n.get(&path, &[("Range", "bytes=0-1"), ("If-Range", &etag)]).await.status, 206);
    assert_eq!(n.get(&path, &[("Range", "bytes=0-1"), ("If-Range", "\"other\"")]).await.status, 200);
    let h = n.req("HEAD", &path, &[("Range".into(), "bytes=10-19".into())], b"").await;
    assert_eq!((h.status, h.h("content-length")), (206, Some("10")));
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrupt_chunk_is_refused_and_nothing_is_kept() {
    let n = TestNode::start(config("corrupt")).await;
    let good = blob_of_plain(3 * MIB, 3);
    let mut bad = blob_of_plain(3 * MIB, 3);
    bad.body[2 * MIB as usize + 77] ^= 0x01;
    let r = n.put(&device(1), &bad).await;
    assert_eq!((r.status, r.error().as_str()), (422, "chunk_mismatch"));
    assert_eq!(n.get(&format!("/b/{}", good.id), &[]).await.status, 404);
    assert_eq!(n.get(&format!("/b/{}.idx", good.id), &[]).await.status, 404);
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0), "reservation released, nothing stored");
    assert_eq!(tmp_files(&n), 0);
    // The last chunk too, where a short final chunk could hide.
    let mut tail = blob_of_plain(3 * MIB, 3);
    let l = tail.body.len();
    tail.body[l - 1] ^= 0x80;
    assert_eq!(n.put(&device(1), &tail).await.status, 422);
    assert_eq!(n.put(&device(1), &good).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_index_that_does_not_hash_to_the_id_is_refused() {
    let n = TestNode::start(config("index")).await;
    let b = blob_of_plain(MIB, 4);
    let other = blob_of_plain(MIB, 5);
    let path = format!("/b/{}", b.id);
    // Valid shape, another blob's index: refused before any byte is read.
    let mut h = n.signed(&device(1), &n.pass(&device(1)), "PUT", &path, b.body.len() as u64);
    h.push(("Hbp-Index".into(), other.index_b64()));
    let r = n.req("PUT", &path, &h, &b.body).await;
    assert_eq!((r.status, r.error().as_str()), (422, "index_mismatch"));
    // A different commitment entry changes the id: the commitment is bound too.
    let mut swapped = blob_of_body(b.body.clone(), 9);
    swapped.id = b.id.clone();
    let r = n.put(&device(1), &swapped).await;
    assert_eq!(r.status, 422);
    // An index for a different chunk count than the body's length.
    let short = blob_of_body(b.body[..1000].to_vec(), 4);
    let path = format!("/b/{}", short.id);
    let mut h = n.signed(&device(1), &n.pass(&device(1)), "PUT", &path, b.body.len() as u64);
    h.push(("Hbp-Index".into(), blob_of_plain(5 * MIB, 4).index_b64()));
    assert!(matches!(n.req("PUT", &path, &h, &b.body).await.status, 400 | 422));
    // No index at all.
    let mut h = n.signed(&device(1), &n.pass(&device(1)), "PUT", &format!("/b/{}", b.id), b.body.len() as u64);
    h.retain(|(k, _)| k != "Hbp-Index");
    let r = n.req("PUT", &format!("/b/{}", b.id), &h, &b.body).await;
    assert_eq!((r.status, r.error().as_str()), (400, "index_required"));
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0));
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framing_and_size_refusals() {
    let mut cfg = config("framing");
    cfg.max_file_bytes = Some(34 * MIB);
    cfg.quota_bytes = 40 * MIB;
    let n = TestNode::start(cfg).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let id = "a".repeat(64);
    let path = format!("/b/{id}");
    let with_cl = |cl: u64| {
        let mut h = n.signed(&dev, &pass, "PUT", &path, cl);
        h.push(("Content-Length".into(), cl.to_string()));
        h.push(("Hbp-Index".into(), blob_of_plain(MIB, 1).index_b64()));
        h
    };
    // No Content-Length: 411. Chunked framing: refused.
    let h = n.signed(&dev, &pass, "PUT", &path, 0);
    let r = raw(n.addr, "PUT", &path, &h, b"", false).await;
    assert_eq!(r.status, 411);
    let mut h = n.signed(&dev, &pass, "PUT", &path, 5);
    h.push(("Transfer-Encoding".into(), "chunked".into()));
    let r = raw(n.addr, "PUT", &path, &h, b"5\r\nhello\r\n0\r\n\r\n", false).await;
    assert_eq!(r.status, 400);
    // Over the single-PUT bound, over the operator's file limit, an illegal length.
    let r = raw(n.addr, "PUT", &path, &with_cl(95 * MIB + 1), b"", false).await;
    assert_eq!((r.status, r.error().as_str()), (413, "use_multipart"));
    let over_limit = 34 * MIB + 1 + 16 * 35;
    let r = raw(n.addr, "PUT", &path, &with_cl(over_limit), b"", false).await;
    assert_eq!((r.status, r.error().as_str()), (413, "file_limit"));
    let at_limit = blob_of_plain(34 * MIB, 6);
    assert_eq!(n.put(&dev, &at_limit).await.status, 201, "exactly the limit is allowed");
    let r = raw(n.addr, "PUT", &path, &with_cl(15), b"", false).await;
    assert_eq!((r.status, r.error().as_str()), (400, "bad_length"));
    let r = raw(n.addr, "PUT", &path, &with_cl(1024 * 1024 + 16 + 16), b"", false).await;
    assert_eq!((r.status, r.error().as_str()), (400, "bad_length"), "an empty chunk after a full one");
    n.stop().await;

    // A blob larger than the whole quota: 413, nothing evicted.
    let mut cfg = config("framing2");
    cfg.quota_bytes = 4 * MIB;
    let n = TestNode::start(cfg).await;
    let small = blob_of_plain(MIB, 1);
    assert_eq!(n.put(&dev, &small).await.status, 201);
    let r = n.put(&dev, &blob_of_plain(5 * MIB, 2)).await;
    assert_eq!((r.status, r.error().as_str()), (413, "over_quota"));
    assert_eq!(n.get(&format!("/b/{}", small.id), &[]).await.status, 200);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_shorter_than_declared_releases_its_reservation() {
    let n = TestNode::start(config("short")).await;
    let b = blob_of_plain(2 * MIB, 7);
    let path = format!("/b/{}", b.id);
    let mut h = n.signed(&device(1), &n.pass(&device(1)), "PUT", &path, b.body.len() as u64);
    h.push(("Hbp-Index".into(), b.index_b64()));
    h.push(("Content-Length".into(), b.body.len().to_string()));
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut head = format!("PUT {path} HTTP/1.1\r\nHost: x\r\n");
    for (k, v) in &h {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    s.write_all(&b.body[..MIB as usize + 100]).await.unwrap();
    s.shutdown().await.unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf).await;
    for _ in 0..50 {
        if status_numbers(&n.get("/status", &[]).await).1 == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        n.fresh_status();
    }
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0));
    assert_eq!(n.get(&path, &[]).await.status, 404);
    assert_eq!(tmp_files(&n), 0);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eviction_is_oldest_first_and_a_read_today_breaks_a_tie() {
    let mut cfg = config("evict");
    cfg.quota_bytes = 10 * MIB;
    let n = TestNode::start(cfg).await;
    let dev = device(1);
    let blobs: Vec<Blob> = (0..5).map(|i| blob_of_plain(4 * MIB, 10 + i)).collect();
    assert_eq!(n.put(&dev, &blobs[0]).await.status, 201);
    n.set_now(T0 + 86_400);
    assert_eq!(n.put(&dev, &blobs[1]).await.status, 201);
    n.set_now(T0 + 2 * 86_400);
    assert_eq!(n.put(&dev, &blobs[2]).await.status, 201);
    let got = |b: &Blob| {
        let p = format!("/b/{}", b.id);
        let n = &n;
        async move { n.get(&p, &[]).await.status }
    };
    assert_eq!(got(&blobs[0]).await, 404, "the oldest upload went first");
    assert_eq!(got(&blobs[1]).await, 200);
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await).2, 1);

    // Same upload day: the one read today outlives the one nobody read.
    n.set_now(T0 + 5 * 86_400);
    assert_eq!(n.put(&dev, &blobs[3]).await.status, 201); // evicts 1
    n.set_now(T0 + 5 * 86_400 + 60);
    assert_eq!(n.put(&dev, &blobs[4]).await.status, 201); // evicts 2
    n.set_now(T0 + 6 * 86_400);
    assert_eq!(got(&blobs[3]).await, 200); // read on day 6
    assert_eq!(n.put(&dev, &blob_of_plain(4 * MIB, 99)).await.status, 201);
    assert_eq!(got(&blobs[3]).await, 200, "read today, kept");
    assert_eq!(got(&blobs[4]).await, 404, "same day, unread, evicted");
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_a_replayed_request_inside_the_window_is_refused() {
    let n = TestNode::start(config("replay")).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let path = format!("/b/{}", blob_of_plain(MIB, 20).id);
    let h = n.signed(&dev, &pass, "DELETE", &path, 0);
    assert_eq!(n.req("DELETE", &path, &h, b"").await.status, 404, "authorized, nothing there");
    let r = n.req("DELETE", &path, &h, b"").await;
    assert_eq!((r.status, r.error().as_str()), (401, "replay"));
    // The cache is per device: another device may use the same nonce bytes.
    let nonce = [0x42u8; 16];
    let other = device(2);
    let h1 = n.signed_full(&dev, &pass, "DELETE", &path, 0, None, n.now() as i64, &nonce);
    let h2 = n.signed_full(&other, &n.pass(&other), "DELETE", &path, 0, None, n.now() as i64, &nonce);
    assert_eq!(n.req("DELETE", &path, &h1, b"").await.status, 404);
    assert_eq!(n.req("DELETE", &path, &h2, b"").await.status, 404);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_a_skewed_device_still_writes_through_the_node_offset() {
    let n = TestNode::start(config("offset")).await;
    let dev = device(1);
    let path = format!("/b/{}", blob_of_plain(MIB, 21).id);
    // The device learns the node's time from a fresh, challenge-signed status.
    let c = "ab".repeat(16);
    let s = n.get(&format!("/status?c={c}"), &[]).await;
    let node_time: i64 = s.h("hbp-time").unwrap().parse().unwrap();
    let sig: [u8; 64] = hex::decode(s.h("hbp-sig").unwrap()).unwrap().try_into().unwrap();
    assert!(crate::node::hbp_auth::status_fresh(&n.node_key(), &hex::decode(&c).unwrap(), node_time, &s.body, &sig));
    assert!(!crate::node::hbp_auth::status_fresh(&n.node_key(), &[0; 16], node_time, &s.body, &sig), "another client's status");
    // A device clock a day off still writes when it stamps in node time...
    let device_clock = n.now() as i64 - 86_400;
    let offset = node_time - device_clock;
    let h = n.signed_full(&dev, &n.pass(&dev), "DELETE", &path, 0, None, device_clock + offset, &[1; 16]);
    assert_eq!(n.req("DELETE", &path, &h, b"").await.status, 404);
    // ...and is refused with "time" when it stamps its own clock.
    let h = n.signed_full(&dev, &n.pass(&dev), "DELETE", &path, 0, None, device_clock, &[2; 16]);
    let r = n.req("DELETE", &path, &h, b"").await;
    assert_eq!((r.status, r.error().as_str()), (401, "time"));
    for (i, (t, ok)) in [(300i64, true), (-300, true), (301, false), (-301, false)].into_iter().enumerate() {
        let h = n.signed_full(&dev, &n.pass(&dev), "DELETE", &path, 0, None, n.now() as i64 + t, &[10 + i as u8; 16]);
        assert_eq!(n.req("DELETE", &path, &h, b"").await.status == 404, ok, "offset {t}");
    }
    assert_eq!(n.get("/status?c=zz", &[]).await.status, 400);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_the_nonce_cache_takes_nothing_before_the_signature() {
    let n = TestNode::start(config("noncepre")).await;
    let dev = device(1);
    let path = format!("/b/{}", "0".repeat(64));
    // A bad signature: refused, and its nonce is still unused afterwards.
    let good = n.signed_full(&dev, &n.pass(&dev), "DELETE", &path, 0, None, n.now() as i64, &[9; 16]);
    let mut bad = good.clone();
    bad[1].1 = "00".repeat(64);
    assert_eq!(n.req("DELETE", &path, &bad, b"").await.error(), "bad_signature");
    assert_eq!(n.node.nonces.len(&dev.peer_id()), 0);
    assert_eq!(n.req("DELETE", &path, &good, b"").await.status, 404);
    // A device the roster does not count fills nothing either.
    let stranger = kp(200);
    let h = n.signed(&stranger, &n.pass(&stranger), "DELETE", &path, 0);
    assert_eq!(n.req("DELETE", &path, &h, b"").await.error(), "not_counted");
    assert_eq!(n.node.nonces.len(&stranger.peer_id()), 0);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_a_full_nonce_cache_refuses_and_evicts_nothing() {
    let n = TestNode::start(config("noncefull")).await;
    let dev = device(1);
    for i in 0..crate::envelope::NONCES_PER_DEVICE as u32 {
        let mut nonce = [0u8; 16];
        nonce[..4].copy_from_slice(&i.to_be_bytes());
        n.node.nonces.check_and_insert(&dev.peer_id(), &nonce, n.now() as i64, n.now() as i64).unwrap();
    }
    let path = format!("/b/{}", "0".repeat(64));
    let r = n.req("DELETE", &path, &n.signed(&dev, &n.pass(&dev), "DELETE", &path, 0), b"").await;
    assert_eq!((r.status, r.error().as_str()), (429, "nonce_cache_full"));
    let replay = n.signed_full(&dev, &n.pass(&dev), "DELETE", &path, 0, None, n.now() as i64, &[0; 16]);
    assert_eq!(n.req("DELETE", &path, &replay, b"").await.error(), "replay", "nothing was evicted");
    let other = device(2);
    assert_eq!(n.req("DELETE", &path, &n.signed(&other, &n.pass(&other), "DELETE", &path, 0), b"").await.status, 404);
    n.set_now(n.now() + 601);
    assert_eq!(n.req("DELETE", &path, &n.signed(&dev, &n.pass(&dev), "DELETE", &path, 0), b"").await.status, 404);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_count_only_from_a_device_the_roster_counts() {
    let n = TestNode::start(config("passes")).await;
    let dev = device(1);
    let b = blob_of_plain(MIB, 21);
    let now = n.now() as i64;
    let nk = n.node_key();
    let mint = |node: &[u8; 32], scope: &str, iat: i64, exp: i64| encode_pass(&mint_personal_pass(&dev, node, scope, iat, exp, [1; 16]));
    for (pass, want) in [
        (mint(&nk, &scope(), now - 90_000, now - 1), "pass_expired"),
        (mint(&nk, &personal_scope("someone else"), now, now + 86_400), "wrong_scope"),
        (mint(&[9; 32], &scope(), now, now + 86_400), "wrong_node"),
    ] {
        let r = n.put_with(&dev, &pass, &b).await;
        assert_eq!(r.error(), want);
        assert!(matches!(r.status, 401 | 403));
    }
    // The master key alone, a stranger, and a request signed by another device than its pass names.
    assert_eq!(n.put(&master(), &b).await.error(), "not_counted");
    assert_eq!(n.put(&kp(200), &b).await.error(), "not_counted");
    let r = n.put_with(&device(2), &n.pass(&dev), &b).await;
    assert_eq!((r.status, r.error().as_str()), (401, "bad_signature"));
    let r = n.req("PUT", &format!("/b/{}", b.id), &[("Hbp-Index".into(), b.index_b64())], &b.body).await;
    assert_eq!((r.status, r.error().as_str()), (401, "pass_required"));
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0));
    assert_eq!(n.put(&dev, &b).await.status, 201);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_an_uploader_deletes_and_the_bytes_go_with_the_last() {
    let n = TestNode::start(config("delete")).await;
    let (a, b, admin) = (device(1), device(2), device(3));
    let x = blob_of_plain(MIB, 30);
    assert_eq!(n.put(&a, &x).await.status, 201);
    let del = |dev: &NativeKeypair, class: &str, blob: &Blob| {
        let path = format!("/b/{}", blob.id);
        let _ = class;
        let h = n.signed(dev, &n.pass(dev), "DELETE", &path, 0);
        let n = &n;
        async move { n.req("DELETE", &path, &h, b"").await }
    };

    let one = (x.body.len() + x.index.len()) as u64 + UPLOADER_COST;
    let r = del(&b, "member", &x).await;
    assert_eq!((r.status, r.error().as_str()), (403, "not_an_uploader"));
    // Being counted is not being an uploader.
    assert_eq!(del(&admin, "member", &x).await.error(), "not_an_uploader");
    // A re-PUT of the same bytes by another device joins the set; corrupt bytes never do.
    let mut corrupt = blob_of_plain(MIB, 30);
    corrupt.body[10] ^= 1;
    assert_eq!(n.put(&b, &corrupt).await.status, 422);
    assert_eq!(del(&b, "member", &x).await.error(), "not_an_uploader");
    assert_eq!(n.put(&b, &x).await.status, 200);
    assert_eq!(used_now(&n).await, one + UPLOADER_COST, "the second entry is charged");
    // The first uploader leaving keeps the bytes for the other.
    let r = del(&a, "member", &x).await;
    assert_eq!((r.status, r.json()["deleted"].as_bool()), (200, Some(false)));
    assert_eq!(n.get(&format!("/b/{}", x.id), &[]).await.status, 200);
    assert_eq!(del(&a, "member", &x).await.error(), "not_an_uploader", "left for good");
    let r = del(&b, "member", &x).await;
    assert_eq!((r.status, r.json()["deleted"].as_bool()), (200, Some(true)));
    assert_eq!(n.get(&format!("/b/{}", x.id), &[]).await.status, 404);
    assert_eq!(n.get(&format!("/b/{}.idx", x.id), &[]).await.status, 404);
    assert_eq!(used_now(&n).await, 0);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_uploader_set_is_bounded() {
    let n = TestNode::start(config("upset")).await;
    let x = blob_of_plain(10, 31);
    for i in 0..crate::store::MAX_UPLOADERS as u8 {
        assert_eq!(n.put(&device(30 + i), &x).await.status, if i == 0 { 201 } else { 200 });
    }
    let r = n.put(&device(49), &x).await;
    assert_eq!((r.status, r.error().as_str()), (409, "uploaders_full"));
    n.stop().await;
}

async fn start_mp(n: &TestNode, dev: &NativeKeypair, pass: &str, b: &Blob) -> Resp {
    let path = format!("/m/{}?size={}", b.id, b.body.len());
    let h = n.signed(dev, pass, "POST", &path, b.index.len() as u64);
    n.req("POST", &path, &h, &b.index).await
}

async fn put_part(n: &TestNode, dev: &NativeKeypair, pass: &str, b: &Blob, up: &str, i: u64, body: &[u8]) -> Resp {
    let path = format!("/m/{}/{up}/{i}", b.id);
    let h = n.signed(dev, pass, "PUT", &path, body.len() as u64);
    n.req("PUT", &path, &h, body).await
}

async fn done(n: &TestNode, dev: &NativeKeypair, pass: &str, b: &Blob, up: &str) -> Resp {
    let path = format!("/m/{}/{up}/done", b.id);
    let h = n.signed(dev, pass, "POST", &path, 0);
    n.req("POST", &path, &h, b"").await
}

fn part(b: &Blob, i: u64) -> &[u8] {
    let s = (i * PART_SIZE) as usize;
    &b.body[s..((i + 1) * PART_SIZE).min(b.body.len() as u64) as usize]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multipart_upload_verifies_every_part_before_the_blob_is_readable() {
    let mut cfg = config("multipart");
    cfg.quota_bytes = 128 * MIB;
    let n = TestNode::start(cfg).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(40 * MIB + 3, 70);
    let r = start_mp(&n, &dev, &pass, &b).await;
    assert_eq!(r.status, 201, "{}", r.error());
    let up = r.json()["upload"].as_str().unwrap().to_string();
    assert_eq!(r.json()["part_size"].as_u64(), Some(PART_SIZE));
    let parts = r.json()["parts"].as_u64().unwrap();
    assert_eq!(parts, 3);
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await).1, (b.body.len() + b.index.len()) as u64 + UPLOADER_COST, "reserved at start");

    // Out of order; the blob is not readable until done.
    assert_eq!(put_part(&n, &dev, &pass, &b, &up, 2, part(&b, 2)).await.status, 200);
    let mut bad = part(&b, 0).to_vec();
    bad[12345] ^= 1;
    let r = put_part(&n, &dev, &pass, &b, &up, 0, &bad).await;
    assert_eq!((r.status, r.error().as_str()), (422, "chunk_mismatch"));
    let r = put_part(&n, &dev, &pass, &b, &up, 1, &part(&b, 1)[..100]).await;
    assert_eq!((r.status, r.error().as_str()), (400, "part_length"));
    let r = done(&n, &dev, &pass, &b, &up).await;
    assert_eq!(r.status, 409);
    assert_eq!(r.json()["missing"], serde_json::json!([0, 1]));
    assert_eq!(n.get(&format!("/b/{}", b.id), &[]).await.status, 404);
    // Another device cannot write into this upload.
    let other = device(2);
    let r = put_part(&n, &other, &n.pass(&other), &b, &up, 0, part(&b, 0)).await;
    assert_eq!((r.status, r.error().as_str()), (404, "no_upload"));
    assert_eq!(put_part(&n, &dev, &pass, &b, &up, 0, part(&b, 0)).await.status, 200);
    assert_eq!(put_part(&n, &dev, &pass, &b, &up, 1, part(&b, 1)).await.status, 200);
    let r = put_part(&n, &dev, &pass, &b, &up, 3, b"x").await;
    assert_eq!(r.status, 400);
    assert_eq!(done(&n, &dev, &pass, &b, &up).await.status, 201);
    let g = n.get(&format!("/b/{}", b.id), &[]).await;
    assert_eq!(g.status, 200);
    assert!(g.body == b.body);
    let off = PART_SIZE as usize - 10;
    let g = n.get(&format!("/b/{}", b.id), &[("Range", &format!("bytes={off}-{}", off + 19))]).await;
    assert_eq!(g.body, b.body[off..off + 20], "a range across a part boundary");
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await), ((b.body.len() + b.index.len()) as u64 + UPLOADER_COST, 0, 0));
    assert_eq!(tmp_files(&n), 0);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_multipart_index_must_hash_to_the_id_and_fit_the_size() {
    let n = TestNode::start(config("mpindex")).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(20 * MIB, 71);
    let mut wrong = blob_of_plain(20 * MIB, 72);
    wrong.id = b.id.clone();
    let r = start_mp(&n, &dev, &pass, &wrong).await;
    assert_eq!((r.status, r.error().as_str()), (422, "index_mismatch"));
    let path = format!("/m/{}?size={}", b.id, b.body.len() + 2 * MIB as usize);
    let h = n.signed(&dev, &pass, "POST", &path, b.index.len() as u64);
    assert_eq!(n.req("POST", &path, &h, &b.index).await.error(), "index_length");
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0));
    assert_eq!(tmp_files(&n), 0);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_multipart_upload_is_aborted_after_six_hours() {
    let n = TestNode::start(config("idle")).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(20 * MIB, 73);
    let up = start_mp(&n, &dev, &pass, &b).await.json()["upload"].as_str().unwrap().to_string();
    n.set_now(T0 + 5 * 3600);
    assert_eq!(put_part(&n, &dev, &pass, &b, &up, 0, part(&b, 0)).await.status, 200);
    n.set_now(T0 + 5 * 3600 + 6 * 3600 - 1);
    assert_eq!(abort_idle_uploads(&n.node).await, 0, "activity resets the clock");
    n.set_now(T0 + 5 * 3600 + 6 * 3600 + 1);
    assert_eq!(abort_idle_uploads(&n.node).await, 1);
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0));
    assert_eq!(tmp_files(&n), 0);
    let pass = n.pass(&dev);
    let r = put_part(&n, &dev, &pass, &b, &up, 1, part(&b, 1)).await;
    assert_eq!((r.status, r.error().as_str()), (404, "no_upload"));
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_is_signed_over_the_clients_challenge_and_the_node_time() {
    let n = TestNode::start(config("status")).await;
    assert_eq!(n.put(&device(1), &blob_of_plain(MIB, 80)).await.status, 201);
    let c = "5a".repeat(16);
    let r = n.get(&format!("/status?c={c}"), &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.h("cache-control"), Some("private, no-store"));
    let t: i64 = r.h("hbp-time").unwrap().parse().unwrap();
    assert_eq!(t, T0 as i64);
    let sig: [u8; 64] = hex::decode(r.h("hbp-sig").unwrap()).unwrap().try_into().unwrap();
    let cb = hex::decode(&c).unwrap();
    assert!(crate::node::hbp_auth::status_fresh(&n.node_key(), &cb, t, &r.body, &sig));
    let mut tampered = r.body.clone();
    tampered[5] ^= 1;
    assert!(!crate::node::hbp_auth::status_fresh(&n.node_key(), &cb, t, &tampered, &sig));
    assert!(!crate::node::hbp_auth::status_fresh(&n.node_key(), &cb, t + 1, &r.body, &sig));
    // The cached body is re-signed per request: a second client's challenge gets its own signature.
    let r2 = n.get(&format!("/status?c={}", "77".repeat(16)), &[]).await;
    assert_eq!(r2.body, r.body);
    assert_ne!(r2.h("hbp-sig"), r.h("hbp-sig"));
    let j = r.json();
    assert_eq!(j["node"], hex::encode(n.node_key()));
    assert_eq!(j["node_id"], crate::node::hbp_auth::node_id(&n.node_key()));
    assert_eq!(j["claimed"], true);
    assert_eq!(j["scope"], serde_json::Value::Null, "the open status never names the owner");
    assert_eq!(j["quota_bytes"], 64 * MIB);
    assert_eq!(j["max_file_bytes"], 500 * MIB);
    assert_eq!(j["budgets"]["scope_writes"], 8000);
    assert!(j["used_bytes"].as_u64().unwrap() > MIB);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_admin_config_is_absent_for_personal_scope() {
    let n = TestNode::start(config("noconfig")).await;
    let r = n.req("POST", "/admin/config", &[], b"{}").await;
    assert_eq!(r.status, 404);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_uploads_never_exceed_the_quota() {
    let mut cfg = config("concurrent");
    cfg.quota_bytes = 20 * MIB;
    let n = std::sync::Arc::new(TestNode::start(cfg).await);
    let blobs: Vec<std::sync::Arc<Blob>> = (0..16).map(|i| std::sync::Arc::new(blob_of_plain(3 * MIB, 100 + i))).collect();
    let tasks: Vec<_> = blobs
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let n = n.clone();
            let b = b.clone();
            tokio::spawn(async move { n.put(&device(10 + i as u8), &b).await.status })
        })
        .collect();
    let mut stored = Vec::new();
    for (i, t) in tasks.into_iter().enumerate() {
        let s = t.await.unwrap();
        assert!(s == 201 || s == 507, "status {s}");
        if s == 201 {
            stored.push(i);
        }
    }
    assert!(!stored.is_empty());
    n.fresh_status();
    let (used, reserved, _) = status_numbers(&n.get("/status", &[]).await);
    assert!(used <= 20 * MIB && reserved == 0);
    let mut held = 0u64;
    for b in &blobs {
        let g = n.get(&format!("/b/{}", b.id), &[]).await;
        if g.status == 200 {
            assert!(g.body == b.body);
            held += (b.body.len() + b.index.len()) as u64 + UPLOADER_COST;
        }
    }
    assert_eq!(held, used, "the index accounts exactly what is on disk");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_store_survives_a_restart() {
    let cfg = config("restart");
    let n = TestNode::start(cfg.clone()).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(MIB, 110);
    assert_eq!(n.put(&dev, &b).await.status, 201);
    let m = blob_of_plain(20 * MIB, 111);
    let up = start_mp(&n, &dev, &pass, &m).await.json()["upload"].as_str().unwrap().to_string();
    assert_eq!(put_part(&n, &dev, &pass, &m, &up, 0, part(&m, 0)).await.status, 200);
    let key = n.node_key();
    n.stop().await;
    let n = TestNode::start_unclaimed(cfg).await;
    assert_eq!(n.node_key(), key, "the node key is kept");
    assert_eq!(n.get(&format!("/b/{}", b.id), &[]).await.body, b.body);
    assert_eq!(put_part(&n, &dev, &pass, &m, &up, 1, part(&m, 1)).await.status, 200);
    assert_eq!(done(&n, &dev, &pass, &m, &up).await.status, 201);
    assert!(n.get(&format!("/b/{}", m.id), &[]).await.body == m.body);
    n.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_file_is_one_tag_sized_chunk() {
    let n = TestNode::start(config("empty")).await;
    let b = blob_of_plain(0, 120);
    assert_eq!(b.body.len(), 16);
    assert_eq!(n.put(&device(1), &b).await.status, 201);
    assert_eq!(n.get(&format!("/b/{}", b.id), &[]).await.body, b.body);
    n.stop().await;
}

async fn abort_mp(n: &TestNode, dev: &NativeKeypair, pass: &str, b: &Blob, up: &str) -> Resp {
    let path = format!("/m/{}/{up}", b.id);
    let h = n.signed(dev, pass, "DELETE", &path, 0);
    n.req("DELETE", &path, &h, b"").await
}

/// S7 (F7, F12b): a device that gives up a multipart upload gets its reservation back at
/// once, so the next upload is not refused for the abandoned one's space or slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_a_multipart_abort_releases_its_reservation_and_slot() {
    let mut cfg = config("mpabort");
    cfg.quota_bytes = 128 * MIB;
    let n = TestNode::start(cfg).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(40 * MIB + 3, 80);
    let up = start_mp(&n, &dev, &pass, &b).await.json()["upload"].as_str().unwrap().to_string();
    assert_eq!(put_part(&n, &dev, &pass, &b, &up, 0, part(&b, 0)).await.status, 200);
    n.fresh_status();
    assert!(status_numbers(&n.get("/status", &[]).await).1 > 0, "reserved while open");
    let r = abort_mp(&n, &dev, &pass, &b, &up).await;
    assert_eq!((r.status, r.json()["aborted"].as_bool()), (200, Some(true)));
    n.fresh_status();
    assert_eq!(status_numbers(&n.get("/status", &[]).await), (0, 0, 0), "nothing reserved after the abort");
    assert_eq!(tmp_files(&n), 0, "its temp files went");
    let r = put_part(&n, &dev, &pass, &b, &up, 1, part(&b, 1)).await;
    assert_eq!((r.status, r.error().as_str()), (404, "no_upload"), "an aborted upload takes no part");
    let r = abort_mp(&n, &dev, &pass, &b, &up).await;
    assert_eq!((r.status, r.error().as_str()), (404, "no_upload"), "unknown after the abort");
    // A fresh upload of the same blob starts and completes.
    let up2 = start_mp(&n, &dev, &pass, &b).await.json()["upload"].as_str().unwrap().to_string();
    for i in 0..3 {
        assert_eq!(put_part(&n, &dev, &pass, &b, &up2, i, part(&b, i)).await.status, 200);
    }
    assert_eq!(done(&n, &dev, &pass, &b, &up2).await.status, 201);
    n.stop().await;
}

/// S7: only the device that opened a multipart upload may abort it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_only_its_opener_aborts_an_upload() {
    let mut cfg = config("mpabort2");
    cfg.quota_bytes = 128 * MIB;
    let n = TestNode::start(cfg).await;
    let (dev, other) = (device(1), device(2));
    let pass = n.pass(&dev);
    let b = blob_of_plain(40 * MIB + 3, 81);
    let up = start_mp(&n, &dev, &pass, &b).await.json()["upload"].as_str().unwrap().to_string();
    let r = abort_mp(&n, &other, &n.pass(&other), &b, &up).await;
    assert_eq!((r.status, r.error().as_str()), (404, "no_upload"));
    n.fresh_status();
    assert!(status_numbers(&n.get("/status", &[]).await).1 > 0, "the opener's reservation stays");
    let wrong_blob = blob_of_plain(10, 82);
    let r = abort_mp(&n, &dev, &pass, &wrong_blob, &up).await;
    assert_eq!((r.status, r.error().as_str()), (404, "no_upload"), "the upload is named with its own blob");
    for i in 0..3 {
        assert_eq!(put_part(&n, &dev, &pass, &b, &up, i, part(&b, i)).await.status, 200);
    }
    assert_eq!(done(&n, &dev, &pass, &b, &up).await.status, 201, "the opener's upload goes on untouched");
    n.stop().await;
}

/// Whatever the node answers, on every route and to every refusal (the framework's own
/// included), no cache in front of it may keep: an erased blob would live on there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_answer_of_any_route_may_be_cached() {
    let n = TestNode::start(config("nocache")).await;
    let dev = device(1);
    let pass = n.pass(&dev);
    let b = blob_of_plain(MIB, 130);
    let m = blob_of_plain(20 * MIB, 131);
    let blob = format!("/b/{}", b.id);
    let mut seen: Vec<(String, u16, Resp)> =
        vec![("PUT blob".into(), 201, n.put(&dev, &b).await), ("PUT blob again".into(), 200, n.put(&device(2), &b).await)];
    let start = start_mp(&n, &dev, &pass, &m).await;
    let up = start.json()["upload"].as_str().unwrap().to_string();
    seen.push(("start".into(), 201, start));
    seen.push(("part".into(), 200, put_part(&n, &dev, &pass, &m, &up, 0, part(&m, 0)).await));
    seen.push(("done, parts missing".into(), 409, done(&n, &dev, &pass, &m, &up).await));
    seen.push(("abort".into(), 200, abort_mp(&n, &dev, &pass, &m, &up).await));
    seen.push(("abort again".into(), 404, abort_mp(&n, &dev, &pass, &m, &up).await));
    let h = n.signed(&dev, &pass, "GET", "/admin/roster", 0);
    seen.push(("roster".into(), 200, n.req("GET", "/admin/roster", &h, b"").await));
    seen.push(("roster push".into(), 200, n.push(&dev, &owner_roster()).await));
    seen.push(("claim".into(), 409, n.claim(&kp(3), &"0".repeat(64), &owner_roster()).await));
    let opens: [(&str, &str, &[(&str, &str)], u16); 15] = [
        ("GET", &blob, &[], 200),
        ("HEAD", &blob, &[], 200),
        ("GET", &format!("{blob}.idx"), &[], 200),
        ("GET", &blob, &[("Range", "bytes=0-9")], 206),
        ("GET", &blob, &[("Range", "bytes=9-0")], 416),
        ("GET", &format!("/b/{}", "0".repeat(64)), &[], 404),
        ("HEAD", &format!("/b/{}", "0".repeat(64)), &[], 404),
        ("GET", "/b/%FF", &[], 400),
        ("GET", "/status", &[], 200),
        ("GET", "/status?c=x", &[], 400),
        ("GET", "/nope", &[], 404),
        ("POST", "/admin/config", &[], 404),
        // Refused by the router itself, before any handler.
        ("PATCH", &blob, &[], 405),
        ("GET", &format!("/m/{}", b.id), &[], 405),
        // No pass: refused in front of the write.
        ("DELETE", &blob, &[], 401),
    ];
    for (method, path, extra, status) in opens {
        let h: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        seen.push((format!("{method} {path} {extra:?}"), status, n.req(method, path, &h, b"").await));
    }
    for d in [&dev, &device(2)] {
        let h = n.signed(d, &n.pass(d), "DELETE", &blob, 0);
        seen.push(("DELETE".into(), 200, n.req("DELETE", &blob, &h, b"").await));
    }
    for (what, status, r) in seen {
        assert_eq!(r.status, status, "{what}: {}", r.error());
        assert_eq!(r.h("cache-control"), Some("private, no-store"), "{what}");
    }
    n.stop().await;
}

fn small_ask(n: u64, cost: u64) -> Ask {
    let (mut upload, mut blob) = ([0u8; 16], [0u8; 32]);
    upload[..8].copy_from_slice(&n.to_be_bytes());
    blob[..8].copy_from_slice(&n.to_be_bytes());
    let files = cost - UPLOADER_COST;
    Ask {
        upload,
        blob: crate::blobfmt::BlobId(blob),
        uploader: [5; 32],
        files,
        kind: Kind::Multipart,
        total: files,
        parts: 1,
        now: T0 + n,
        budgets: Vec::new(),
    }
}

/// `count` whole blobs costing 100 bytes each, a second apart.
fn store_small(s: &mut Store, count: u64) {
    for i in 0..count {
        let a = small_ask(i, 100);
        assert!(s.reserve_step(&a).unwrap().reserved);
        std::fs::write(s.tmp_path(&a.upload, "part"), [0u8; 35]).unwrap();
        std::fs::write(s.tmp_path(&a.upload, "idx"), [0u8]).unwrap();
        s.commit(&a.upload, a.now).unwrap();
    }
}

/// A full node that evicts hundreds of blobs for one upload lets whoever waits for the store
/// in between: one worker thread, so the order is the order asked.
#[tokio::test]
async fn reads_are_answered_while_a_large_upload_makes_room() {
    let mut cfg = config("letin");
    cfg.quota_bytes = 40_000;
    let n = TestNode::start_unclaimed(cfg).await;
    store_small(&mut n.node.store.lock().unwrap(), 400);
    let node = n.node.clone();
    let upload = tokio::spawn(async move { reserve(&node, small_ask(900, 39_000)).await });
    let mut seen = Vec::new();
    while !upload.is_finished() {
        seen.push(db(&n.node, |s| s.totals().unwrap().evicted).await);
    }
    assert_eq!(upload.await.unwrap(), Ok(()));
    // 390 blobs go in seven steps, and a read has its turn after each of the first six.
    let between = seen.iter().filter(|&&e| e > 0 && e < 390).count();
    assert!(between >= 6 && seen.windows(2).all(|w| w[1] - w[0] <= 64), "{seen:?}");
    n.stop().await;
}

#[tokio::test]
async fn the_store_is_handed_out_in_the_order_asked() {
    let n = TestNode::start_unclaimed(config("order")).await;
    let turn = n.node.store_turn.clone().lock_owned().await;
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked: Vec<_> = (0..200)
        .map(|i| {
            let (node, order) = (n.node.clone(), order.clone());
            tokio::spawn(async move { db(&node, move |_| order.lock().unwrap().push(i)).await })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(order.lock().unwrap().is_empty(), "nobody passes the one whose turn it is");
    drop(turn);
    for a in asked {
        a.await.unwrap();
    }
    assert_eq!(*order.lock().unwrap(), (0..200).collect::<Vec<_>>());
    n.stop().await;
}

/// A connection that closes drops its request while it waits for the store: the release it
/// asked for must still free the space.
#[tokio::test]
async fn what_a_dropped_request_asked_of_the_store_still_happens() {
    let n = TestNode::start_unclaimed(config("dropped")).await;
    let a = small_ask(1, 100);
    let upload = a.upload;
    assert_eq!(reserve(&n.node, a).await, Ok(()));
    let turn = n.node.store_turn.clone().lock_owned().await;
    let waiting = db(&n.node, move |s| s.release(&upload));
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), waiting).await.is_err(), "dropped while it waits");
    drop(turn);
    // Behind the release in line.
    assert_eq!(db(&n.node, |s| s.totals().unwrap().reserved).await, 0);
    n.stop().await;
}

/// On a node whose operator lowered the quota, a second uploader's entry needs several steps
/// of room: "stored" is answered only once the entry stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reput_that_must_make_room_answers_once_it_has_joined() {
    let mut cfg = config("joinroom");
    let n = TestNode::start(cfg.clone()).await;
    let b = blob_of_plain(10, 140);
    assert_eq!(n.put(&device(1), &b).await.status, 201);
    store_small(&mut n.node.store.lock().unwrap(), 200);
    n.stop().await;
    cfg.quota_bytes = 10_000;
    let n = TestNode::start_unclaimed(cfg).await;
    let r = n.put(&device(2), &b).await;
    assert_eq!((r.status, r.json()["stored"].as_bool()), (200, Some(true)), "{}", r.error());
    let id = crate::blobfmt::BlobId::parse(&b.id).unwrap();
    let key = crate::crypto::safety_number::pubkey_from_peer_id(&device(2).peer_id()).unwrap();
    {
        let s = n.node.store.lock().unwrap();
        assert!(s.is_uploader(&id, &key).unwrap(), "it may delete what it was told is stored");
        let t = s.totals().unwrap();
        assert!(t.evicted > crate::store::EVICT_STEP as u64 && t.used <= 10_000, "{t:?}");
    }
    n.stop().await;
}

/// A single PUT whose request is dropped while its body is on the way releases nothing by
/// itself: the maintenance pass gives the space back two hours later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_single_put_gives_its_space_back() {
    use axum::body::Body;
    use tower::ServiceExt;
    let n = TestNode::start(config("droppedput")).await;
    let b = blob_of_plain(MIB, 141);
    let path = format!("/b/{}", b.id);
    let mut req = axum::http::Request::builder().method("PUT").uri(&path).header("Content-Length", b.body.len().to_string());
    for (k, v) in n.signed(&device(1), &n.pass(&device(1)), "PUT", &path, b.body.len() as u64) {
        req = req.header(k, v);
    }
    let never = Body::from_stream(futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>());
    let req = req.header("Hbp-Index", b.index_b64()).body(never).unwrap();
    let put = tokio::spawn(crate::http::router(n.node.clone()).oneshot(req));
    let reserved = async || db(&n.node, |s| s.totals().unwrap().reserved).await;
    for _ in 0..500 {
        // Its index and its body file: past the reservation, waiting for bytes.
        if tmp_files(&n) == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    put.abort();
    let _ = put.await;
    assert!(reserved().await > 0, "premise: the dropped request released nothing");
    n.set_now(T0 + SINGLE_LIFE_S);
    assert_eq!(abort_idle_uploads(&n.node).await, 0);
    n.set_now(T0 + SINGLE_LIFE_S + 1);
    assert_eq!(abort_idle_uploads(&n.node).await, 1);
    assert_eq!((reserved().await, tmp_files(&n)), (0, 0));
    n.stop().await;
}

/// The start has just walked every blob; the first maintenance pass must not walk them again
/// with the node already serving.
#[test]
fn a_start_counts_as_the_weekly_reconcile() {
    let cfg = config("startwalk");
    let key = crate::load_or_create_node_key(&cfg.node_key_file).unwrap();
    let node = Node::open(cfg, key, Arc::new(|| T0)).unwrap();
    let at = node.store.lock().unwrap().kv_get("reconciled_at").unwrap();
    assert_eq!(at, Some(T0.to_le_bytes().to_vec()));
}

/// Another process holds the index (or the disk is full): the day of the read is lost, the
/// bytes are served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_that_cannot_be_noted_is_still_served() {
    let n = TestNode::start(config("readonly")).await;
    let b = blob_of_plain(MIB, 142);
    assert_eq!(n.put(&device(1), &b).await.status, 201);
    let other = rusqlite::Connection::open(n.node.root.join("index.sqlite")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let r = n.get(&format!("/b/{}", b.id), &[]).await;
    assert!(r.status == 200 && r.body == b.body, "{} {}", r.status, r.error());
    other.execute_batch("ROLLBACK").unwrap();
    n.stop().await;
}
