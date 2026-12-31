//! TLS with the operator's certificate, and junk in every header and path segment.

use std::sync::Arc;

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_with_the_operators_certificate() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let mut cfg = config("tls");
    std::fs::create_dir_all(&cfg.data).unwrap();
    let (cp, kp) = (cfg.data.join("cert.pem"), cfg.data.join("key.pem"));
    std::fs::write(&cp, cert.cert.pem()).unwrap();
    std::fs::write(&kp, cert.signing_key.serialize_pem()).unwrap();
    cfg.tls = Tls::Rustls { cert: cp, key: kp };
    // Unclaimed: the claim helper speaks plain HTTP, and /status needs no owner.
    let n = TestNode::start_unclaimed(cfg).await;

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let tcp = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(name, tcp).await.unwrap();
    tls.write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut buf = Vec::new();
    let _ = tls.read_to_end(&mut buf).await;
    let r = parse_response(&buf, false);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["node"], hex::encode(n.node_key()));

    // Plain HTTP to a TLS listener gets nothing useful.
    let mut plain = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    plain.write_all(b"GET /status HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), plain.read_to_end(&mut buf)).await;
    assert!(!String::from_utf8_lossy(&buf).contains("\"node\""));
    n.stop().await;
}

/// xorshift, so a failure names its case number and replays exactly.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, v: &'a [&'a str]) -> &'a str {
        v[(self.next() % v.len() as u64) as usize]
    }
    fn junk(&mut self) -> String {
        let alphabet = b"0123456789abcdefABCDEF-=,.;:/ +*%_xX\t";
        let len = (self.next() % 140) as usize;
        let mut s: String = (0..len).map(|_| alphabet[(self.next() % alphabet.len() as u64) as usize] as char).collect();
        match self.next() % 6 {
            0 => s = format!("bytes={s}"),
            1 => s = "9".repeat(len.max(1) + 18),
            2 => s = format!("{}", self.next()),
            _ => {}
        }
        s.trim().to_string()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn junk_headers_and_paths_never_store_or_crash() {
    let mut cfg = config("fuzz");
    cfg.quota_bytes = 32 * MIB;
    let n = TestNode::start(cfg).await;
    let dev = device(1);
    let b = blob_of_plain(MIB + 3, 200);
    let mut rng = Rng(0x5eed_1234_abcd_ef01);
    let headers = ["Hbp-Pass", "Hbp-Sig", "Hbp-Time", "Hbp-Nonce", "Hbp-Body", "Hbp-Index", "Hbp-Size", "Content-Length", "Range", "If-Range", "Hbp-Admin"];
    let methods = ["GET", "HEAD", "PUT", "POST", "DELETE", "PATCH"];
    let paths = ["/b/{id}", "/b/{id}.idx", "/m/{id}", "/m/{id}?size={size}", "/m/{id}?size={j}", "/m/{id}/{j}/{j}", "/m/{id}/{j}/done", "/admin/config", "/admin/claim", "/admin/roster", "/status", "/status?c={j}", "/b/{j}", "/{j}"];
    for case in 0..400 {
        let method = rng.pick(&methods);
        let path = rng.pick(&paths).replace("{id}", &b.id).replace("{size}", &b.body.len().to_string()).replace("{j}", &rng.junk().replace(['/', ' ', '\t', '%'], "x"));
        let path = if path.is_empty() || !path.starts_with('/') { "/".to_string() } else { path };
        let cl = if method == "PUT" { b.body.len() as u64 } else { b.index.len() as u64 };
        let mut h = n.signed(&dev, &n.pass(&dev), method, &path, cl);
        h.push(("Hbp-Index".into(), b.index_b64()));
        h.push(("Hbp-Size".into(), b.body.len().to_string()));
        // Replace one to three headers with junk, or add a duplicate.
        for _ in 0..1 + rng.next() % 3 {
            let name = rng.pick(&headers).to_string();
            let value = rng.junk();
            if rng.next().is_multiple_of(4) {
                h.push((name, value));
            } else {
                h.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
                if !value.is_empty() {
                    h.push((name, value));
                }
            }
        }
        let body: &[u8] = if method == "PUT" { &b.body } else { &b.index };
        let has_cl = h.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        let r = tokio::time::timeout(std::time::Duration::from_secs(30), raw_opts(n.addr, method, &path, &h, if has_cl { b"" } else { body }, !has_cl, has_cl))
            .await
            .unwrap_or_else(|_| panic!("case {case}: hung on {method} {path}"));
        assert!(r.status != 0 || has_cl, "case {case}: no answer");
        assert!(r.status < 500 || r.status == 503 || r.status == 507, "case {case}: {method} {path} -> {} {:?}", r.status, r.error());
    }
    // A multipart start the junk left intact holds its reservation until it idles out.
    n.set_now(n.now() + crate::http::IDLE_UPLOAD_SECS + 1);
    crate::http::abort_idle_uploads(&n.node).await;
    n.fresh_status();
    let s = n.get("/status", &[]).await.json();
    assert_eq!(s["reserved_bytes"], 0, "no reservation outlives its request");
    // Junk may never store anything but the one well-formed blob; a stored blob always reads back whole.
    let g = n.get(&format!("/b/{}", b.id), &[]).await;
    if g.status == 200 {
        assert!(g.body == b.body);
    } else {
        assert_eq!(s["used_bytes"], 0);
    }
    n.stop().await;
}
