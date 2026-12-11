//! A claimed node on a loopback port per test, a raw HTTP/1.1 client (so tests can
//! send what no well-behaved client would), and blob, pass and signature builders.
#![allow(dead_code)]

pub mod fixes;
pub mod hbp;
pub mod review;
pub mod roster;
pub mod tls_fuzz;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::blobfmt::{CHUNK_CT, TAG};
use crate::config::{Config, DEFAULT_BUDGETS, MIB, Tls};
use crate::identity::native_identity::NativeKeypair;
use crate::identity::roster::{Roster, sign_consent, sign_vouch};
use crate::node::hbp_auth::{NONCE_LEN, encode_pass, mint_personal_pass, parse_pass, pass_hash, personal_scope, req_bytes};
use crate::{Node, server};

pub const T0: u64 = 1_800_000_000;
static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn test_root(tag: &str) -> PathBuf {
    let base = std::env::var_os("HOLLOW_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let p = base.join("hollow_blobd_it").join(format!("{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&p);
    p
}

pub fn config(tag: &str) -> Config {
    let data = test_root(tag);
    Config {
        node_key_file: data.join("node.key"),
        data,
        listen: "127.0.0.1:0".parse().unwrap(),
        tls: Tls::Off,
        public_url: "https://storage.test".into(),
        quota_bytes: 64 * MIB,
        max_file_bytes: Some(500 * MIB),
        budgets: DEFAULT_BUDGETS,
        max_connections: 64,
        conns_per_ip: None,
        debug_log: false,
        conn_idle: crate::config::CONN_IDLE,
        conn_max_age: crate::config::CONN_MAX_AGE,
    }
}

pub fn kp(n: u8) -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[n; 32])
}

/// Test devices: `device(n)` is counted by the default roster for n in 1..=50.
pub fn device(n: u8) -> NativeKeypair {
    kp(n + 10)
}

pub fn master() -> NativeKeypair {
    kp(1)
}

pub fn recovery() -> NativeKeypair {
    kp(2)
}

/// The owner's roster: root device kp(3) from the phrase, devices 1..=50 vouched by it.
pub fn owner_roster() -> Roster {
    let mut r = Roster::genesis(&master(), &recovery(), &kp(3), (T0 as i64 - 1000) * 1000);
    vouch_all(&mut r, &kp(3), 1..=50);
    r
}

pub fn vouch_all(r: &mut Roster, by: &NativeKeypair, devices: std::ops::RangeInclusive<u8>) {
    let m = master().peer_id();
    let base = r.base();
    for n in devices {
        let d = device(n);
        r.add_consent(sign_consent(&d, &m));
        r.add_vouch(sign_vouch(by, &m, &base, &d.peer_id()));
    }
}

pub fn scope() -> String {
    personal_scope(&master().peer_id())
}

pub struct TestNode {
    pub addr: SocketAddr,
    pub node: Arc<Node>,
    pub now: Arc<AtomicU64>,
    running: Option<server::Running>,
}

impl TestNode {
    /// A node claimed through `POST /admin/claim` by kp(3) with [`owner_roster`].
    pub async fn start(cfg: Config) -> TestNode {
        let n = TestNode::start_unclaimed(cfg).await;
        let token = n.mint_token().await;
        let r = n.claim(&kp(3), &token, &owner_roster()).await;
        assert_eq!(r.status, 200, "claim: {}", r.error());
        n
    }

    pub async fn start_unclaimed(cfg: Config) -> TestNode {
        let now = Arc::new(AtomicU64::new(T0));
        let n2 = now.clone();
        let key = crate::load_or_create_node_key(&cfg.node_key_file).unwrap();
        let node = Node::open(cfg, key, Arc::new(move || n2.load(Ordering::SeqCst))).unwrap();
        let running = server::start(node.clone()).await.unwrap();
        TestNode { addr: running.addr, node, now, running: Some(running) }
    }

    /// What `hollow-blobd setup-token` does, against the running node's index, then the
    /// node's watch loop picking it up.
    pub async fn mint_token(&self) -> String {
        let token = {
            let store = self.node.store.lock().unwrap();
            crate::mint_setup_token(&store, &self.node.node_pub).unwrap().0
        };
        self.node.reload_authority_if_changed().await;
        token
    }

    /// A claim body as the app sends it: a proof of the token, never the token.
    pub fn claim_body(&self, dev: &NativeKeypair, token: &str, roster: &Roster) -> Vec<u8> {
        let token: [u8; 32] = hex::decode(token).unwrap().try_into().unwrap();
        let proof = crate::node::hbp_auth::claim_proof(&token, &self.node.node_pub, &dev.peer_id(), &roster.master);
        serde_json::to_vec(&serde_json::json!({ "proof": hex::encode(proof), "roster": roster })).unwrap()
    }

    pub async fn claim(&self, dev: &NativeKeypair, token: &str, roster: &Roster) -> Resp {
        let body = self.claim_body(dev, token, roster);
        let h = self.signed_body(dev, &self.pass(dev), "POST", "/admin/claim", &body);
        self.req("POST", "/admin/claim", &h, &body).await
    }

    pub async fn push(&self, dev: &NativeKeypair, roster: &Roster) -> Resp {
        let body = serde_json::to_vec(roster).unwrap();
        let h = self.signed_body(dev, &self.pass(dev), "POST", "/admin/roster", &body);
        self.req("POST", "/admin/roster", &h, &body).await
    }

    pub async fn stop(mut self) {
        if let Some(r) = self.running.take() {
            r.shutdown().await;
        }
    }

    pub fn set_now(&self, t: u64) {
        self.now.store(t, Ordering::SeqCst);
    }

    pub fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    pub fn node_key(&self) -> [u8; 32] {
        self.node.node_pub
    }

    /// A personal pass in node time, as the app mints it.
    pub fn pass(&self, dev: &NativeKeypair) -> String {
        let mut n = [0u8; NONCE_LEN];
        n[..8].copy_from_slice(&SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        let now = self.now() as i64;
        encode_pass(&mint_personal_pass(dev, &self.node_key(), &scope(), now - 60, now + 30 * 86_400, n))
    }

    fn nonce() -> [u8; NONCE_LEN] {
        let mut nonce = [0u8; NONCE_LEN];
        nonce[..8].copy_from_slice(&SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        nonce[8] = 0xa5;
        nonce
    }

    /// Signed write headers for this node, a fresh nonce each call.
    pub fn signed(&self, dev: &NativeKeypair, pass: &str, method: &str, path: &str, cl: u64) -> Vec<(String, String)> {
        self.signed_full(dev, pass, method, path, cl, None, self.now() as i64, &Self::nonce())
    }

    pub fn signed_body(&self, dev: &NativeKeypair, pass: &str, method: &str, path: &str, body: &[u8]) -> Vec<(String, String)> {
        let h: [u8; 32] = Sha256::digest(body).into();
        self.signed_full(dev, pass, method, path, body.len() as u64, Some(h), self.now() as i64, &Self::nonce())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn signed_full(
        &self,
        dev: &NativeKeypair,
        pass: &str,
        method: &str,
        path: &str,
        cl: u64,
        binding: Option<[u8; 32]>,
        time: i64,
        nonce: &[u8; NONCE_LEN],
    ) -> Vec<(String, String)> {
        let (path_only, query) = path.split_once('?').unwrap_or((path, ""));
        let p = parse_pass(pass).unwrap();
        let sig = dev.sign(&req_bytes(&self.node_key(), method, path_only, query, cl, binding.as_ref(), time, nonce, &pass_hash(&p)));
        let mut h = vec![
            ("Hbp-Pass".to_string(), pass.to_string()),
            ("Hbp-Sig".to_string(), hex::encode(sig)),
            ("Hbp-Time".to_string(), time.to_string()),
            ("Hbp-Nonce".to_string(), hex::encode(nonce)),
        ];
        if let Some(b) = binding {
            h.push(("Hbp-Body".to_string(), hex::encode(b)));
        }
        h
    }

    pub async fn req(&self, method: &str, path: &str, headers: &[(String, String)], body: &[u8]) -> Resp {
        raw(self.addr, method, path, headers, body, true).await
    }

    /// A signed single PUT of `blob` by `dev`.
    pub async fn put(&self, dev: &NativeKeypair, blob: &Blob) -> Resp {
        let pass = self.pass(dev);
        self.put_with(dev, &pass, blob).await
    }

    pub async fn put_with(&self, dev: &NativeKeypair, pass: &str, blob: &Blob) -> Resp {
        let path = format!("/b/{}", blob.id);
        let mut h = self.signed(dev, pass, "PUT", &path, blob.body.len() as u64);
        h.push(("Hbp-Index".into(), blob.index_b64()));
        self.req("PUT", &path, &h, &blob.body).await
    }

    pub async fn get(&self, path: &str, extra: &[(&str, &str)]) -> Resp {
        let h: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.req("GET", path, &h, b"").await
    }

    pub fn fresh_status(&self) {
        self.node.status_cache.lock().unwrap().take();
    }
}

#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }

    pub fn error(&self) -> String {
        self.json()["error"].as_str().unwrap_or("").to_string()
    }

    pub fn h(&self, k: &str) -> Option<&str> {
        self.headers.get(&k.to_ascii_lowercase()).map(|s| s.as_str())
    }
}

/// One HTTP/1.1 exchange on its own connection. `content_length` false leaves the
/// header out so tests can probe framing rules; the caller can still add its own.
pub async fn raw(addr: SocketAddr, method: &str, path: &str, headers: &[(String, String)], body: &[u8], content_length: bool) -> Resp {
    raw_opts(addr, method, path, headers, body, content_length, false).await
}

/// `half_close` shuts our write side after the body, so a server waiting for more
/// body sees the end; the server may then drop the connection unanswered (status 0).
pub async fn raw_opts(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    content_length: bool,
    half_close: bool,
) -> Resp {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: storage.test\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    let names_cl = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
    if content_length && !names_cl && (!body.is_empty() || matches!(method, "PUT" | "POST")) {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    // The server may answer and close before reading a refused body.
    let _ = s.write_all(body).await;
    if half_close {
        let _ = s.shutdown().await;
    }
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf).await;
    parse_response(&buf, method == "HEAD")
}

pub fn parse_response(buf: &[u8], head: bool) -> Resp {
    if buf.is_empty() {
        return Resp { status: 0, headers: BTreeMap::new(), body: Vec::new() };
    }
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no response head: {buf:?}"));
    let text = String::from_utf8_lossy(&buf[..split]).to_string();
    let mut lines = text.split("\r\n");
    let status: u16 = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let mut headers = BTreeMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let mut body = buf[split + 4..].to_vec();
    if headers.get("transfer-encoding").is_some_and(|t| t == "chunked") {
        body = dechunk(&body);
    }
    if head {
        body.clear();
    }
    Resp { status, headers, body }
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(nl) = b.windows(2).position(|w| w == b"\r\n") {
        let n = usize::from_str_radix(std::str::from_utf8(&b[..nl]).unwrap().trim(), 16).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&b[nl + 2..nl + 2 + n]);
        b = &b[nl + 2 + n + 2..];
    }
    out
}

/// A blob as S1 lays it out: index = commitment || per-chunk SHA-256; the "ciphertext"
/// is pseudo-random bytes (the node never decrypts).
pub struct Blob {
    pub id: String,
    pub index: Vec<u8>,
    pub body: Vec<u8>,
}

impl Blob {
    pub fn index_b64(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&self.index)
    }
}

pub fn blob_of_plain(plain_len: u64, seed: u8) -> Blob {
    let n = if plain_len == 0 { 1 } else { plain_len.div_ceil(CHUNK_CT - TAG) };
    let ct_len = plain_len + TAG * n;
    let mut body = Vec::with_capacity(ct_len as usize);
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15 ^ seed as u64;
    while (body.len() as u64) < ct_len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        body.extend_from_slice(&state.to_le_bytes());
    }
    body.truncate(ct_len as usize);
    blob_of_body(body, seed)
}

pub fn blob_of_body(body: Vec<u8>, seed: u8) -> Blob {
    let mut index = Sha256::digest([seed, b'k']).to_vec();
    for c in body.chunks(CHUNK_CT as usize) {
        index.extend_from_slice(&Sha256::digest(c));
    }
    let id = hex::encode(Sha256::digest(&index));
    Blob { id, index, body }
}
